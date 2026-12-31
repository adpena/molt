"""Failure-mode tests for the canonical integration driver (tools/molt_dev.py).

Driver-owned countermeasures are exercised on synthetic git repositories
with independent failure controls. Compiler source/content admission belongs
to the existing CLI artifact-custody tests, not a timestamp predicate here. The repos
are real git repositories with a bare "origin" remote, so the fetch / rebase /
push / ancestor / patch-id flows are exercised end-to-end, not mocked.

Hazard -> proving test(s):
  1 rebase drops commits        test_integrate_detects_dropped_commit
                                test_integrate_accepts_already_upstream_by_patch_id
  2 push exit codes lie         test_verify_push_catches_non_landed_tip
                                test_verify_push_confirms_landed_tip
  3 cleanup loses work          test_cleanup_refuses_unpushed
                                test_cleanup_refuses_dirty_tracked
                                test_cleanup_allows_clean_pushed
                                test_cleanup_force_requires_matching_sha
  4 partial WIP salvage         test_secure_wip_captures_staged_and_unstaged
                                test_secure_wip_honors_ignore_set
                                test_secure_wip_excludes_untracked_by_default
  5 diff/ls/stat lie            (verdicts use plumbing/python throughout)
  6 stale-binary misattribution CLI compiler content-admission tests; selected
                                gate failures still prevent integration
  7 .venv interpreter flips     test_python_oracle_pins_current_version
                                test_python_oracle_refuses_unavailable_version
  8 content-marker verify       test_integrate_marker_mismatch_fails
                                test_integrate_marker_match_passes
  9 liveness/recovery probes    test_probe_file_and_pid
                                test_probe_missing_file_is_nonzero
 10 gate selection by class     test_gate_manifest_selection_backend
                                test_gate_manifest_selection_python
                                test_gate_manifest_always_runs
                                test_committed_gate_manifest_is_valid
                                test_integrate_runs_selected_gate_and_halts_on_failure
 11 backgrounded runs die       test_detached_run_completes_and_records_rc
    silently                    test_detached_run_nonzero_rc_is_loud
                                test_detached_daemon_survives_spawner_and_runs_in_new_session
                                test_detached_run_refuses_live_duplicate_and_never_kills
                                test_detached_verify_detects_died_silent
                                test_detached_verify_too_young_is_not_trusted
                                test_detached_run_missing_command_is_usage_error
                                test_detached_run_exec_failure_records_sentinel_rc
                                test_land_wait_fails_when_its_runner_supervisor_dies_without_rc
"""

from __future__ import annotations
from molt.python_interpreter import readonly_bytecode_arguments
from molt.python_environment_identity import PYTHON_IDENTITY_PROBE_TIMEOUT_S

import argparse
import errno
import json
import tarfile
import hashlib
import re
import shlex
import shutil
import os
import sys
import sysconfig
import subprocess
import textwrap
import time
from collections.abc import Callable, Mapping, Sequence
from pathlib import Path
from types import ModuleType
from typing import BinaryIO, Literal, cast
from tests.process_guard_common import (
    HUNG_CHILD_SOURCE,
    install_module_os_view,
    install_thread_module_view,
    hung_child_marker,
    processes_carrying,
    run_guarded_test_process,
    stop_test_processes_carrying,
)

import pytest

from molt.process_environment import ProcessEnvironment, ProcessEnvironmentBuilder
from molt.dx import storage_path

# Storage placement/retention belongs to the existing development-driver cell.
from molt.checkout_state import checkout_state_use, compact_evidence
from molt.custody_layout import (
    DurableEvidence,
    Regenerable,
    StorageRule,
    storage_classes,
    storage_rule,
)
from molt.dx import RunContext, storage_write_check, StorageWriteError
from molt.file_locks import _try_acquire_file_lock, _release_file_lock
from tools import molt_dev_storage
from tools.cross_run import ExecutionIdentity, HostOS  # noqa: E402
from tests.test_dx_run_context import _git as _storage_git


REPO_ROOT = Path(__file__).resolve().parents[1]

# A wait's bound detects a hang; it never asserts speed. Presubmit runs these
# tests beside builds, where a slow child is not a stuck one. The properties
# under test are orderings, which the barriers, events and files assert.
_HANG_BOUND_S = 300.0
# In-process callback rendezvous do not wait for a child build or a checkout.
_CALLBACK_BOUND_S = 10.0
TOOLS_ROOT = REPO_ROOT / "tools"


@pytest.fixture(autouse=True)
def _private_host_work_slot(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """Isolate the synthetic landing scheduler from the running presubmit."""
    from molt import host_capacity

    monkeypatch.setattr(
        host_capacity, "host_work_dir", lambda _repo: tmp_path / "host-work"
    )
    gib = 1 << 30
    monkeypatch.setattr(
        host_capacity.HostBudget,
        "observe",
        classmethod(
            lambda _cls: host_capacity.HostBudget(
                host_capacity.cpu_count(), 32 * gib, 24 * gib
            )
        ),
    )


@pytest.fixture(autouse=True)
def _instruction_signal_requests(monkeypatch: pytest.MonkeyPatch) -> list[Path]:
    """Postsubmit requests the instruction signal (HF-222 F1); a test records
    the request instead of launching a detached worker against its scratch
    repository (one such worker escaped a gate run on 2026-11-29)."""
    from tools import molt_dev_queue

    requested: list[Path] = []
    monkeypatch.setattr(molt_dev_queue, "_request_instruction_signal", requested.append)
    return requested


from tools import controller_source, detached_execution  # noqa: E402
from tools import harness_memory_guard, memory_guard, molt_dev_gates  # noqa: E402
from tools import dirty_tree_policy, molt_dev, molt_dev_retire  # noqa: E402
from tools.molt_dev_policy import (  # noqa: E402
    FailureKind,
    GateConfig,
    GateEnvironment,
    LandingMode,
    MainFailure,
    NotRun,
    PreparedGates,
    SelectedGate,
    failed_gate,
)
from tools.driver_errors import (  # noqa: E402
    EXIT_OK,
    EXIT_FAIL,
    EXIT_USAGE,
    DriverError,
    CandidateFailure,
    GateFailure,
    GateStopped,
    PublicationUnconfirmed,
)
from tools.molt_dev_common import _run_fast_captured_command  # noqa: E402
from tools.molt_dev_try_run import TryPlace  # noqa: E402
from tests.integration_driver_fixture import (  # noqa: E402
    _git,
    _init_repo,
    _commit_file,
    kept_gate_stdout,
    GitFixture,
    GitFixtureRole,
    copy_driver_trees,
    copy_git_fixture,
    publish_git_fixture,
    isolated_checkout_artifacts as isolated_checkout_artifacts,
)

SCRIPT_PATH = REPO_ROOT / "tools" / "molt_dev.py"
RUNTIME_GENERATION_MANIFEST = "wasm/molt_runtime.generation.json"
CUSTOM_IGNORED_PATH = "tmp/operator-scratch.txt"


def _gate_outcome(rc, stdout, stderr, peak=None, **guard_kwargs):
    """Supply the real guard boundary, including explicit terminal closure."""
    return molt_dev_gates.GateOutcome(
        harness_memory_guard.GuardedCompletedProcess(
            args=guard_kwargs.pop("args", ["synthetic-gate"]),
            returncode=rc,
            stdout=stdout,
            stderr=stderr,
            elapsed_s=0.1,
            child_stderr=stderr,
            descendants_closed=guard_kwargs.pop("descendants_closed", True),
            peak_total=None
            if peak is None
            else memory_guard.RssViolation(0, peak // 1024, "synthetic-gate", "tree"),
            **guard_kwargs,
        )
    )


def _captured_gate(fake):
    """Adapt an exit-code gate fake to the captured runner every gate uses."""

    def run(
        command: str | tuple[str, ...],
        repo: Path,
        env: GateEnvironment,
        cancelled: Callable[[], bool],
        streams: tuple[Path, Path] | None = None,
        *,
        timeout: float | None = None,
    ) -> molt_dev_gates.GateOutcome:
        del cancelled, streams, timeout
        return _gate_outcome(fake(command, repo, env), "", "")

    return run


def _writing_gate(outcomes):
    """A captured-gate fake that writes each stream to its file, as the
    guarded child does, and returns the outcome."""

    def run(
        command: str | tuple[str, ...],
        repo: Path,
        env: GateEnvironment,
        cancelled: Callable[[], bool],
        streams: tuple[Path, Path] | None = None,
        *,
        timeout: float | None = None,
    ) -> molt_dev_gates.GateOutcome:
        del timeout
        outcome = outcomes[command]
        if streams is not None:
            streams[0].write_text(outcome.stdout, encoding="utf-8")
            streams[1].write_text(outcome.stderr, encoding="utf-8")
        return outcome

    return run


@pytest.fixture
def drv():
    return molt_dev


@pytest.mark.parametrize("command", ["fix", "difftest", "probe", "detached-run"])
def test_driver_dispatcher_leaves_maintenance_to_selection_owner(
    drv, monkeypatch, command
):
    from types import SimpleNamespace
    from molt import dx

    events = []

    def completed(_args):
        events.append("returned")
        return 7

    args = SimpleNamespace(command=command, func=completed, dry_run=False)
    parser = SimpleNamespace(parse_args=lambda _argv: args)
    monkeypatch.setattr(drv, "build_parser", lambda: parser)
    monkeypatch.setattr(
        drv.molt_dev_controller, "resume_controller_cwd", lambda *_a, **_k: None
    )
    monkeypatch.setattr(
        drv.molt_dev_controller, "runs_from_pinned_controller", lambda _a: False
    )

    def collect(_env, *, cwd):
        pytest.fail("the dispatcher has no captured command selection")

    monkeypatch.setattr(dx, "collect_checkout_state_after_result", collect)
    assert drv.main([]) == 7
    assert events == ["returned"]


def test_completed_driver_failure_publishes_before_selected_maintenance(
    drv, monkeypatch, tmp_path, capsys
):
    from types import SimpleNamespace
    from molt import dx

    selected = ProcessEnvironment({"MOLT_EXT_ROOT": str(tmp_path / "selected")})
    monkeypatch.setenv("MOLT_EXT_ROOT", str(tmp_path / "ambient"))

    def completed(_args):
        raise DriverError(
            "published failed differential",
            code=7,
            maintenance_selection=(tmp_path, selected),
        )

    args = SimpleNamespace(command="difftest", func=completed)
    monkeypatch.setattr(
        drv, "build_parser", lambda: SimpleNamespace(parse_args=lambda _argv: args)
    )
    monkeypatch.setattr(
        drv.molt_dev_controller, "resume_controller_cwd", lambda *_a, **_k: None
    )
    monkeypatch.setattr(
        drv.molt_dev_controller, "runs_from_pinned_controller", lambda _a: False
    )
    observed = []

    def collect(env, *, cwd):
        assert "published failed differential" in capsys.readouterr().err
        assert env is selected and cwd == tmp_path
        observed.append("published")

    monkeypatch.setattr(dx, "collect_checkout_state_after_result", collect)
    assert drv.main([]) == 7
    assert observed == ["published"]


def test_integrate_maintenance_retains_cwd_before_command_changes_it(
    drv, origin_and_clone, tmp_path, monkeypatch, capsys
):
    from molt import dx

    _, work = origin_and_clone
    selected = ProcessEnvironment({"MOLT_EXT_ROOT": "selected"})
    duplicate = ProcessEnvironment({"MOLT_EXT_ROOT": str(work / "selected")})
    other = ProcessEnvironment({"MOLT_EXT_ROOT": "other"})
    monkeypatch.chdir(work.parent)
    monkeypatch.setattr(
        drv.molt_dev_controller, "integration_controller", lambda _a: "fixture"
    )

    def exclusive(
        _args: argparse.Namespace,
        *,
        progress: molt_dev._IntegrationProgress,
        place: TryPlace | None = None,
    ) -> int:
        progress.environments = {
            (): GateEnvironment(selected, None, False),
            ("duplicate",): GateEnvironment(duplicate, None, False),
            ("other",): GateEnvironment(other, None, False),
        }
        monkeypatch.chdir(tmp_path)
        return 7

    monkeypatch.setattr(drv, "_integrate_exclusive", exclusive)
    observed = []

    def collect(env, *, cwd):
        output = capsys.readouterr().out
        if not observed:
            terminal = json.loads(output.splitlines()[-1])
            assert terminal["event"] == "integration_finished"
            assert terminal["returncode"] == 7
        else:
            assert output == ""
        assert cwd == work and Path.cwd() == tmp_path
        observed.append(env)

    monkeypatch.setattr(dx, "collect_checkout_state_after_result", collect)
    args = _integrate_ns(drv, repo=work.name)
    assert drv.cmd_integrate(args) == 7
    assert observed == [selected, other]


# --------------------------------------------------------------------------
# git repo scaffolding (real repos, bare origin) — exercises the real flows
# --------------------------------------------------------------------------


def _record_driver_git_commands(drv, monkeypatch):
    commands = []
    original = drv.Git._run

    def record(self, args, **kwargs):
        commands.append(list(args))
        return original(self, args, **kwargs)

    monkeypatch.setattr(drv.Git, "_run", record)
    return commands


def _record_process_deadlines(monkeypatch):
    """Record each command's deadline where driver commands reach a process.

    Every executor is a CommandExecutor, and the driver's guarded commands go
    through harness_memory_guard; a module that bound its executor at import
    is still recorded.
    """
    from tools import command_execution, harness_memory_guard

    deadlines: list[tuple[tuple[str, ...], float | None]] = []
    real_run = command_execution.CommandExecutor.run

    def run(self, args, **kwargs):
        deadlines.append((tuple(str(part) for part in args), kwargs.get("timeout")))
        return real_run(self, args, **kwargs)

    real_guarded = harness_memory_guard.guarded_completed_process

    def guarded(cmd, **kwargs):
        deadlines.append((tuple(str(part) for part in cmd), kwargs.get("timeout")))
        return real_guarded(cmd, **kwargs)

    monkeypatch.setattr(command_execution.CommandExecutor, "run", run)
    monkeypatch.setattr(harness_memory_guard, "guarded_completed_process", guarded)
    return deadlines


def _assert_no_patch_diff_work(commands):
    assert not any(args[0] == "patch-id" for args in commands)
    assert not any(args[0] == "diff-tree" and "-p" in args for args in commands)


@pytest.mark.parametrize(
    "outcome",
    [
        "green",
        "red",
        "cas-race",
        "last-green-lock",
        "advanced-publication",
        "newer-green",
        "rewritten-upstream",
        "upstream-ref-race",
        "missing-baseline",
        "deferred",
        "invalid-policy",
        "passing-gate-failing-junit",
        "runner-fault",
        "unclean-gate-failure",
        "memory-pressure",
        "memory-plus-test",
    ],
)
def test_postsubmit_records_main_health_and_only_a_pass_advances_green(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    outcome: str,
    _instruction_signal_requests: list[Path],
) -> None:
    from tools import molt_dev_queue as queue

    repo = tmp_path / "repo"
    _init_repo(repo)
    base = _commit_file(repo, "value.py", "VALUE = 1\n", "known green")
    # Distinguish the second write even on a coarse Git stat clock.
    head = _commit_file(repo, "value.py", "VALUE = 20\n", "pushed change")
    starting_green = None if outcome == "missing-baseline" else base
    if starting_green is not None:
        _git(repo, "update-ref", queue.LAST_GREEN_REF, starting_green)
    _git(repo, "update-ref", "refs/remotes/origin/main", head)
    git = molt_dev.Git(repo)
    events = ["push"]
    monkeypatch.setattr(molt_dev.Git, "fetch", lambda *_args: None)
    monkeypatch.setattr(queue, "_sandbox_git", lambda *_args: git)
    paths = queue.QueuePaths(tmp_path / "queue", repo, tmp_path / "evidence")

    def execute(
        selected: molt_dev.Git,
        commit: str,
        green: str | None,
        output: Path,
        **_kwargs: object,
    ) -> tuple[dict[str, object], ...]:
        events.append("postsubmit")
        assert selected.head_sha() == head == commit and green == starting_green
        assert queue.last_green(selected) == starting_green
        output.mkdir(parents=True)
        if outcome == "invalid-policy":
            # Main's own gate policy is invalid: its commits decided this.
            raise CandidateFailure("invalid local gate binding; executed=0")
        if outcome == "runner-fault":
            raise OSError("runner storage unavailable")
        if outcome == "unclean-gate-failure":
            # A real candidate trigger plus a sibling's runner/custody fault
            # preserves GateFailure, but cannot qualify main as red.
            raise GateFailure("candidate trigger with unresolved sibling custody")
        if outcome == "memory-plus-test":
            from tools.landing_verdicts import GateMemoryStop, record_memory_stop
            from tools.landing_receipt import LandingBackendCargoProfile

            gate = SelectedGate(
                ("python", "-m", "pytest", "tests/pressure.py"),
                ("python",),
                pytest=True,
            ).bind_backend_profile(LandingBackendCargoProfile.RELEASE)
            farm = output / molt_dev_gates.FARM_EVIDENCE_DIRECTORY
            farm.mkdir()
            record_memory_stop(gate, 1, farm, head, GateMemoryStop(1024, 2048, True))
            _junit_report(
                output / "gate-002.junit.xml", {"tests/other.py::test_value": "failed"}
            )
            failure = CandidateFailure("isolated memory replay stopped")
            failure.failed_gates = (gate.record(),)
            raise failure
        if outcome == "memory-pressure":
            raise molt_dev_gates.GateMemoryPressure(
                "closed resource pressure", ("gate",), {1: 1024}
            )
        if outcome == "deferred":
            selection = molt_dev_gates.prerequisite_receipt_path(
                output / "receipt.json"
            )
            selection.parent.mkdir(parents=True)
            selection.write_text(
                json.dumps(
                    {
                        "deferred": [
                            {
                                "command": "fish --version",
                                "missing": [{"kind": "toolchain", "name": "fish"}],
                                "owner": "linux-x86_64-py312-queue-portability",
                            }
                        ]
                    }
                ),
                encoding="utf-8",
            )
        if outcome == "passing-gate-failing-junit":
            # The gate's command passed, but this run's own JUnit lists a
            # failing test: a failing test is a failure.
            _junit_report(
                output / "gate-001.junit.xml",
                {"tests/test_value.py::test_value": "failed"},
            )
            return ()
        if outcome == "red":
            _junit_report(
                output / "gate-001.junit.xml",
                {"tests/test_value.py::TestValue::test_value[param]": "failed"},
            )
            failure = GateFailure("test failed")
            failure.clean_closure = True
            raise failure
        if outcome == "cas-race":
            _git(repo, "update-ref", queue.LAST_GREEN_REF, head, base)
        if outcome == "last-green-lock":
            (repo / ".git" / f"{queue.LAST_GREEN_REF}.lock").touch()
        if outcome in {"upstream-ref-race", "advanced-publication", "newer-green"}:
            successor = _git(
                repo, "commit-tree", f"{head}^{{tree}}", "-p", head, "-m", "new tip"
            ).stdout.strip()
            if outcome == "upstream-ref-race":
                git_run = git._run

                def publish_before_verify(
                    arguments: list[str],
                    *,
                    check: bool = True,
                    input_text: str | None = None,
                    timeout: float | None = None,
                ) -> subprocess.CompletedProcess[str]:
                    if arguments == ["update-ref", "--stdin", "-z"]:
                        monkeypatch.setattr(git, "_run", git_run)
                        _git(
                            repo,
                            "update-ref",
                            "refs/remotes/origin/main",
                            successor,
                            head,
                        )
                    return git_run(
                        arguments, check=check, input_text=input_text, timeout=timeout
                    )

                monkeypatch.setattr(git, "_run", publish_before_verify)
            else:
                _git(repo, "update-ref", "refs/remotes/origin/main", successor, head)
            if outcome == "newer-green":
                _git(repo, "update-ref", queue.LAST_GREEN_REF, successor, base)
        if outcome == "rewritten-upstream":
            _git(repo, "update-ref", "refs/remotes/origin/main", base, head)
        return (
            tuple(
                json.loads(
                    molt_dev_gates.prerequisite_receipt_path(
                        output / "receipt.json"
                    ).read_text(encoding="utf-8")
                )["deferred"]
            )
            if outcome == "deferred"
            else ()
        )

    monkeypatch.setattr(queue, "_run_postsubmit_gates", execute)
    args = argparse.Namespace(
        repo=str(repo), remote="origin", branch="main", pinned_controller=None
    )
    if outcome == "last-green-lock":
        monkeypatch.setattr(queue, "queue_paths", lambda _repo: paths)
        monkeypatch.setattr(queue, "integration_controller", lambda _args: None)
        monkeypatch.setattr(
            queue,
            "run_from_pinned_controller",
            lambda *_args: pytest.fail("reran a published verdict"),
        )
        assert queue.cmd_queue_postsubmit(args) == EXIT_OK
        state = queue.PostsubmitStatus.GREEN
    else:
        state = queue._postsubmit(args, git, paths)
    assert events == (["push"] if starting_green is None else ["push", "postsubmit"])
    # Every postsubmit start requests the signal for its own repository.
    assert _instruction_signal_requests == [repo]
    (record,) = queue.postsubmit_results(paths)
    expected = (
        "red"
        if outcome
        in {"invalid-policy", "passing-gate-failing-junit", "memory-plus-test"}
        else "inconclusive"
        if outcome
        in {
            "missing-baseline",
            "runner-fault",
            "unclean-gate-failure",
            "memory-pressure",
        }
        else "cancelled"
        if outcome == "rewritten-upstream"
        else "green"
        if outcome
        in {
            "cas-race",
            "advanced-publication",
            "newer-green",
            "deferred",
            "last-green-lock",
            "upstream-ref-race",
        }
        else outcome
    )
    assert record["status"] == state.value == expected
    assert record["commit"] == head and record["last_green"] == starting_green
    # The person landing next sees a red main, and only a red one.
    health = queue.main_health_report(paths)
    assert (health is not None) == (expected == "red")
    if health is not None:
        assert "RED" in health and head[:10] in health
    # Only a candidate failure implicates commits or proposes a restoration.
    assert record["suspects"] == ([head] if expected == "red" else [])
    assert record["revert_commands"] == (
        [f"git revert --no-edit {head}"] if expected == "red" else []
    )
    if expected == "inconclusive":
        assert record["error"]
        assert queue.recent_postsubmit_failures(paths) == ()
    if outcome == "memory-plus-test":
        from tools.landing_verdicts import GateMemoryStop

        verdict = queue.main_red_verdict(paths)
        assert verdict is not None
        assert [item.kind for item in verdict.failures] == [
            FailureKind.TEST,
            FailureKind.GATE,
        ]
        (pressure,) = verdict.observations
        assert pressure.kind is FailureKind.GATE
        assert pressure.observation == GateMemoryStop(1024, 2048, True)
    if outcome == "passing-gate-failing-junit":
        assert record["failures"] == [
            {"kind": "test", "name": "tests/test_value.py::test_value"}
        ]
        assert queue.recent_postsubmit_failures(paths) == (
            "tests/test_value.py::test_value",
        )
    assert git.head_sha() == head, "postsubmit never reverts main on its own"
    # A green ancestor advances the baseline unless a newer green won the race.
    newest_green = queue.last_green(git)
    if outcome == "newer-green":
        assert newest_green != head and git.is_ancestor(head, newest_green)
    else:
        assert newest_green == (
            head
            if outcome in {"green", "cas-race", "deferred", "advanced-publication"}
            else starting_green
        )
    if expected == "cancelled":
        assert record["failures_complete"] is False
        assert queue.recent_postsubmit_failures(paths) == ()
    if outcome == "upstream-ref-race":
        # A green receipt retained by a lost race applies on the next pass,
        # even when a newer red verdict was recorded after it.
        (paths.evidence / "newer.postsubmit-result.json").write_text(
            json.dumps(
                {**record, "status": "red", "finished_at": "2999-01-01T00:00:00+00:00"}
            ),
            encoding="utf-8",
        )
        assert (
            queue._apply_retained_green(
                git, queue.postsubmit_results(paths), "refs/remotes/origin/main", base
            )
            == head
            == queue.last_green(git)
        )
    if outcome == "red":
        red_test = "tests/test_value.py::TestValue::test_value[param]"
        assert record["failures"] == [{"kind": "test", "name": red_test}]
        assert queue.recent_postsubmit_failures(paths) == (red_test,)
        assert queue.recent_postsubmit_failures(paths, now=time.time() + 86401) == ()
        # Failure history orders work, and cannot block requalification after
        # a host/tool repair. Keep that history after a later green receipt.
        monkeypatch.setattr(
            queue, "_run_postsubmit_gates", lambda *_args, **_kwargs: ()
        )
        assert (
            queue._postsubmit(
                argparse.Namespace(
                    remote="origin", branch="main", pinned_controller=None
                ),
                git,
                paths,
            )
            is queue.PostsubmitStatus.GREEN
        )
        assert len(queue.postsubmit_results(paths)) == 2
        assert queue.recent_postsubmit_failures(paths) == (red_test,)
    if outcome == "deferred":
        assert record["deferred"] == [
            {
                "command": "fish --version",
                "missing": [{"kind": "toolchain", "name": "fish"}],
                "owner": "linux-x86_64-py312-queue-portability",
            }
        ]


def test_a_removed_red_test_needs_its_exact_prior_ruling_and_cited_deletion(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    capsys: pytest.CaptureFixture[str],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Collection can show absence. The cited deletion must explain it."""
    # Collection runs in the checkout's gate environment, never the driver's.
    monkeypatch.setenv("MOLT_VENV", sys.prefix)
    from tools import landing_verdicts as admission, molt_dev_queue as queue
    from tools.finding_status import LEDGER_PATH
    from tools.molt_dev_policy import collect_red_tests

    _, work = origin_and_clone
    owner = "src/molt/retired.py"
    gone = "tests/test_gone.py"
    module = "tests/test_kept.py"
    moved, home = (f"tests/test_{name}.py" for name in ("moved", "home"))
    source = "import pytest\n\n@pytest.mark.parametrize('x', [1, 2, 3])\ndef test_param(x):\n    pass\n"
    old, new = (f"{module}::test_param[{n}]" for n in (3, 4))
    files = {
        str(LEDGER_PATH): (
            f"## Open\n\n| HF-1 | feature | retired-test `{gone}::test_gone`. "
            f"retired-test `{gone}::test_obsolete` deleted with `{owner}`. "
            rf"retired-test `{gone}::test_pattern[a\|b]` deleted with `{owner}`. "
            f"retired-test `{old}` renamed to `{new}` with the same assertions. |\n"
        ),
        owner: "def value(): return 1\n",
        gone: (
            "import pytest\n"
            "@pytest.mark.parametrize('x', ['a|b'])\n"
            "def test_pattern(x):\n    from molt.retired import value\n    assert value() == x\n"
            "def test_gone():\n    from molt.retired import value\n    assert value() == 1\n"
            "def test_unrelated():\n    pass\n"
            "def test_obsolete():\n    from molt.retired import value\n    assert value()\n"
        ),
        module: source,
        moved: "def test_one():\n    assert sorted([2, 1]) == [1, 2]\n",
    }
    for path, text in files.items():
        (work / path).parent.mkdir(parents=True, exist_ok=True)
        (work / path).write_text(text, encoding="utf-8")
    _git(work, "add", "--", *files)
    _git(work, "commit", "-q", "-m", "base")
    git = drv.Git(work)
    base = git.head_sha()
    _git(work, "rm", "-q", owner, gone)
    _git(work, "mv", moved, home)
    (work / module).write_text(source.replace("[1, 2, 3]", "[1, 4]"), encoding="utf-8")
    broken = "tests/test_broken.py"
    (work / broken).write_text("import missing_module_x\n", encoding="utf-8")
    _git(work, "add", "--", module, broken)
    _git(work, "commit", "-q", "-m", "delete both", "-m", "Retires: HF-1")
    head = git.head_sha()
    kept = [f"{module}::test_param[1]", f"{broken}::test_any"]
    removed = [
        f"{gone}::test_gone",
        f"{gone}::test_unrelated",
        f"{module}::test_param[2]",
    ]
    collected = collect_red_tests(git, head, [*removed, *kept])
    assert collected.absent == frozenset(removed)
    assert collected.broken == frozenset({broken})
    assert "resolved by removal" not in capsys.readouterr().out
    failures = tuple(MainFailure(FailureKind.TEST, name) for name in removed)
    verdict = queue.RedVerdict(base, failures)
    assert admission.absent_tests(git, base, head, verdict) == {
        removed[0]: admission.Retirement("HF-1", gone, head),
        removed[1]: admission.RetirementRefusal.NO_ROW,
        removed[2]: admission.RetirementRefusal.NO_ROW,
    }

    gate = SelectedGate(("python", "-m", "pytest", "tests"), ("python",), pytest=True)

    def compare(
        previous: str, passed: str | None, *, failing: bool = False
    ) -> admission.Decision:
        failures = (
            frozenset({admission.FailureId(FailureKind.TEST, new, "arm", "trace")})
            if failing
            else frozenset()
        )
        prior = admission.Unit(gate, "arm", frozenset(), frozenset({previous}))
        candidate = admission.Unit(
            gate, "arm", failures, frozenset({passed}) if passed else frozenset()
        )
        return admission._compare_observations(
            git,
            base,
            head,
            {gate: gate},
            [prior],
            [candidate],
            [gate] if failing else [],
        )

    # A deleted command leaves no candidate unit. Only the exact parameter
    # in the prior ruling can discharge its uncalled setup failure.
    for pattern, expected in (
        ("a|b", admission.Outcome.LANDED),
        (r"a\|b", admission.Outcome.UNDECIDED),
    ):
        node = f"{gone}::test_pattern[{pattern}]"
        error = admission.FailureId(FailureKind.TEST, node, "arm", None)
        unit = admission.Unit(gate, "arm", frozenset({error}), frozenset())
        decision = admission._compare_observations(git, base, head, {}, [unit], [], [])
        assert decision.outcome is expected

    losses = frozenset([*removed, *kept, old])
    refusal = admission._compare_observations(
        git,
        base,
        head,
        {gate: gate},
        [admission.Unit(gate, "arm", frozenset(), losses)],
        [admission.Unit(gate, "arm", frozenset(), frozenset({new}))],
        [],
    )
    assert refusal.outcome is admission.Outcome.UNDECIDED
    assert old not in refusal.detail
    assert f"{removed[0]}: row lacks an approved" in refusal.detail
    assert all(f"{node}: no retired-test row" in refusal.detail for node in removed[1:])
    assert f"{kept[0]}: NOT COMPARED" in refusal.detail
    assert compare(new, None, failing=True).outcome is admission.Outcome.REFUSED
    assert f"{kept[1]}: file did not collect" in refusal.detail

    assert compare(removed[0], new).outcome is admission.Outcome.UNDECIDED
    assert compare(removed[1], new).outcome is admission.Outcome.UNDECIDED
    # A new pass of the same file answers one lost pass without a row. A
    # file that only lost a pass deleted a test, and a test the base skipped
    # is no gain.
    assert compare(removed[2], new).outcome is admission.Outcome.LANDED
    assert compare(removed[2], None).outcome is admission.Outcome.UNDECIDED
    # The base replays a deleted path in its own command, so a renamed
    # file's passes come from another candidate command of the same cell.
    replay = SelectedGate(("python", "-m", "pytest", moved), ("python",), pytest=True)
    one, two = "::test_one", "::test_two"

    def rename(
        passed: str, cell: str = "arm", skipped: frozenset[str] = frozenset()
    ) -> admission.Outcome:
        prior = admission.Unit(
            replay, "arm", frozenset(), frozenset({moved + one}), skipped_tests=skipped
        )
        candidate = admission.Unit(gate, cell, frozenset(), frozenset({passed}))
        return admission._compare_observations(
            git, base, head, {}, [prior], [candidate], []
        ).outcome

    assert rename(home + one) is admission.Outcome.LANDED
    assert rename(home + one, cell="x86") is admission.Outcome.UNDECIDED
    assert (
        rename(home + two, skipped=frozenset({moved + two}))
        is admission.Outcome.UNDECIDED
    )
    unskipped = admission._compare_observations(
        git,
        base,
        head,
        {gate: gate},
        [
            admission.Unit(
                gate,
                "arm",
                frozenset(),
                frozenset({removed[2]}),
                skipped_tests=frozenset({new}),
            )
        ],
        [admission.Unit(gate, "arm", frozenset(), frozenset({new}))],
        [],
    )
    assert unskipped.outcome is admission.Outcome.UNDECIDED
    assert compare(old, None).outcome is admission.Outcome.UNDECIDED
    assert compare(old, None, failing=True).outcome is admission.Outcome.REFUSED
    assert compare(kept[0], new).outcome is admission.Outcome.UNDECIDED
    assert compare(f"{gone}::test_obsolete", None).outcome is admission.Outcome.LANDED
    assert compare(old, new).outcome is admission.Outcome.LANDED
    record = capsys.readouterr().out
    assert old in record and new in record and head in record and "HF-1" in record
    assert (
        f"answered by 1 new passing test(s): lost {removed[2]}; gained {new}" in record
    )


def test_postsubmit_names_failing_tests_by_collected_id_minus_retried_flakes(
    tmp_path: Path,
) -> None:
    # pytest's own node ID names the test, never the testcase's file and
    # classname (a Hypothesis runTest's file lies outside tests/); a test a
    # retry passed alone is no failure of main.
    from tools import molt_dev_queue as queue

    flaky = "tests/test_value.py::test_flaky"
    real = "tests/test_value.py::TestValue::runTest"
    _junit_report(
        tmp_path / "gate-001.junit.xml",
        {real: "failed", flaky: "failed", "tests/test_value.py::test_ok": "passed"},
    )
    (tmp_path / "flakes.json").write_text(
        json.dumps([{"gate": "g", "tests": [flaky], "evidence": "e"}]),
        encoding="utf-8",
    )
    assert queue._postsubmit_failures(tmp_path) == (real,)


@pytest.mark.parametrize("length", [2, 3, 4, 7, 16])
def test_bisect_finds_the_first_failing_commit_at_every_position(length: int) -> None:
    """Oracle: the first failing index by linear scan, for every culprit
    position after the green commit (index 0)."""
    from tools import molt_dev_queue as queue

    commits = [f"c{i}" for i in range(length)]
    for culprit in range(1, length):
        runs: list[str] = []

        def fails(commit: str) -> bool:
            runs.append(commit)
            return commits.index(commit) >= culprit

        assert queue.bisect_culprit(commits, fails) == (
            commits[culprit],
            commits[culprit - 1],
        )
        assert len(runs) <= max(1, (length - 1).bit_length())
    assert queue.bisect_culprit(["green"], lambda _c: True) is None


@pytest.mark.parametrize("verdict", ["confirmed", "flake", "inconclusive"])
def test_a_confirmed_postsubmit_culprit_is_reverted_on_main(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    monkeypatch: pytest.MonkeyPatch,
    verdict: str,
    tmp_path: Path,
) -> None:
    """Chromium's auto-revert rule: a culprit that fails twice while its parent
    passes is reverted on current main; an unconfirmed one is only reported."""
    from tools import molt_dev_queue as queue
    from tools.molt_dev import Git

    origin, work = origin_and_clone
    green = _git(work, "rev-parse", "HEAD").stdout.strip()
    commits = []
    for name in ("good-1", "bad", "good-2"):
        (work / f"{name}.txt").write_text(name + "\n", encoding="utf-8")
        _git(work, "add", f"{name}.txt")
        _git(work, "commit", "-q", "--no-verify", "-m", name)
        commits.append(_git(work, "rev-parse", "HEAD").stdout.strip())
    _git(work, "push", "-q", "--no-verify", "origin", "HEAD:main")
    head = commits[-1]
    bad = commits[1]
    calls: list[str] = []

    environment = object()

    def fails(
        _sandbox: object,
        commit: str,
        _tests: object,
        selected: object,
        _evidence: Path,
        **_kwargs: object,
    ) -> bool:
        assert selected is environment
        calls.append(commit)
        if verdict == "inconclusive" and commit == bad:
            raise queue.DriverError("probe did not execute the requested test")
        if verdict == "flake" and commit == bad and calls.count(bad) > 1:
            return False  # A flake: the confirmation run passes.
        merged = _git(work, "merge-base", "--is-ancestor", bad, commit, check=False)
        return merged.returncode == 0

    monkeypatch.setattr(queue, "_culprit_environment", lambda *_args: environment)
    monkeypatch.setattr(queue, "_tests_fail_at", fails)
    original_run = drv.Git._run
    lock = drv._integration_lock_path(work)

    def observe_writer(
        repo: Git, args: list[str], **kwargs: object
    ) -> subprocess.CompletedProcess[str]:
        if args[0] in {"fetch", "push"}:
            competing = drv._try_acquire_file_lock(lock)
            if competing is not None:
                drv._release_file_lock(competing)
                pytest.fail(
                    f"automatic revert reached {args[0]} without writer custody"
                )
        return original_run(repo, args, **kwargs)

    monkeypatch.setattr(drv.Git, "_run", observe_writer)
    git = drv.Git(work)
    outcome = queue.find_and_revert_culprit(
        git,
        git,
        green,
        head,
        {
            MainFailure(
                FailureKind.TEST, "tests/test_x.py::test_y"
            ): queue.PytestFailure("boom", "")
        },
        evidence=tmp_path,
        remote="origin",
        branch="main",
    )
    assert outcome["culprit"] == (None if verdict == "inconclusive" else bad)
    main = _git(origin, "rev-parse", "main").stdout.strip()
    if verdict == "confirmed":
        assert outcome["reverted"] == main != head
        subject = _git(origin, "log", "-1", "--format=%s", "main").stdout.strip()
        assert subject.startswith(f"Revert {bad[:12]}")
        assert (
            not _git(origin, "cat-file", "-e", "main:bad.txt", check=False).returncode
            == 0
        )
    else:
        assert outcome["reverted"] is None and main == head
        reason = "inconclusive" if verdict == "inconclusive" else "not confirmed"
        assert reason in str(outcome["reason"])


@pytest.mark.parametrize(
    ("mode", "expected"),
    [
        ("pass", False),
        ("fail", True),
        ("missing", None),
        ("wrong-node", None),
        ("wrong-failure", None),
        ("skipped", None),
        ("collection-error", None),
        ("setup-error", None),
        ("guard-failed", None),
        ("low-before", None),
        ("low-after", None),
        ("wrong-scratch", None),
    ],
)
def test_culprit_probe_requires_exact_executed_tests_and_admitted_storage(
    drv: ModuleType,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    mode: Literal[
        "pass",
        "fail",
        "missing",
        "wrong-node",
        "wrong-failure",
        "skipped",
        "collection-error",
        "setup-error",
        "guard-failed",
        "low-before",
        "low-after",
        "wrong-scratch",
    ],
    expected: bool | None,
) -> None:
    from types import SimpleNamespace

    from molt import disk_capacity, dx, temporary_artifacts
    from tools import harness_memory_guard, molt_dev_queue as queue
    from tools.driver_errors import DriverError

    node = "tests/test_x.py::test_y"
    env = ProcessEnvironment(
        {
            "MOLT_SCRATCH_STORAGE": f"disk:{tmp_path}",
            "CARGO_TARGET_DIR": str(tmp_path / "target"),
            "MOLT_DEV_TEST_TIMEOUT_SEC": "off",
        }
    )
    sandbox = SimpleNamespace(repo=tmp_path, _run=lambda _: None)
    context = SimpleNamespace(python_root=None)
    capacity_checks = []
    runs = []

    def require_capacity(paths: Sequence[Path], **_kwargs: object) -> None:
        capacity_checks.append(tuple(paths))
        if (mode == "low-before" and len(capacity_checks) == 1) or (
            mode == "low-after" and len(capacity_checks) == 2
        ):
            raise disk_capacity.DiskCapacityError("fixture capacity rejected", {})

    def run(
        command: Sequence[str], **_kwargs: object
    ) -> harness_memory_guard.GuardedCompletedProcess[str]:
        assert _kwargs["timeout"] == 600
        runs.append(command)
        report = Path(
            next(
                item.split("=", 1)[1]
                for item in command
                if item.startswith("--junitxml=")
            )
        )
        code = (
            0 if mode in {"pass", "skipped"} else 2 if mode == "collection-error" else 1
        )
        if mode != "missing":
            _junit_report(
                report,
                {
                    "tests/test_x.py::test_other" if mode == "wrong-node" else node: {
                        "pass": "passed",
                        "skipped": "skipped",
                    }.get(mode, "failed")
                },
            )
        if mode == "setup-error":
            report.write_text(
                report.read_text(encoding="utf-8")
                .replace("<failure", "<error")
                .replace("</failure", "</error"),
                encoding="utf-8",
            )
        receipt = tmp_path.parent if mode == "wrong-scratch" else tmp_path
        return harness_memory_guard.GuardedCompletedProcess(
            command,
            code,
            None,
            None,
            elapsed_s=0.1,
            child_returncode=code,
            child_stderr=None,
            descendants_closed=mode != "guard-failed",
            temporary_artifacts={"receipt": str(receipt / "owner.json")},
        )

    monkeypatch.setattr(
        drv, "_gate_environment", lambda command, *_args: (command, env)
    )
    monkeypatch.setattr(
        dx.RunContext, "materialize_environment", lambda *_args, **_kwargs: None
    )
    monkeypatch.setattr(dx, "artifact_root", lambda *_args: tmp_path)
    monkeypatch.setattr(
        temporary_artifacts, "scratch_roots", lambda *_args: (tmp_path,)
    )
    monkeypatch.setattr(disk_capacity, "require_build_capacity", require_capacity)
    monkeypatch.setattr(
        harness_memory_guard.HarnessExecutionContext,
        "from_env",
        lambda *_args, **_kwargs: SimpleNamespace(run=run),
    )

    failures = {
        node: queue.PytestFailure("other" if mode == "wrong-failure" else "boom", "")
    }
    if expected is None:
        with pytest.raises((DriverError, ValueError)):
            queue._tests_fail_at(
                sandbox,
                "deadbeef",
                failures,
                context,
                tmp_path / "evidence",
            )
    else:
        assert (
            queue._tests_fail_at(
                sandbox,
                "deadbeef",
                failures,
                context,
                tmp_path / "evidence",
            )
            is expected
        )
    assert bool(runs) == (mode != "low-before")
    assert tmp_path in capacity_checks[0]


def test_culprit_failure_must_have_stable_local_evidence(tmp_path: Path) -> None:
    from tools import molt_dev_queue as queue
    from tools.molt_dev_gates import FARM_EVIDENCE_DIRECTORY

    node = "tests/test_x.py::test_y"
    test = MainFailure(FailureKind.TEST, node)
    gate = failed_gate(SelectedGate("cargo test -p a", ("cargo",)))
    _junit_report(tmp_path / "gate-001.junit.xml", {node: "failed"})
    # A failed gate's probe evidence is its exit status.
    assert queue._culprit_failures(tmp_path, [test, gate]) == {
        test: queue.PytestFailure("boom", ""),
        gate: None,
    }
    farm = tmp_path / FARM_EVIDENCE_DIRECTORY
    farm.mkdir()
    _junit_report(farm / "gate-001.junit.xml", {node: "failed"})
    with pytest.raises(queue.DriverError, match="matched farm provider"):
        queue._culprit_failures(tmp_path, [test])


def test_many_failing_tests_get_no_automatic_culprit(tmp_path: Path) -> None:
    from tools import molt_dev_queue as queue

    outcome = queue.find_and_revert_culprit(
        None,  # type: ignore[arg-type]  # never reached
        None,  # type: ignore[arg-type]
        "g",
        "h",
        {
            MainFailure(FailureKind.TEST, f"t{i}"): queue.PytestFailure("boom", "")
            for i in range(queue.CULPRIT_MAX_TESTS + 1)
        },
        evidence=tmp_path,
        remote="origin",
        branch="main",
    )
    assert outcome["culprit"] is None and "not one commit" in str(outcome["reason"])


def test_postsubmit_attributes_failures_in_its_farm_share(tmp_path: Path) -> None:
    """A postsubmit gate the farm ran fails under output/farm: main is red for
    that test, and a test the farm's retry passed alone is not."""
    from tools import molt_dev_queue as queue
    from tools.molt_dev_gates import FARM_EVIDENCE_DIRECTORY

    farm = tmp_path / FARM_EVIDENCE_DIRECTORY
    farm.mkdir()
    real = "tests/test_farm.py::test_real"
    flaky = "tests/test_farm.py::test_flaky"
    _junit_report(farm / "gate-002.junit.xml", {real: "failed", flaky: "failed"})
    (farm / "flakes.json").write_text(
        json.dumps([{"gate": "g", "tests": [flaky], "evidence": "e"}]),
        encoding="utf-8",
    )
    _junit_report(tmp_path / "gate-001.junit.xml", {"tests/test_mac.py::t": "passed"})
    assert queue._postsubmit_failures(tmp_path) == (real,)


@pytest.mark.parametrize(
    "farm_failure, local_stop",
    [
        (None, None),
        ("gate 1 failed", None),
        ("gate 1 failed", "unclean"),
        (None, "not-run"),
    ],
)
def test_postsubmit_overlaps_host_shares_and_replays_only_farm_deferrals(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    farm_failure: str | None,
    local_stop: str | None,
) -> None:
    from threading import Event
    from types import SimpleNamespace

    from tools import molt_dev_policy, molt_dev_queue as queue, trunk_landing
    from tools.driver_errors import CandidateFailure, GateFailure
    from tools.molt_dev_gates import (
        FARM_EVIDENCE_DIRECTORY,
        POSTSUBMIT_FALLBACK_EVIDENCE_DIRECTORY,
    )

    neutral = SelectedGate("echo neutral", ("python",))
    needs_tool = SelectedGate("echo needs-tool", ("python", "cargo"))
    mac_only = SelectedGate("echo mac", ("python",), cells=("portability.macos",))
    config = GateConfig.load(REPO_ROOT / "tools" / "proof_plan.toml")
    monkeypatch.setattr(
        type(config),
        "foreign_cells",
        lambda self, *_executors: frozenset({"portability.macos"}),
    )
    monkeypatch.setattr(
        molt_dev_policy,
        "select_landing_gates",
        lambda *args, **kwargs: (
            "policy",
            config,
            (),
            [neutral, needs_tool, mac_only],
            (),
        ),
    )
    monkeypatch.setattr(queue, "queue_paths", lambda _repo: None)
    monkeypatch.setattr(
        queue,
        "_driver",
        lambda: SimpleNamespace(_assert_integration_source=lambda *_: None),
    )
    logs = tmp_path / "collected"
    logs.mkdir()
    (logs / "gate-001.stdout.log").write_text("neutral\n", encoding="utf-8")
    sent = []
    local_started = Event()
    remote_started = Event()
    local_runs = []

    def remote(
        repo: Path,
        commit: str,
        gates: Sequence[SelectedGate],
        *,
        config: GateConfig,
        purpose: trunk_landing.FarmPurpose,
    ) -> trunk_landing.RemoteRun:
        assert local_started.wait(3)
        sent.append((commit, [gate.command for gate in gates], purpose))
        remote_started.set()
        return trunk_landing.RemoteRun(
            [(1.0, "echo neutral")],
            logs,
            farm_failure,
            (1,),
            not_run={0: NotRun(neutral, 2, 1, "far")}
            if local_stop == "not-run"
            else {},
        )

    monkeypatch.setattr(trunk_landing, "run_remote_keep_going", remote)
    output = tmp_path / "out"
    output.mkdir()

    def run_local(
        _git: object,
        commit: str,
        gates: list[SelectedGate],
        _policy: str,
        _config: GateConfig,
        directory: Path,
        stop: Event | None = None,
    ) -> tuple[dict[str, object], ...]:
        assert commit == "c" * 40
        local_runs.append((tuple(gates), directory))
        if directory == output:
            local_started.set()
            assert remote_started.wait(3)
            if local_stop == "unclean":
                raise GateFailure("Primary cleanup unresolved")
        return ()

    monkeypatch.setattr(queue, "_run_postsubmit_local_share", run_local)
    monkeypatch.setattr(trunk_landing, "farm_platform", lambda *_: _X86_LINUX_FARM)
    # The fake farm admits at once (molt_dev_precheck._farm_wait).
    monkeypatch.setattr(
        trunk_landing, "place_run", lambda *_, **__: ("f", {"candidates": {"f": {}}})
    )
    git = cast(molt_dev.Git, SimpleNamespace(repo=tmp_path))
    if local_stop == "unclean":
        with pytest.raises(GateFailure, match="Primary cleanup unresolved") as caught:
            queue._run_postsubmit_gates(git, "c" * 40, None, output)
        assert not caught.value.clean_closure
    elif local_stop == "not-run":
        # The farm sent gate 0 and could never run it. No share replays it.
        with pytest.raises(molt_dev_gates.GatesNotRun, match="on far holds 1 bytes"):
            queue._run_postsubmit_gates(git, "c" * 40, None, output)
    elif farm_failure:
        with pytest.raises(
            CandidateFailure, match="farm postsubmit gates failed"
        ) as failed:
            queue._run_postsubmit_gates(git, "c" * 40, None, output)
        # The farm ran gate 0 and passed none; gate 1 it deferred.
        assert failed.value.failed_gates == (neutral.record(),)
    else:
        assert queue._run_postsubmit_gates(git, "c" * 40, None, output) == ()
    assert sent == [("c" * 40, ["echo neutral", "echo needs-tool"], "postsubmit")]
    expected = [((mac_only,), output)]
    if local_stop != "unclean":
        expected.append(
            ((needs_tool,), output / POSTSUBMIT_FALLBACK_EVIDENCE_DIRECTORY)
        )
    assert local_runs == expected
    if farm_failure:
        assert farm_failure in capsys.readouterr().err
    assert (output / FARM_EVIDENCE_DIRECTORY / "gate-001.stdout.log").is_file()


def test_postsubmit_names_a_crashed_worker_test_and_refuses_a_collection_error(
    tmp_path: Path,
) -> None:
    from tools import molt_dev_queue as queue

    # xdist reports a crashed worker's test without the node ID property
    # (verdict 1ab0b6eff8); its file, classname and name rebuild that ID.
    report = tmp_path / "gate-001.junit.xml"
    report.write_text(
        '<testsuite><testcase file="tests/test_value.py" '
        'classname="tests.test_value.TestValue" name="test_value[a.b]">'
        "<error/></testcase></testsuite>",
        encoding="utf-8",
    )
    assert queue._postsubmit_failures(tmp_path) == (
        "tests/test_value.py::TestValue::test_value[a.b]",
    )
    report.write_text(
        '<testsuite><testcase classname="" name="tests.test_value">'
        "<error/></testcase></testsuite>",
        encoding="utf-8",
    )
    with pytest.raises(DriverError, match="names no collected test"):
        queue._postsubmit_failures(tmp_path)


def test_postsubmit_reads_owned_attempts_and_their_flakes(tmp_path: Path) -> None:
    from tools import molt_dev_queue as queue

    flaky = "tests/test_value.py::test_flaky"
    failures = []
    for index, relative in enumerate(
        (
            "heavy-rest",
            "heavy-rest-2",
            "postsubmit-rest-1",
            "postsubmit-rest-2/heavy-rest",
            "postsubmit-rest-2/gate-001.isolation/continue-1",
        )
    ):
        directory = tmp_path / relative
        directory.mkdir(parents=True)
        node = f"tests/test_value.py::test_failure_{index}"
        failures.append(node)
        _junit_report(
            directory / "gate-001.junit.xml", {node: "failed", flaky: "failed"}
        )
    (tmp_path / "postsubmit-rest-1" / "flakes.json").write_text(
        json.dumps([{"gate": "g", "tests": [flaky], "evidence": "e"}]),
        encoding="utf-8",
    )
    # A gate's arbitrary scratch output cannot contribute a failure or hide
    # one by claiming it passed alone.
    for name in (
        "scratch",
        "postsubmit-rest-1-scratch",
        "heavy-rest-2-scratch",
        "attempt-2-scratch",
    ):
        scratch = tmp_path / name
        scratch.mkdir()
        _junit_report(scratch / "gate-001.junit.xml", {"unrelated": "failed"})
        (scratch / "flakes.json").write_text(
            json.dumps([{"tests": failures}]), encoding="utf-8"
        )
    assert set(queue._postsubmit_failures(tmp_path)) == set(failures)
    assert molt_dev_gates.recorded_flaky_tests(tmp_path) == {flaky}


@pytest.mark.parametrize("successful_report", [True, False])
def test_postsubmit_requires_junit_beside_the_successful_stream(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, successful_report: bool
) -> None:
    from types import SimpleNamespace
    from tools import molt_dev_policy, molt_dev_queue as queue

    gate = SelectedGate(
        ("python", "-m", "pytest", "tests/gate.py"), ("python",), pytest=True
    )
    runtime = _heavy_runtime(molt_dev_gates, tmp_path, [gate], lambda *args: None)
    output = tmp_path / "output"
    output.mkdir()
    successful = output / "postsubmit-rest-1"
    successful.mkdir()
    runtime.passed_logs[molt_dev_gates.display(gate.command)] = (
        successful / "gate-001.stdout.log"
    )
    report_dir = successful if successful_report else output
    _junit_report(
        report_dir / "gate-001.junit.xml", {"tests/gate.py::test_ok": "passed"}
    )
    prepared = SimpleNamespace(
        runnable=lambda: [gate], environments={}, fingerprints={}, deferred=()
    )
    config = SimpleNamespace(
        prepare=lambda *args, **kwargs: prepared,
        cargo_outputs=lambda *args: {},
    )
    driver = SimpleNamespace(
        _assert_integration_source=lambda *args: None,
        gate_environment=lambda *args, **kwargs: None,
        _gate_runtime=lambda *args, **kwargs: runtime,
        _IntegrationProgress=lambda: None,
    )
    monkeypatch.setattr(queue, "_driver", lambda: driver)
    paths = SimpleNamespace(evidence=tmp_path / "evidence")
    monkeypatch.setattr(queue, "queue_paths", lambda _repo: paths)
    monkeypatch.setattr(
        molt_dev_policy,
        "select_landing_gates",
        lambda *args, **kwargs: (None, config, (), [gate], ()),
    )
    monkeypatch.setattr(
        molt_dev_gates, "run_selected_gates", lambda *args, **kwargs: None
    )
    git = SimpleNamespace(repo=tmp_path)
    if successful_report:
        assert queue._run_postsubmit_gates(git, "0" * 40, None, output) == ()
    else:
        with pytest.raises(DriverError, match="passing pytest omitted its JUnit"):
            queue._run_postsubmit_gates(git, "0" * 40, None, output)


def test_postsubmit_revert_commands_restore_exact_green_across_a_merge(tmp_path):
    from tools import molt_dev_queue as queue

    repo = tmp_path / "repo"
    _init_repo(repo)
    base = _commit_file(repo, "original.py", "base\n", "green")
    _git(repo, "switch", "-c", "lane/change")
    first = _commit_file(repo, "lane.py", "one\n", "lane first")
    second = _commit_file(repo, "lane.py", "two\n", "lane second")
    _git(repo, "switch", "main")
    main = _commit_file(repo, "main.py", "main\n", "main change")
    _git(repo, "merge", "--no-ff", "-m", "landing", "lane/change")
    head = _git(repo, "rev-parse", "HEAD").stdout.strip()
    suspects, commands = queue._postsubmit_reverts(molt_dev.Git(repo), head, base)
    assert set(suspects) == {first, second, main, head}
    assert commands == [
        f"git revert --no-edit -m 1 {head}",
        f"git revert --no-edit {main}",
    ]
    for command in commands:
        _git(repo, *shlex.split(command)[1:])
    assert (
        _git(repo, "rev-parse", "HEAD^{tree}").stdout
        == _git(repo, "rev-parse", base + "^{tree}").stdout
    )


def test_landings_and_postsubmit_run_apart_and_each_repins_to_newest_main(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The landing runner starts postsubmit and never waits for it; a landing
    updates only the next tip while a sweep is active."""
    from tools import molt_dev_queue as queue

    _init_repo(tmp_path)
    initial = _commit_file(tmp_path, "initial.py", "initial\n", "initial")
    _git(tmp_path, "update-ref", "refs/remotes/origin/main", initial)
    paths = queue.QueuePaths(
        tmp_path / "queue", tmp_path / "sandbox", tmp_path / "evidence"
    )
    requests = ["first"]
    events = []
    published = 0
    monkeypatch.setattr(molt_dev.Git, "fetch", lambda *_args: None)
    monkeypatch.setattr(queue, "queue_paths", lambda _repo: paths)
    monkeypatch.setattr(
        queue,
        "integration_controller",
        lambda args: args.pinned_controller or "candidate",
    )
    monkeypatch.setattr(queue, "retire_old_records", lambda *_args, **_kwargs: None)
    monkeypatch.setattr(queue, "pending", lambda _paths: list(requests))

    def publish(name: str) -> None:
        nonlocal published
        published += 1
        head = _commit_file(tmp_path, f"{name}-{published}.py", "change\n", name)
        _git(tmp_path, "update-ref", "refs/remotes/origin/main", head)

    def land(
        args: argparse.Namespace, git: molt_dev.Git, selected: queue.QueuePaths
    ) -> bool:
        assert requests and selected == paths
        requests.clear()
        publish("landed")
        events.append(f"push-{published}")
        return False

    def postsubmit(args, git, selected):
        assert args.pinned_controller == f"main-{published}", (
            "old driver qualified new main"
        )
        events.append(f"postsubmit-{published}")
        head = git.rev_parse("refs/remotes/origin/main")
        _git(tmp_path, "update-ref", queue.LAST_GREEN_REF, head)
        if published == 1:
            requests.append("queued during postsubmit")  # it does not cancel
            publish("fast")  # main moved: the next run takes the newest head
        return queue.PostsubmitStatus.GREEN

    runners = {"run": queue.cmd_queue_run, "postsubmit": queue.cmd_queue_postsubmit}

    def repin(args, argv):
        assert queue._runner_lock_free(paths.runner_lock), (
            "controller handoff retained runner lock"
        )
        events.append(f"repin-{argv[1]}-{published}")
        return runners[argv[1]](
            argparse.Namespace(
                **{**vars(args), "pinned_controller": f"main-{published}"}
            )
        )

    monkeypatch.setattr(queue, "_land_one_batch", land)
    monkeypatch.setattr(queue, "_postsubmit", postsubmit)
    monkeypatch.setattr(queue, "run_from_pinned_controller", repin)
    monkeypatch.setattr(
        queue, "_start_postsubmit", lambda *_args: events.append("start-postsubmit")
    )
    args = argparse.Namespace(
        repo=str(tmp_path), remote="origin", branch="main", pinned_controller=None
    )
    assert queue.cmd_queue_run(args) == EXIT_OK
    assert (
        queue.cmd_queue_postsubmit(
            argparse.Namespace(**{**vars(args), "pinned_controller": "main-1"})
        )
        == EXIT_OK
    )
    assert events == [
        "push-1",
        "start-postsubmit",
        "repin-run-1",
        "start-postsubmit",
        "postsubmit-1",
        "repin-postsubmit-2",
        "postsubmit-2",
    ]
    assert requests == ["queued during postsubmit"]


@pytest.fixture(scope="module")
def _origin_seed(tmp_path_factory):
    """Provision immutable starting history once; every test gets its own copy."""
    root = tmp_path_factory.mktemp("integration-seed")
    fixture = GitFixture(root / "origin.git", root / "work")
    seed = fixture.work
    _init_repo(seed)
    (seed / "tools").mkdir()
    (seed / "tools/proof_plan.toml").write_text(
        'always = ["echo integration-policy"]\n', encoding="utf-8"
    )
    _git(seed, "add", "tools/proof_plan.toml")
    _commit_file(seed, "README.md", "seed\n", "seed: initial commit")
    publish_git_fixture(fixture)
    return fixture


def _copy_origin_fixture(
    tmp_path: Path, seed: GitFixture, monkeypatch: pytest.MonkeyPatch
) -> tuple[Path, Path]:
    # These repositories exercise generic shell gates, not the caller's venv.
    # Interpreter-selection tests construct and select their own environments.
    for key in (
        "MOLT_VENV",
        "UV_PROJECT_ENVIRONMENT",
        "VIRTUAL_ENV",
        "MOLT_UV_PROJECT_PYTHON",
        "MOLT_UV_PROJECT_PURPOSE",
    ):
        monkeypatch.delenv(key, raising=False)
    fixture = GitFixture(tmp_path / "origin.git", tmp_path / "work")
    copy_git_fixture(seed, fixture, role=GitFixtureRole.SUBJECT)
    return fixture.origin, fixture.work


@pytest.fixture
def origin_and_clone(tmp_path, _origin_seed, monkeypatch, isolated_checkout_artifacts):
    """Independent real bare origin and working clone for each integration.

    Copy files, never hardlink them: tests mutate refs, hooks, config and objects.
    Subject fetch/rebase/push operations still use real Git. Prepared indexes,
    tracking refs and source come from the same immutable seed.
    """
    return _copy_origin_fixture(tmp_path, _origin_seed, monkeypatch)


@pytest.fixture
def borrowed_gate_python(origin_and_clone, monkeypatch):
    """Host-tool gates explicitly borrow the interpreter named in their argv."""
    monkeypatch.setenv("MOLT_VENV", sys.prefix)


@pytest.fixture
def driver_origin_and_clone(
    tmp_path: Path,
    driver_history_seed: GitFixture,
    monkeypatch: pytest.MonkeyPatch,
    isolated_checkout_artifacts: Path,
) -> tuple[Path, Path]:
    """`origin_and_clone` whose main already carries this checkout's driver."""
    return _copy_origin_fixture(tmp_path, driver_history_seed, monkeypatch)


def _make_gate_venv(path: Path, token: str | None) -> Path:
    from tests.python_environment_test_support import create_test_venv

    create_test_venv(path)
    # The private copy uses this interpreter's venv scheme. Actual selected-Python
    # execution below proves prefix, imports, encoding and shell activation;
    # fixture setup needs no guarded interpreter just to repeat this path query.
    site = Path(
        sysconfig.get_path(
            "purelib",
            scheme="venv",
            vars={
                "base": str(path),
                "platbase": str(path),
                "installed_base": str(path),
                "installed_platbase": str(path),
            },
        )
    )
    if token is not None:
        (site / "molt_gate_selection_marker.py").write_text(
            f"TOKEN = {token!r}\n", encoding="utf-8"
        )
    return site


def _gate_shell_command(*argv: str) -> str:
    return subprocess.list2cmdline(argv) if os.name == "nt" else shlex.join(argv)


def _gate_caller_env(hostile: Path) -> ProcessEnvironmentBuilder:
    env = ProcessEnvironmentBuilder(os.environ)
    for key in (
        "MOLT_VENV",
        "UV_PROJECT_ENVIRONMENT",
        "VIRTUAL_ENV",
        "MOLT_UV_PROJECT_PYTHON",
        "MOLT_UV_PROJECT_PURPOSE",
    ):
        env.pop(key, None)
    env.update(
        PATH=str(hostile / ("Scripts" if os.name == "nt" else "bin"))
        + os.pathsep
        + env.get("PATH", ""),
        VIRTUAL_ENV=str(hostile),
        PYTHONUTF8="0",
        PYTHONIOENCODING="ascii",
        MOLT_GATE_CALLER_VALUE="retained λ",
    )
    return env


@pytest.mark.parametrize(
    "selection",
    [
        "checkout",
        "MOLT_VENV",
        # Each provisions a managed image (64-76 s, 2026-11-13); "checkout"
        # keeps the managed path in presubmit and postsubmit runs these.
        pytest.param("UV_PROJECT_ENVIRONMENT", marks=pytest.mark.slow),
        "worktree-main",
        pytest.param("worktree-own", marks=pytest.mark.slow),
    ],
)
def test_run_gate_activates_selected_project_python(drv, tmp_path, selection):
    from tests.uv_environment_test_support import shared_environment

    repo = tmp_path / "main"
    repo.mkdir()
    main_repo = repo
    if selection.startswith("worktree-"):
        _init_repo(repo)
        _commit_file(repo, "README.md", "fixture\n", "fixture")
        repo = tmp_path / "worktree"
        _git(main_repo, "worktree", "add", "-q", "-b", "gate-test", str(repo))
    hostile = tmp_path / "hostile"
    _make_gate_venv(hostile, None)
    env = _gate_caller_env(hostile)
    if selection == "worktree-main":
        _make_gate_venv(main_repo / ".venv", "main must not run")
        with pytest.raises(DriverError, match="development environment not selected"):
            drv.run_gate(
                "python -c 'raise SystemExit(0)'",
                repo,
                drv.prepare_gate_environment(
                    repo, ProcessEnvironment(env), requires_python=True
                ),
            )
        return
    managed = selection != "MOLT_VENV"
    if managed:
        selected = shared_environment(tmp_path, repo, tmp_path / "artifacts")
        env["MOLT_EXT_ROOT"] = str(tmp_path / "artifacts")
        if selection == "UV_PROJECT_ENVIRONMENT":
            env["UV_PROJECT_ENVIRONMENT"] = os.path.relpath(selected, repo)
    else:
        selected = tmp_path / "explicit environment"
        _make_gate_venv(selected, "selected λ")
        env["MOLT_VENV"] = str(selected)
        env["UV_PROJECT_ENVIRONMENT"] = str(hostile)
    script = tmp_path / "observe.py"
    script.write_text(
        "import json, os, sys\nfrom pathlib import Path\n"
        "TOKEN = None\n"
        "if os.environ.get('MOLT_VENV'):\n from molt_gate_selection_marker import TOKEN\n"
        "Path(sys.argv[1]).write_text(json.dumps({\n"
        " 'token': TOKEN, 'prefix': sys.prefix,\n"
        " 'virtual_env': os.environ['VIRTUAL_ENV'],\n"
        " 'molt_venv': os.environ.get('MOLT_VENV'),\n"
        " 'caller': os.environ['MOLT_GATE_CALLER_VALUE'],\n"
        " 'utf8': sys.flags.utf8_mode, 'encoding': sys.stdout.encoding,\n"
        "}), encoding='utf-8')\n",
        encoding="utf-8",
    )
    outputs = [tmp_path / "first.json", tmp_path / "second.json"]
    command = " && ".join(
        _gate_shell_command("python", str(script), str(output)) for output in outputs
    )
    before = dict(env)
    assert (
        drv.run_gate(
            command,
            repo,
            drv.prepare_gate_environment(
                repo, ProcessEnvironment(env), requires_python=True
            ),
        )
        == 0
    )
    assert dict(env) == before
    expected = {
        "token": None if managed else "selected λ",
        "prefix": str(selected),
        "virtual_env": str(selected),
        "molt_venv": None if managed else str(selected),
        "caller": "retained λ",
        "utf8": 1,
        "encoding": "utf-8",
    }
    assert [json.loads(path.read_text(encoding="utf-8")) for path in outputs] == [
        expected,
        expected,
    ]
    assert (
        drv.run_gate(
            'python -c "raise SystemExit(23)"',
            repo,
            drv.prepare_gate_environment(
                repo, ProcessEnvironment(env), requires_python=True
            ),
        )
        == 23
    )
    if managed:
        assert (
            drv.run_gate(
                (
                    "python",
                    "-I",
                    "-E",
                    "-c",
                    "import sys; assert sys.pycache_prefix == sys.argv[1]; "
                    "assert not sys.dont_write_bytecode",
                    str(selected.parent / ".bytecode"),
                ),
                repo,
                drv.prepare_gate_environment(
                    repo, ProcessEnvironment(env), requires_python=True
                ),
            )
            == 0
        )
        with pytest.raises(DriverError, match="requires structured argv"):
            drv._gate_environment(
                "echo before && " + _gate_shell_command("python", "-I", "-c", "pass"),
                repo,
                drv.prepare_gate_environment(
                    repo, ProcessEnvironment(env), requires_python=True
                ),
            )
        with pytest.raises(DriverError, match="cache prefix conflicts"):
            drv._gate_environment(
                "echo before && "
                + _gate_shell_command(
                    "python",
                    "-X",
                    f"pycache_prefix={tmp_path / 'foreign-cache'}",
                    "-c",
                    "pass",
                ),
                repo,
                drv.prepare_gate_environment(
                    repo, ProcessEnvironment(env), requires_python=True
                ),
            )


# cargo_execution_policy reads the four wrapper names as one tuple, in a direct
# and a configured half; one name from each half covers both spellings.
@pytest.mark.parametrize(
    "wrapper", ["RUSTC_WRAPPER", "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER"]
)
def test_run_gate_compound_shell_preserves_durable_cargo_environment(
    drv, tmp_path, wrapper, short_cargo_cache
):
    from tests.uv_environment_test_support import shared_environment

    repo = tmp_path / "source"
    repo.mkdir()
    shared = shared_environment(tmp_path, repo, tmp_path / "artifacts")
    env = _gate_caller_env(tmp_path / "hostile")
    env["MOLT_EXT_ROOT"] = str(tmp_path / "artifacts")
    for key in (
        "RUSTC_WRAPPER",
        "RUSTC_WORKSPACE_WRAPPER",
        "CARGO_BUILD_RUSTC_WRAPPER",
        "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
    ):
        env.pop(key, None)
    scratch = tmp_path / "one-command-scratch"
    scratch.mkdir()
    env.update(
        MOLT_RUST_COMPILER_CACHE="off",
        CARGO_INCREMENTAL="1",
        TMPDIR=str(scratch),
        TMP=str(scratch),
        TEMP=str(scratch),
    )
    env[wrapper] = str(tmp_path / "operator-wrapper")
    script = tmp_path / "observe.py"
    script.write_text(
        "import json, os, sys\n"
        "from pathlib import Path\n"
        "keys = ('TMPDIR', 'TMP', 'TEMP', 'CARGO_INCREMENTAL', "
        "sys.argv[2])\n"
        "observed = {key: os.environ.get(key) for key in keys}\n"
        "observed.update(prefix=sys.prefix, cache=sys.pycache_prefix, "
        "no_write=sys.dont_write_bytecode)\n"
        "Path(sys.argv[1]).write_text(json.dumps(observed), encoding='utf-8')\n",
        encoding="utf-8",
    )
    outputs = [tmp_path / "first.json", tmp_path / "second.json"]
    command = " && ".join(
        _gate_shell_command("python", str(script), str(output), wrapper)
        for output in outputs
    )
    before = dict(env)
    assert (
        drv.run_gate(
            command,
            repo,
            drv.prepare_gate_environment(
                repo, ProcessEnvironment(env), requires_python=True
            ),
        )
        == 0
    )
    assert dict(env) == before
    first, second = [json.loads(path.read_text(encoding="utf-8")) for path in outputs]
    assert first == second
    assert first["prefix"] == str(shared)
    assert first["cache"] == str(shared.parent / ".bytecode")
    assert first["no_write"] is False
    assert first[wrapper] == env[wrapper]
    # Mode off admits the operator wrapper and keeps the caller's incrementality.
    assert first["CARGO_INCREMENTAL"] == "1"
    # No compiler-cache server keeps a temporary directory: the caller's
    # scratch reaches the command unchanged.
    assert first["TMPDIR"] == first["TMP"] == first["TEMP"] == str(scratch)


@pytest.mark.parametrize("selector", ["MOLT_VENV", "UV_PROJECT_ENVIRONMENT"])
def test_run_gate_invalid_selected_venv_never_launches_shell(drv, tmp_path, selector):
    repo = tmp_path / "repo"
    repo.mkdir()
    _make_gate_venv(repo / ".venv", "valid fallback must not run")
    env = _gate_caller_env(repo / ".venv")
    env[selector] = "missing-environment"
    if selector == "MOLT_VENV":
        env["UV_PROJECT_ENVIRONMENT"] = str(repo / ".venv")
    before = dict(env)
    message = (
        "environment Python not found"
        if selector == "MOLT_VENV"
        else "managed development image refused"
    )
    with pytest.raises(DriverError, match=message):
        drv.run_gate(
            "echo should-not-run > launched.txt",
            repo,
            drv.prepare_gate_environment(
                repo, ProcessEnvironment(env), requires_python=True
            ),
        )
    assert not (repo / "launched.txt").exists()
    assert dict(env) == before


def test_run_gate_invalid_worktree_venv_does_not_fall_back_to_main(drv, tmp_path):
    main = tmp_path / "main"
    _init_repo(main)
    _commit_file(main, "README.md", "fixture\n", "fixture")
    _make_gate_venv(main / ".venv", "main must not run")
    work = tmp_path / "work"
    _git(main, "worktree", "add", "-q", "-b", "gate-test", str(work))
    (work / ".venv").mkdir()
    with pytest.raises(DriverError, match="development environment not selected"):
        drv.run_gate(
            ("python", "-c", "raise SystemExit(0)"),
            work,
            drv.prepare_gate_environment(
                work,
                ProcessEnvironment(_gate_caller_env(main / ".venv")),
                requires_python=True,
            ),
        )
    assert not (work / "launched.txt").exists()


def test_run_gate_missing_project_venv_refuses_python_but_allows_generic_shell(
    drv, tmp_path
):
    env = _gate_caller_env(tmp_path / "absent")
    with pytest.raises(DriverError, match="development environment not selected"):
        drv.run_gate(
            'python -c "raise SystemExit(0)"',
            tmp_path,
            drv.prepare_gate_environment(
                tmp_path, ProcessEnvironment(env), requires_python=True
            ),
        )
    assert (
        drv.run_gate(
            "echo generic > observed.txt",
            tmp_path,
            drv.prepare_gate_environment(
                tmp_path, ProcessEnvironment(env), requires_python=False
            ),
        )
        == 0
    )
    assert (tmp_path / "observed.txt").read_text(encoding="utf-8").strip() == "generic"
    if os.name != "nt":
        # POSIX sh reports unmatched quotes; cmd.exe accepts that spelling.
        assert (
            drv.run_gate(
                'echo "unterminated',
                tmp_path,
                drv.prepare_gate_environment(
                    tmp_path, ProcessEnvironment(env), requires_python=False
                ),
            )
            != 0
        )


def test_run_gate_missing_selected_python_alias_never_uses_host_path(drv, tmp_path):
    selected = tmp_path / ".venv"
    _make_gate_venv(selected, "selected")
    alias = selected / ("Scripts/python3.exe" if os.name == "nt" else "bin/python3")
    alias.unlink(missing_ok=True)
    env = _gate_caller_env(tmp_path / "unused")
    env["MOLT_VENV"] = str(selected)
    with pytest.raises(
        DriverError, match="virtualenv command 'python3' not executable"
    ):
        drv.run_gate(
            'python3 -c "raise SystemExit(0)"',
            tmp_path,
            drv.prepare_gate_environment(
                tmp_path, ProcessEnvironment(env), requires_python=True
            ),
        )


@pytest.mark.parametrize("head", ['"python"', '"python3"', '"python.exe"'])
def test_run_gate_quoted_windows_python_requires_project_environment(
    drv, tmp_path, monkeypatch, head
):
    install_module_os_view(monkeypatch, drv, name="nt")
    monkeypatch.setattr(
        drv,
        "_run_live_gate",
        lambda *args, **kwargs: pytest.fail("host shell launched"),
    )
    with pytest.raises(DriverError, match="development environment not selected"):
        drv.run_gate(
            f'{head} -c "raise SystemExit(0)"',
            tmp_path,
            drv.prepare_gate_environment(
                tmp_path,
                ProcessEnvironment(_gate_caller_env(tmp_path / "absent")),
                requires_python=True,
            ),
        )


def test_cmd_fix_uses_the_selected_environment_without_per_command_wrappers(
    drv, tmp_path, monkeypatch
):
    repo = tmp_path / "repo"
    repo.mkdir()
    selected = tmp_path / "explicit environment"
    site = _make_gate_venv(selected, "selected")
    events = tmp_path / "events.jsonl"
    recorder = (
        "import json, sys\n"
        "from pathlib import Path\n"
        f"with Path({str(events)!r}).open('a', encoding='utf-8') as stream:\n"
        " stream.write(json.dumps([sys.prefix, sys.argv[1:]]) + '\\n')\n"
    )
    (repo / "tools").mkdir()
    for name in ("encoding_gate.py", "generators.py"):
        (repo / "tools" / name).write_text(recorder, encoding="utf-8")
    # The checkout's plan declares the repairs; fix binds them to the empty
    # tree, so the generator step renders every reproducible generator.
    (repo / "tools" / "proof_plan.toml").write_text(
        'repair = ["python tools/encoding_gate.py --fix", "python -m ruff format .",'
        ' "python tools/generators.py write --changed-since'
        ' {integration_upstream_commit}"]\n',
        encoding="utf-8",
    )
    (site / "ruff.py").write_text(recorder, encoding="utf-8")
    monkeypatch.setenv("MOLT_VENV", str(selected))
    monkeypatch.setenv("UV_PROJECT_ENVIRONMENT", str(tmp_path / "wrong uv"))
    assert drv.cmd_fix(_ns(drv, repo=str(repo))) == 0
    empty_tree = _git(
        repo, "hash-object", "-t", "tree", "--stdin", input_text=""
    ).stdout.strip()
    assert [
        json.loads(line) for line in events.read_text(encoding="utf-8").splitlines()
    ] == [
        [str(selected), ["--fix"]],
        [str(selected), ["format", "."]],
        [str(selected), ["write", "--changed-since", empty_tree]],
        [str(selected), ["check"]],
    ]


# --------------------------------------------------------------------------
# Hazard 10: gate manifest selection (pure, no git) — and committed-manifest lint
# --------------------------------------------------------------------------


def test_selected_rules_share_one_pytest_invocation_for_equal_requirements(
    drv, tmp_path
):
    source = """
always = ["python tools/check_a.py"]
[[rule]]
name = "first"
globs = ["src/a/**"]
gates = ["python tools/check_first.py"]
pytest = ["tests/test_a.py", "tests/test_shared.py"]
toolchains = ["python"]
[[rule]]
name = "second"
globs = ["src/b/**"]
gates = ["cargo test -p b"]
pytest = ["tests/test_shared.py", "tests/test_b.py::test_one"]
toolchains = ["python"]
[[rule]]
name = "unmatched"
globs = ["src/c/**"]
gates = []
pytest = ["tests/test_c.py"]
toolchains = ["python"]
"""
    (tmp_path / "tests").mkdir()
    for name in ("a", "b", "c", "shared"):
        (tmp_path / "tests" / f"test_{name}.py").write_text("", encoding="utf-8")
    cfg = GateConfig.parse(source, "equal-requirement pytest fixture", root=tmp_path)
    gates, matched = cfg.select(["src/a/x.py", "src/b/y.py"])
    gates = [gate.command for gate in gates]
    assert [rule.name for rule in matched] == ["first", "second"]
    # Equal envelopes and tools share one run after the explicit gates.
    assert gates == [
        "python tools/check_a.py",
        "python tools/check_first.py",
        "cargo test -p b",
        (
            "python",
            "-m",
            "pytest",
            "-q",
            "-n",
            "auto",
            "--molt-worker-memory-gb=2.5",
            "tests/test_a.py",
            "tests/test_shared.py",
            "tests/test_b.py::test_one",
        ),
    ]


@pytest.mark.parametrize("duplicate_explicit", [False, True])
def test_landing_cohorts_join_overlaps_and_all_target_owners(
    drv, tmp_path, monkeypatch, duplicate_explicit
):
    from tools import proof_plan

    (tmp_path / "tests").mkdir()
    for name in ("light", "also", "shared", "heavy", "nodes", "parameter"):
        (tmp_path / "tests" / f"{name}.py").touch()
    # Raw explicit commands reserve template braces; the structured-only case
    # independently keeps the full opaque payload, including {value}.
    payload = (
        "x::y / & 'quotes' [nested]"
        if duplicate_explicit
        else "x::y / & 'quotes' {value} [nested]"
    )
    parameter = f"tests/parameter.py::test_literal[{payload}]"
    prefix = ("python", "-m", "pytest", "-q", "-n", "auto")
    compiled = (
        *prefix,
        "--molt-worker-memory-gb=6.25",
        "tests/shared.py",
        "tests/nodes.py",
        "tests/heavy.py",
        "tests/nodes.py::test_heavy",
        parameter,
    )
    policy = """
always = []
[[command]]
pytest = ["tests/light.py", "tests/also.py", "tests/shared.py", "tests/nodes.py", "tests/parameter.py"]
pytest_worker_memory_gb = 0.5
[[command]]
pytest = ["tests/heavy.py", "tests/nodes.py::test_heavy"]
pytest_worker_memory_gb = 6.25
[[rule]]
name = "pure"
globs = ["src/**"]
gates = []
pytest = ["tests/light.py", "tests/shared.py", "tests/nodes.py", "tests/also.py"]
toolchains = ["python"]
[[rule]]
name = "compiled"
globs = ["src/**"]
gates = []
pytest = ["tests/heavy.py", "tests/shared.py", "tests/nodes.py::test_heavy", PARAMETER]
toolchains = ["python", "cargo"]
""".replace("PARAMETER", json.dumps(parameter))
    if duplicate_explicit:
        # Later deduplication must still address the existing explicit command
        # after earlier new cohorts have been selected for insertion.
        policy += (
            '\n[[rule]]\nname = "explicit"\nglobs = ["src/**"]\n'
            f"gates = [{json.dumps(shlex.join(compiled))}]\n"
            'toolchains = ["python", "sdk"]\n'
        )
    config = GateConfig.parse(policy, "target-owned resource cohorts", root=tmp_path)

    def unexpected_probe(*_args, **_kwargs):
        pytest.fail("cohort selection probed the filesystem after admission")

    with monkeypatch.context() as patch:
        patch.setattr(proof_plan.os, "listdir", unexpected_probe)
        patch.setattr(Path, "stat", unexpected_probe)
        patch.setattr(Path, "lstat", unexpected_probe)
        gates, matched = config.select(["src/changed.py"])
    assert [rule.name for rule in matched] == ["pure", "compiled"] + (
        ["explicit"] if duplicate_explicit else []
    )
    assert [(gate.command, gate.toolchains) for gate in gates] == [
        (
            (*prefix, "--molt-worker-memory-gb=0.5", "tests/light.py", "tests/also.py"),
            ("python",),
        ),
        (
            shlex.join(compiled) if duplicate_explicit else compiled,
            ("python", "sdk", "cargo") if duplicate_explicit else ("python", "cargo"),
        ),
    ]
    assert all(gate.pytest for gate in gates)
    targets = [
        arg
        for gate in gates
        for arg in (
            shlex.split(gate.command) if isinstance(gate.command, str) else gate.command
        )
        if arg.startswith("tests/")
    ]
    assert len(targets) == len(set(targets)) == 7
    assert gates[0].collection_command is None
    assert gates[1].collection_command[-3:] == (
        "tests/nodes.py::test_heavy",
        parameter,
        "--collect-only",
    )
    assert "tests/nodes.py" not in gates[1].collection_command
    assert "tests/shared.py" not in gates[1].collection_command


def test_selected_rules_run_each_pytest_selection_on_its_own(drv, tmp_path):
    source = """
[[rule]]
name = "first"
globs = ["src/a/**"]
gates = []
pytest = ["tests/test_a.py"]
pytest_select = [{ k = "fast or quick", targets = ["tests/test_b.py"] }]
toolchains = ["python"]
[[rule]]
name = "second"
globs = ["src/b/**"]
gates = []
pytest_select = [
  { k = "fast or quick", targets = ["tests/test_b.py"] },
  { m = "not slow", targets = ["tests/test_b.py"] },
]
toolchains = ["python"]
"""
    (tmp_path / "tests").mkdir()
    for name in ("a", "b"):
        (tmp_path / "tests" / f"test_{name}.py").write_text("", encoding="utf-8")
    cfg = GateConfig.parse(source, "pytest selection fixture", root=tmp_path)
    gates, _ = cfg.select(["src/a/x.py", "src/b/y.py"])
    gates = [gate.command for gate in gates]
    prefix = (
        "python",
        "-m",
        "pytest",
        "-q",
        "-n",
        "auto",
        "--molt-worker-memory-gb=2.5",
    )
    # A selection applies to every target of its run, so it never merges
    # into the shared run; an identical selection runs once.
    assert gates == [
        (*prefix, "tests/test_a.py"),
        (*prefix, "-k", "fast or quick", "tests/test_b.py"),
        (*prefix, "-m", "not slow", "tests/test_b.py"),
    ]
    assert set(cfg.prerequisites) == {
        "local.first.pytest",
        "local.first.pytest-select-0",
        "local.second.pytest-select-0",
        "local.second.pytest-select-1",
    }


def test_selector_prerequisites_override_inherit_and_union_without_dropping_owners(
    tmp_path,
):
    (tmp_path / "tests").mkdir()
    (tmp_path / "tests/test_a.py").touch()
    source = """
[[toolchain_policy]]
name = "python"
[[toolchain_policy]]
name = "cargo"
[[rule]]
name = "first"
globs = ["src/first.py"]
gates = ["cargo check"]
toolchains = ["python", "cargo"]
pytest_select = [
  {k="pure", targets=["tests/test_a.py"], toolchains=["python"]},
  {m="compiled", targets=["tests/test_a.py"]},
]
[[rule]]
name = "second"
globs = ["src/second.py"]
gates = []
toolchains = ["cargo"]
pytest_select = [{k="pure", targets=["tests/test_a.py"]}]
"""
    config = GateConfig.parse(source, "selector prerequisites", root=tmp_path)
    first, _ = config.select(["src/first.py"])
    assert [(gate.pytest, gate.toolchains) for gate in first] == [
        (False, ("python", "cargo")),
        (True, ("python",)),
        (True, ("python", "cargo")),
    ]
    both, _ = config.select(["src/first.py", "src/second.py"])
    assert [gate.command for gate in both] == [gate.command for gate in first]
    assert both[1].toolchains == ("python", "cargo")
    assert both[2].toolchains == first[2].toolchains


@pytest.mark.parametrize("toolchains", ["[]", '["python", "python"]', '["missing"]'])
def test_gate_driver_rejects_invalid_selector_prerequisites(drv, tmp_path, toolchains):
    (tmp_path / "tests").mkdir()
    (tmp_path / "tests/test_a.py").touch()
    source = f"""
[[toolchain_policy]]
name = "python"
[[rule]]
name = "invalid"
globs = ["**"]
gates = []
toolchains = ["python"]
pytest_select = [{{k="pure", targets=["tests/test_a.py"], toolchains={toolchains}}}]
"""
    with pytest.raises(DriverError, match=r"pytest_select\[0\].*toolchains"):
        GateConfig.parse(source, "invalid selector prerequisites", root=tmp_path)


@pytest.mark.parametrize(
    "target,message",
    [
        ("-k", "must be a tests/ path"),
        ("", "must be a list of test paths"),
        ("src/test_x.py", "must be a tests/ path"),
        ("tests/../outside.py", "must be a tests/ path"),
        ("tests/missing.py", "does not exist"),
    ],
)
def test_gate_driver_rejects_invalid_batch_targets(drv, tmp_path, target, message):
    (tmp_path / "outside.py").write_text("", encoding="utf-8")
    source = f"""[[rule]]
name = "invalid"
globs = ["**"]
gates = []
pytest = [{json.dumps(target)}]
"""
    with pytest.raises(DriverError, match=message):
        GateConfig.parse(source, "invalid batch", root=tmp_path)


@pytest.mark.parametrize("platform_name", ["posix", "nt"])
def test_structured_gate_preserves_node_ids_without_a_shell(
    drv, tmp_path, monkeypatch, platform_name
):
    from tools import molt_dev_common

    install_module_os_view(monkeypatch, molt_dev_common, name=platform_name)
    targets = (
        "tests/test_x.py::test_one[spaces and & > 'quotes']",
        'tests/test_x.py::test_one["double quotes"]',
    )
    from tools.proof_plan import PytestMemoryUnits, local_pytest_argv

    command = local_pytest_argv(
        targets, memory_units=PytestMemoryUnits((), root=tmp_path)
    )
    observed = []

    def guarded(argv, **kwargs):
        observed.append(argv)
        return subprocess.CompletedProcess(argv, 0)

    monkeypatch.setattr(
        molt_dev_common.harness_memory_guard, "guarded_completed_process", guarded
    )
    assert (
        molt_dev_common._run_live_gate(
            command, repo=tmp_path, env=ProcessEnvironment({})
        )
        == 0
    )
    assert observed == [
        [
            "python",
            "-m",
            "pytest",
            "-q",
            "-n",
            "auto",
            "--molt-worker-memory-gb=2.5",
            *targets,
        ]
    ]


@pytest.mark.parametrize(
    "unit", ["0.0", "-1.0", "nan", "inf", "1e-100", "1e308", '"invalid"', "true"]
)
def test_gate_driver_rejects_malformed_declared_pytest_unit_before_admission(drv, unit):
    source = (
        '[[command]]\nargv = ["python", "-m", "pytest"]\n'
        'pytest = ["tests/test_x.py"]\n'
        f"pytest_worker_memory_gb = {unit}\n"
    )
    with pytest.raises(DriverError, match="invalid local gate policy"):
        GateConfig.parse(source, "invalid worker unit")


def test_run_gate_structured_arguments_use_selected_python(drv, tmp_path):
    repo = tmp_path / "source"
    repo.mkdir()
    selected = repo / ".venv"
    _make_gate_venv(selected, "selected")
    observed = repo / "observed.json"
    literal = "case[spaces & > 'quotes' and \"quotes\"]"
    script = (
        "import json,sys; from pathlib import Path; "
        "from molt_gate_selection_marker import TOKEN; "
        "Path(sys.argv[1]).write_text(json.dumps([TOKEN,sys.prefix,sys.argv[2]]), encoding='utf-8')"
    )
    command = ("python", "-c", script, str(observed), literal)
    assert (
        drv.run_gate(
            command,
            repo,
            drv.prepare_gate_environment(
                repo,
                ProcessEnvironment(_gate_caller_env(tmp_path / "absent")).updated(
                    {"MOLT_VENV": str(selected)}
                ),
                requires_python=True,
            ),
        )
        == 0
    )
    assert json.loads(observed.read_text(encoding="utf-8")) == [
        "selected",
        str(selected),
        literal,
    ]
    with pytest.raises(DriverError, match="development environment not selected"):
        drv.run_gate(
            command,
            tmp_path,
            drv.prepare_gate_environment(
                tmp_path,
                ProcessEnvironment(_gate_caller_env(tmp_path / "absent")),
                requires_python=True,
            ),
        )


def _write_gates(tmp_path: Path) -> Path:
    cfg = tmp_path / "gates.toml"
    cfg.write_text(
        """
always = ["echo always-ran"]

[[rule]]
name = "backend-native"
globs = ["runtime/molt-backend/**/*.rs"]
gates = ["echo backend-gate"]

[[rule]]
name = "frontend-python"
globs = ["src/molt/**/*.py"]
gates = ["echo python-gate"]
""",
        encoding="utf-8",
    )
    return cfg


def test_gate_manifest_selection_backend(drv, tmp_path):
    cfg = GateConfig.load(_write_gates(tmp_path))
    gates, matched = cfg.select(["runtime/molt-backend/src/lib.rs"])
    gates = [gate.command for gate in gates]
    assert "echo always-ran" in gates
    assert "echo backend-gate" in gates
    assert "echo python-gate" not in gates
    assert [r.name for r in matched] == ["backend-native"]


def test_gate_manifest_selection_python(drv, tmp_path):
    cfg = GateConfig.load(_write_gates(tmp_path))
    gates, matched = cfg.select(["src/molt/frontend.py"])
    gates = [gate.command for gate in gates]
    assert "echo python-gate" in gates
    assert "echo backend-gate" not in gates
    assert [r.name for r in matched] == ["frontend-python"]


def test_gate_manifest_always_runs(drv, tmp_path):
    # An unmatched change-class still runs `always` gates, nothing else.
    cfg = GateConfig.load(_write_gates(tmp_path))
    gates, matched = cfg.select(["docs/notes.txt"])
    gates = [gate.command for gate in gates]
    assert gates == ["echo always-ran"]
    assert matched == []


def test_gate_manifest_dedups_across_rules(drv, tmp_path):
    cfg_path = tmp_path / "g.toml"
    cfg_path.write_text(
        """
always = []
[[rule]]
name = "a"
globs = ["x/**"]
gates = ["echo shared", "echo a-only"]
[[rule]]
name = "b"
globs = ["y/**"]
gates = ["echo shared", "echo b-only"]
""",
        encoding="utf-8",
    )
    cfg = GateConfig.load(cfg_path)
    gates, _ = cfg.select(["x/1", "y/2"])
    gates = [gate.command for gate in gates]
    # 'echo shared' appears once, preserving first-seen order.
    assert gates == ["echo shared", "echo a-only", "echo b-only"]


def test_gate_manifest_rejects_bad_toml(drv, tmp_path):
    bad = tmp_path / "bad.toml"
    bad.write_text("[[rule]]\nname = 5\nglobs = []\ngates = []\n", encoding="utf-8")
    with pytest.raises(DriverError):
        GateConfig.load(bad)


def test_gate_manifest_missing_is_usage_error(drv, tmp_path):
    with pytest.raises(DriverError) as exc:
        GateConfig.load(tmp_path / "does_not_exist.toml")
    assert exc.value.code == EXIT_USAGE


# --------------------------------------------------------------------------
# Hazard 2: push confirmation by fetch+ancestor (not exit code)
# --------------------------------------------------------------------------


def test_verify_push_confirms_landed_tip(drv, origin_and_clone):
    origin, work = origin_and_clone
    tip = _commit_file(work, "a.py", "print(1)\n", "feat: a")
    _git(work, "push", "-q", "origin", "main")
    ns = _ns(drv, repo=str(work), remote="origin", branch="main", tip=tip, json=False)
    assert drv.cmd_verify_push(ns) == EXIT_OK


def test_verify_push_catches_non_landed_tip(drv, origin_and_clone):
    # A tip that was committed but NOT pushed must be reported as not landed,
    # regardless of any (hypothetically swallowed) push exit code.
    origin, work = origin_and_clone
    tip = _commit_file(work, "a.py", "print(1)\n", "feat: a (unpushed)")
    ns = _ns(drv, repo=str(work), remote="origin", branch="main", tip=tip, json=False)
    assert drv.cmd_verify_push(ns) == EXIT_FAIL


# --------------------------------------------------------------------------
# Hazard 1: rebase drops commits (patch-id survival)
# --------------------------------------------------------------------------


def test_integrate_detects_dropped_commit(drv, origin_and_clone):
    """An unmatched source patch in neither real Git range is a hard failure."""
    _, work = origin_and_clone
    git = drv.Git(work)
    upstream = git.rev_parse("origin/main")
    dropped = _commit_file(work, "feature.py", "x = 1\n", "feat: important change")
    pre = {dropped: git.patch_id(dropped)}
    assert pre[dropped] is not None
    _git(work, "checkout", "--detach", upstream)
    upstream = _commit_file(
        work, "unrelated.py", "other = 2\n", "unrelated incoming patch"
    )
    _git(work, "checkout", "main")
    assert git.patch_id(upstream) != pre[dropped]
    # Model a replay that discarded the source: candidate equals upstream.
    # Neither that candidate nor the pinned incoming span contains its patch.
    with pytest.raises(DriverError) as exc:
        drv._verify_no_dropped_commits(
            git, [dropped], pre, f"{upstream}..{upstream}", f"{dropped}..{upstream}"
        )
    assert "DROPPED COMMITS" in str(exc.value)
    assert git.short(dropped) in str(exc.value)


def test_integrate_accepts_already_upstream_by_patch_id(
    drv, origin_and_clone, monkeypatch
):
    """A real replay deduplicates an independently landed patch into no commits."""
    origin, work = origin_and_clone
    git = drv.Git(work)
    source = _commit_file(work, "shared.py", "value = 42\n", "feat: shared value")
    other = work.parent / "other"
    _git(work.parent, "clone", "-q", str(origin), str(other))
    _git(other, "config", "user.email", "dev2@molt.test")
    _git(other, "config", "user.name", "Other Dev")
    _commit_file(other, "upstream.txt", "independent\n", "advance upstream")
    _git(other, "fetch", "-q", str(work), source)
    _git(other, "cherry-pick", source)
    upstream = _git(other, "rev-parse", "HEAD").stdout.strip()
    assert upstream != source
    _git(other, "push", "-q", "origin", "main")

    commands = _record_driver_git_commands(drv, monkeypatch)
    assert drv.cmd_integrate(_integrate_ns(drv, repo=str(work))) == EXIT_OK
    assert git.head_sha() == upstream
    assert git.commits_in_range(f"{upstream}..HEAD") == []
    assert not git.is_ancestor(source, upstream)
    assert (work / "shared.py").read_text(encoding="utf-8") == "value = 42\n"
    assert (
        _git(work, "ls-remote", "origin", "refs/heads/main").stdout.split()[0]
        == upstream
    )
    replay = next(index for index, args in enumerate(commands) if args[0] == "rebase")
    # No candidate commits remain; survival must inspect the captured incoming
    # span and its distinct cherry-picked commit, not upstream..upstream.
    assert ["rev-list", f"{source}..{upstream}"] in commands[replay + 1 :]
    assert ["diff-tree", "-p", "--no-color", upstream] in commands[replay + 1 :]


def test_patch_id_stable_across_rebase(drv, origin_and_clone):
    # The same diff has the same patch-id even after the commit is replayed onto
    # a new base (the property the survival check relies on).
    origin, work = origin_and_clone
    git = drv.Git(work)
    src = _commit_file(work, "p.py", "a = 1\nb = 2\n", "feat: p")
    pid_before = git.patch_id(src)
    # Advance origin so a rebase is required, then rebase.
    other = work.parent / "other2"
    _git(work.parent, "clone", "-q", str(origin), str(other))
    _git(other, "config", "user.email", "d@molt.test")
    _git(other, "config", "user.name", "D")
    _commit_file(other, "unrelated.py", "z = 9\n", "chore: unrelated")
    _git(other, "push", "-q", "origin", "main")
    git.fetch("origin", "main")
    _git(work, "rebase", "-q", "origin/main")
    new_head = git.head_sha()
    pid_after = git.patch_id(new_head)
    assert new_head != src  # the commit was replayed (new sha)
    assert pid_before == pid_after  # but the patch-id is invariant


# --------------------------------------------------------------------------
# Hazard 3: cleanup refuses on unpushed / dirty; --force needs the sha
# --------------------------------------------------------------------------


def _worktree_off(main_clone: Path, name: str) -> Path:
    """Link a disposable worktree to the fixture's already isolated main clone.

    Its Git configuration is shared with the linked worktree; each test's
    origin, main clone and configuration remain private to that test.
    """
    wt = main_clone.parent / name
    _git(main_clone, "worktree", "add", "-q", "--detach", str(wt), "origin/main")
    return wt


def test_cleanup_allows_clean_pushed(drv, origin_and_clone, tmp_path, monkeypatch):
    from tools import molt_dev_common

    _origin, main = origin_and_clone
    wt = _worktree_off(main, "wt_clean")
    _git(wt, "switch", "-c", "stack/published")
    # A surviving merged lane makes retirement consult the main checkout
    # after removing the checkout from which the controller was invoked.
    _git(main, "branch", "lane/no-record", "origin/main")
    original_readme = (main / "README.md").read_bytes()
    # Model a driver loaded from the disposable checkout. The actual launch
    # boundary must leave it before removal, even on POSIX where Git may allow
    # deleting a process cwd and conceal this Windows shim failure.
    monkeypatch.setattr(molt_dev_common, "DEFAULT_REPO", wt)
    executor_type = type(molt_dev_common._COMMANDS)
    run = executor_type.run
    removal_cwds: list[Path] = []

    def check_removal_cwd(self, command, **kwargs):
        if command[3:5] == ["worktree", "remove"]:
            cwd = Path(kwargs["cwd"]).resolve()
            assert cwd == main.resolve(), (
                "retirement must launch from the surviving tree"
            )
            removal_cwds.append(cwd)
        return run(self, command, **kwargs)

    monkeypatch.setattr(executor_type, "run", check_removal_cwd)
    kept = molt_dev_retire.retire_landed_branches(
        drv.Git(wt), "origin/main", drv.DEFAULT_IGNORE_GLOBS, source="stack/published"
    )
    assert kept == []
    assert _git(main, "branch", "--list", "stack/published").stdout == ""
    assert "lane/no-record" in _git(main, "branch", "--list", "lane/no-record").stdout
    assert removal_cwds == [main.resolve()]
    assert not wt.exists()
    assert (main / "README.md").read_bytes() == original_readme
    registered = [
        Path(line.removeprefix("worktree ")).resolve()
        for line in _git(main, "worktree", "list", "--porcelain").stdout.splitlines()
        if line.startswith("worktree ")
    ]
    assert registered == [main.resolve()]


@pytest.mark.parametrize("outcome", ["timeout", "refusal"])
def test_cleanup_moves_the_checkout_aside_before_removing_it(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    outcome: str,
) -> None:
    """A removal the bound kills leaves no half-deleted checkout behind.

    `git worktree remove` of a tree with large ignored build output outlived
    its 120 s bound; the kill left the checkout half-deleted at its path, and
    cleanup then refused it as dirty (2026-11-18). The checkout now moves aside
    first: a timeout leaves only the retired copy, never moved back; a refusal,
    which git makes before deleting anything, restores the checkout.
    """
    from tools import molt_dev_common

    _origin, main = origin_and_clone
    wt = _worktree_off(main, "wt_bound")
    real = molt_dev_retire._run_fast_captured_command

    def bounded(
        command: list[str], **kwargs: object
    ) -> subprocess.CompletedProcess[str]:
        if command[3:5] == ["worktree", "remove"]:
            code = molt_dev_common.COMMAND_TIMEOUT_EXIT if outcome == "timeout" else 1
            return subprocess.CompletedProcess(command, code, "", f"{outcome}\n")
        return real(command, **kwargs)

    monkeypatch.setattr(molt_dev_retire, "_run_fast_captured_command", bounded)
    rc = molt_dev_retire.cleanup_worktree(
        drv.Git(wt), wt, "origin/main", drv.DEFAULT_IGNORE_GLOBS, force_sha=None
    )
    assert rc == EXIT_FAIL
    retired = [
        path
        for path in wt.parent.iterdir()
        if path.name.startswith(".wt_bound.retired-")
    ]
    if outcome == "timeout":
        assert not wt.exists(), "a timed-out removal never moves a partial copy back"
        assert len(retired) == 1 and (retired[0] / "README.md").exists()
        captured = capsys.readouterr()
        assert str(retired[0]) in captured.out + captured.err
    else:
        assert (wt / "README.md").exists(), "a refused removal restores the checkout"
        assert retired == []


def test_cleanup_keeps_a_checkout_that_a_live_landing_works_in(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    capsys: pytest.CaptureFixture[str],
) -> None:
    """A landing can publish another lane's tip while that lane's own try
    runs (review of 2026-12-30). The sweep must leave its checkout."""
    _origin, main = origin_and_clone
    wt = _worktree_off(main, "wt_live_try")
    _git(wt, "switch", "-q", "-c", "stack/carried")

    def sweep() -> list[str]:
        return molt_dev_retire.retire_landed_branches(
            drv.Git(main),
            "origin/main",
            drv.DEFAULT_IGNORE_GLOBS,
            source="stack/carried",
        )

    with drv.landing_checkout_lease(wt):
        assert sweep() == [f"stack/carried: checked out in {wt}"]
        assert (wt / "README.md").exists()
        assert "landing works in" in capsys.readouterr().err
        assert _git(main, "branch", "--list", "stack/carried").stdout
    assert sweep() == []
    assert not wt.exists()


def test_cleanup_finishes_a_retired_copy_where_it_is(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Rerunning cleanup on a retired copy removes it in place.

    The timed-out removal names the retired copy for the rerun; moving that
    copy again only renamed it (`..wt.retired-1.retired-2`) and never
    finished it (2026-11-18).
    """
    _origin, main = origin_and_clone
    wt = _worktree_off(main, "wt_again")
    retired = molt_dev_retire._retired_copy(wt)
    _git(main, "worktree", "move", str(wt), str(retired))
    rc = molt_dev_retire.cleanup_worktree(
        drv.Git(retired),
        retired,
        "origin/main",
        drv.DEFAULT_IGNORE_GLOBS,
        force_sha=None,
    )
    assert rc == EXIT_OK
    assert not retired.exists()
    assert [path for path in wt.parent.iterdir() if path.name.startswith(".")] == []


def test_cleanup_retires_the_checkout_daemons_before_removing_it(
    drv, origin_and_clone, tmp_path, monkeypatch
):
    from molt.cli import backend_execution

    _origin, main = origin_and_clone
    wt = _worktree_off(main, "wt_daemons")
    retired: list[tuple[Path, bool]] = []

    def retire(project_root, env, **kwargs):
        retired.append((project_root, project_root.exists()))
        return (4321,)

    monkeypatch.setattr(backend_execution, "retire_project_backend_daemons", retire)
    rc = molt_dev_retire.cleanup_worktree(
        drv.Git(wt), wt, "origin/main", drv.DEFAULT_IGNORE_GLOBS, force_sha=None
    )
    assert rc == EXIT_OK
    assert retired == [(wt, True)], "daemons retire while their checkout still exists"
    assert not wt.exists()


def _shared_checkout_state(ext: Path, checkout: Path) -> tuple[Path, Path]:
    """A checkout's Cargo target and the Python environment every checkout
    shares under the same artifact root (not checkout state)."""
    from molt import dx
    from molt.checkout_state import record_checkout_target_use

    target = dx.cargo_target_dir_for_artifact_root(ext, None, source_root=checkout)
    shared = ext / "python-environments" / f"3.12.16-dev-{'a' * 16}"
    target.mkdir(parents=True)
    (target / "CACHEDIR.TAG").write_bytes(b"\0")  # Cargo's target marker.
    (target / "payload.bin").write_bytes(b"\0" * 64)
    record_checkout_target_use(target, checkout=checkout)  # The build's use.
    shared.mkdir(parents=True, exist_ok=True)
    (shared / "pyvenv.cfg").write_text("home = /x\n", encoding="utf-8")
    return target, shared


def test_cleanup_retires_the_checkouts_state_with_it(
    drv, origin_and_clone, tmp_path, monkeypatch, isolated_checkout_artifacts
):
    _origin, main = origin_and_clone
    wt = _worktree_off(main, "wt_state")
    ext = isolated_checkout_artifacts
    target, uv_environment = _shared_checkout_state(ext, wt)
    sibling_target, sibling_uv = _shared_checkout_state(ext, main)
    rc = molt_dev_retire.cleanup_worktree(
        drv.Git(wt), wt, "origin/main", drv.DEFAULT_IGNORE_GLOBS, force_sha=None
    )
    assert rc == EXIT_OK
    assert not wt.exists()
    assert not target.exists() and uv_environment.is_dir()
    assert sibling_target.is_dir() and sibling_uv.is_dir()


@pytest.mark.parametrize("cwd", ["outside", "inside"])
def test_cleanup_imports_nothing_after_it_removes_the_worktree(
    origin_and_clone, tmp_path, cwd, isolated_checkout_artifacts
):
    """Integration runs from the checkout it removes, so retirement must import
    every module it needs before `git worktree remove`: afterwards a lazy import
    finds no source. A fresh process with an import guard models that. A
    landing runs `integrate --repo .` with the checkout as its working
    directory, which the removal deletes; the "inside" case runs that way."""
    _origin, main = origin_and_clone
    wt = _worktree_off(main, "wt_import_order")
    ext = isolated_checkout_artifacts
    target, uv_environment = _shared_checkout_state(ext, wt)
    code = f"""
import os
import sys
from pathlib import Path
sys.path[:0] = [{str(REPO_ROOT / "src")!r}, {str(REPO_ROOT)!r}]
from tools import molt_dev as drv
from tools import molt_dev_retire


class RefuseAfterRemoval:
    armed = False

    def find_spec(self, name, path=None, target=None):
        if self.armed and name.split(".")[0] in ("molt", "tools"):
            raise ImportError(f"imported {{name}} after the worktree was removed")
        return None


guard = RefuseAfterRemoval()
sys.meta_path.insert(0, guard)
real = molt_dev_retire._run_fast_captured_command


def run(command, **kwargs):
    result = real(command, **kwargs)
    if command[3:5] == ["worktree", "remove"]:
        guard.armed = True
    return result


molt_dev_retire._run_fast_captured_command = run
wt = Path(sys.argv[1])
if sys.argv[2] == "inside":
    os.chdir(wt)
    assert Path.cwd() == wt
sys.exit(molt_dev_retire.cleanup_worktree(
    drv.Git(wt), wt, "origin/main", drv.DEFAULT_IGNORE_GLOBS, force_sha=None
))
"""
    completed = run_guarded_test_process(
        [sys.executable, "-c", code, str(wt), cwd],
        # The actual worker starts inside when selected; its redirector and
        # guard must outlive removal and therefore launch from stable scratch.
        cwd=tmp_path,
        env={**os.environ, "MOLT_EXT_ROOT": str(ext)},
        timeout=180,
    )
    assert completed.returncode == 0, completed.stderr
    assert "were not reclaimed" not in completed.stderr
    assert not wt.exists()
    assert not target.exists() and uv_environment.is_dir()


@pytest.mark.parametrize("release_timing", ["before", "omitted", "after"])
def test_cleanup_makes_a_running_vm_release_its_pins_of_the_worktree_first(
    origin_and_clone, tmp_path, release_timing
):
    """A Linux VM that pins files of the retiring checkout releases them first.

    The landing runs inside the checkout it removes, with every later import
    refused, as in the test above. A strict Host command boundary models one
    running vz VM that mounts the checkout's parent and holds a file until
    release. Real release planning, lsof parsing and Git removal run in the
    fresh guarded child; fake commands need no nested guards or interpreters.
    LocalHost process execution belongs to test_linux_vm.py. Omitted and late
    releases must fail this same filesystem oracle.
    """
    _origin, main = origin_and_clone
    wt = _worktree_off(main, "wt_vm_pins")
    lima_home = tmp_path / "lima"
    instance = lima_home / "vm"
    instance.mkdir(parents=True)
    # The pytest worker outlives the child, so this hostagent is live.
    (instance / "ha.pid").write_text(f"{os.getpid()}\n", encoding="utf-8")
    dropped = tmp_path / "dropped"
    row = {
        "name": "vm",
        "status": "Running",
        "dir": str(instance),
        "vmType": "vz",
        "arch": "aarch64",
        "cpus": 1,
        "memory": 1 << 30,
        "disk": 1 << 30,
        "config": {
            "mounts": [
                {
                    "location": str(tmp_path),
                    "mountPoint": str(tmp_path),
                    "writable": False,
                }
            ]
        },
    }
    code = f"""
import json
import os
import sys
from pathlib import Path
sys.path[:0] = [{str(REPO_ROOT / "src")!r}, {str(REPO_ROOT)!r}]
from tools import molt_dev as drv
from tools import molt_dev_retire
from tools import linux_vm

wt = Path(sys.argv[1])
dropped = Path({str(dropped)!r})


class Host(linux_vm.LocalHost):
    calls = []

    def which(self, name):
        assert name == "limactl", name
        return "/fixture/limactl"

    def start_service(self, argv, **kwargs):
        raise AssertionError(f"retirement must never start a service: {{argv}}")

    def run(self, argv, *, timeout, env_overrides=None):
        args = list(argv)
        assert timeout > 0 and env_overrides is None
        self.calls.append(args)
        if args == ["limactl", "list", "--json"]:
            assert len(self.calls) == 1
            return linux_vm.Completed(0, json.dumps({row!r}), "")
        if args == list(linux_vm.LSOF_VZ_FILES):
            assert len(self.calls) in (2, 4)
            lines = ["p77", "ccom.apple.Virtualization.VirtualMachine",
                     "f3", "tREG", "s1", "k1", "n{instance / "disk"}"]
            if not dropped.exists():
                lines += ["f9", "tREG", "s4096", "k1", "n{wt / "README.md"}"]
            return linux_vm.Completed(0, "\\n".join(lines), "")
        assert len(self.calls) == 3
        assert args[:9] == ["limactl", "shell", "--workdir", "/", "vm",
                           "sudo", "-n", "sh", "-c"], args
        assert len(args) == 10 and args[9].startswith(
            "echo 2 > /proc/sys/vm/drop_caches && stat -- "), args
        dropped.write_text(str(wt.exists()), encoding="utf-8")
        return linux_vm.Completed(0, "", "")


linux_vm.LocalHost = Host
release = molt_dev_retire._release_guest_caches
pending = []
if {release_timing!r} == "omitted":
    molt_dev_retire._release_guest_caches = lambda *args: None
elif {release_timing!r} == "after":
    molt_dev_retire._release_guest_caches = lambda *args: pending.append(args)


class RefuseAfterRemoval:
    armed = False

    def find_spec(self, name, path=None, target=None):
        if self.armed and name.split(".")[0] in ("molt", "tools"):
            raise ImportError(f"imported {{name}} after the worktree was removed")
        return None


guard = RefuseAfterRemoval()
sys.meta_path.insert(0, guard)
real = molt_dev_retire._run_fast_captured_command


def run(command, **kwargs):
    result = real(command, **kwargs)
    if command[3:5] == ["worktree", "remove"]:
        guard.armed = True
    return result


molt_dev_retire._run_fast_captured_command = run
os.chdir(wt)
rc = molt_dev_retire.cleanup_worktree(
    drv.Git(wt), wt, "origin/main", drv.DEFAULT_IGNORE_GLOBS, force_sha=None
)
assert rc == 0 and not wt.exists()
for args in pending:
    release(*args)
assert dropped.exists() and dropped.read_text(encoding="utf-8") == "True", \
    "VM release must precede worktree removal"
assert len(Host.calls) == 4
"""
    completed = run_guarded_test_process(
        [sys.executable, "-c", code, str(wt)],
        cwd=tmp_path,
        env={**os.environ, "LIMA_HOME": str(lima_home)},
        timeout=180,
    )
    if release_timing != "before":
        assert completed.returncode != 0
        assert "AssertionError: VM release must precede worktree removal" in (
            completed.stderr
        ), completed.stderr
        return
    assert completed.returncode == 0, completed.stderr
    assert not wt.exists()
    assert f"vm released its pins of {wt}: 1 host files released" in (
        completed.stderr
    ), completed.stderr
    assert dropped.read_text(encoding="utf-8") == "True", "release before removal"


@pytest.mark.parametrize(
    "error",
    [
        ImportError("tools.linux_vm"),
        ValueError("bad definition"),
        TypeError("bad Lima JSON"),
        KeyError("dir"),
        RuntimeError("limactl list failed"),
        OSError("lsof"),
        subprocess.TimeoutExpired("lsof", 60),
    ],
    ids=lambda error: type(error).__name__,
)
def test_the_guest_release_never_aborts_a_cleanup(
    drv, origin_and_clone, tmp_path, monkeypatch, capsys, error
):
    """B5: whatever the release raises, the checkout is still removed."""
    from tools import linux_vm

    _origin, main = origin_and_clone
    wt = _worktree_off(main, "wt_release_raises")

    def fail(*_args, **_kwargs):
        raise error

    if isinstance(error, ImportError):
        # `from tools import linux_vm` itself fails.
        import tools

        monkeypatch.delattr(tools, "linux_vm")
        monkeypatch.setitem(sys.modules, "tools.linux_vm", None)
    else:
        monkeypatch.setattr(linux_vm, "release_for_paths", fail)
    rc = molt_dev_retire.cleanup_worktree(
        drv.Git(wt), wt, "origin/main", drv.DEFAULT_IGNORE_GLOBS, force_sha=None
    )
    assert rc == EXIT_OK
    assert not wt.exists()
    assert f"Linux VMs may keep files of {wt}" in capsys.readouterr().err


def test_failed_worktree_removal_keeps_the_checkouts_state(
    drv, origin_and_clone, tmp_path, monkeypatch, isolated_checkout_artifacts
):
    from molt import checkout_state

    _origin, main = origin_and_clone
    wt = _worktree_off(main, "wt_state_kept")
    ext = isolated_checkout_artifacts
    target, uv_environment = _shared_checkout_state(ext, wt)
    real = molt_dev_retire._run_fast_captured_command

    def refuse_removal(command, **kwargs):
        if command[3:5] == ["worktree", "remove"]:
            return subprocess.CompletedProcess(command, 1, "", "locked")
        return real(command, **kwargs)

    monkeypatch.setattr(molt_dev_retire, "_run_fast_captured_command", refuse_removal)
    rc = molt_dev_retire.cleanup_worktree(
        drv.Git(wt), wt, "origin/main", drv.DEFAULT_IGNORE_GLOBS, force_sha=None
    )
    assert rc == EXIT_FAIL
    assert wt.is_dir() and target.is_dir() and uv_environment.is_dir()
    # The roots were bound while the checkout existed, so a later removal of
    # the checkout lets the disk guard reclaim them.
    assert checkout_state.read_checkout_owner(target).path == wt.resolve()


@pytest.mark.parametrize("retirement", ["cleanup", "drift-prune"])
@pytest.mark.parametrize("selection", ["foreign-managed", "caller-owned"])
@pytest.mark.parametrize("removal_succeeds", [False, True])
def test_retirement_binds_complete_checkout_inventory_independent_of_caller_selection(
    drv,
    origin_and_clone,
    tmp_path,
    monkeypatch,
    retirement,
    selection,
    removal_succeeds,
    isolated_checkout_artifacts,
):
    from molt import checkout_state
    from molt.build_state_layout import build_state_root
    from tools import drift_harvest, linux_vm

    _origin, main = origin_and_clone
    wt = _worktree_off(main, "wt_retirement_inventory")
    guest_releases: list[tuple[tuple[Path, ...], bool]] = []

    def release_guests(paths, *, environment, host):
        guest_releases.append((tuple(paths), wt.exists()))
        return ()

    monkeypatch.setattr(linux_vm, "release_for_paths", release_guests)
    ext = isolated_checkout_artifacts
    target, uv_environment = _shared_checkout_state(ext, wt)
    session = target / "sessions" / "idle-session"
    session.mkdir(parents=True)
    (session / "payload.bin").write_bytes(b"session payload")
    target_control = build_state_root(
        project_root=wt, cargo_target=target, environment={"MOLT_EXT_ROOT": str(ext)}
    )
    session_control = build_state_root(
        project_root=wt, cargo_target=session, environment={"MOLT_EXT_ROOT": str(ext)}
    )
    for control in (target_control, session_control):
        control.mkdir(parents=True)
        (control / "payload.bin").write_bytes(b"control payload")

    foreign_target, foreign_uv = _shared_checkout_state(ext, main)
    foreign_control = build_state_root(
        project_root=main,
        cargo_target=foreign_target,
        environment={"MOLT_EXT_ROOT": str(ext)},
    )
    foreign_control.mkdir(parents=True)
    (foreign_control / "payload.bin").write_bytes(b"foreign control")
    with checkout_state.checkout_state_use(
        (
            (foreign_target, checkout_state.CheckoutOwner(main, "cargo-target")),
            (
                foreign_control,
                checkout_state.CheckoutOwner(foreign_target, "build-control"),
            ),
        )
    ):
        pass
    operator_target = tmp_path / "caller-owned-output"
    operator_target.mkdir()
    (operator_target / "payload.bin").write_bytes(b"caller owned")
    selected_target = (
        foreign_target if selection == "foreign-managed" else operator_target
    )
    environment = ProcessEnvironment(os.environ).updated(
        {
            "MOLT_EXT_ROOT": str(ext),
            "CARGO_TARGET_DIR": str(selected_target),
            "UV_PROJECT_ENVIRONMENT": str(foreign_uv),
            "MOLT_BUILD_STATE_DIR": str(foreign_control),
            "MOLT_SESSION_ID": "another-checkouts-session",
        }
    )
    for name in (
        "MOLT_EXT_ROOT",
        "CARGO_TARGET_DIR",
        "UV_PROJECT_ENVIRONMENT",
        "MOLT_BUILD_STATE_DIR",
        "MOLT_SESSION_ID",
    ):
        monkeypatch.setenv(name, environment[name])

    def foreign_bytes():
        return {
            str(path): path.read_bytes()
            for root in (foreign_target, foreign_uv, foreign_control, operator_target)
            for path in root.rglob("*")
            if path.is_file()
        }

    before = foreign_bytes()
    if retirement == "cleanup":
        real = molt_dev_retire._run_fast_captured_command

        def remove(command, **kwargs):
            if not removal_succeeds and command[3:5] == ["worktree", "remove"]:
                return subprocess.CompletedProcess(
                    command, 1, "", "independent refusal"
                )
            return real(command, **kwargs)

        monkeypatch.setattr(molt_dev_retire, "_run_fast_captured_command", remove)
        rc = molt_dev_retire.cleanup_worktree(
            drv.Git(wt), wt, "origin/main", drv.DEFAULT_IGNORE_GLOBS, force_sha=None
        )
        assert rc == (EXIT_OK if removal_succeeds else EXIT_FAIL)
    else:
        real = drift_harvest._git

        def remove(args, **kwargs):
            if not removal_succeeds and args[:2] == ["worktree", "remove"]:
                return subprocess.CompletedProcess(args, 1, "", "independent refusal")
            return real(args, **kwargs)

        monkeypatch.setattr(drift_harvest, "_git", remove)
        monkeypatch.setattr(
            drift_harvest.sys,
            "argv",
            [
                "drift_harvest.py",
                # The repository is named on the command line; rebinding the
                # module's global once let this prune the real worktree list.
                "--repo",
                str(main),
                "--prune",
                "--no-fetch",
                "--fresh-hours",
                "0",
                "--now",
                str(time.time() + 3600),
            ],
        )
        assert drift_harvest.main() == 0

    assert wt.exists() is not removal_succeeds
    roots = {
        target: (str(wt.resolve()), "cargo-target"),
        session: (str(wt.resolve()), "cargo-target"),
        target_control: (str(target.resolve()), "build-control"),
        session_control: (str(session.resolve()), "build-control"),
    }
    for root, (owner, kind) in roots.items():
        assert root.exists() is not removal_succeeds
        if not removal_succeeds:
            assert json.loads(
                (root / checkout_state.OWNER_RECORD).read_text(encoding="utf-8")
            ) == {
                "schema": "molt.state-root-owner.v1",
                "owner": owner,
                "kind": kind,
            }
    # The shared environment is the same directory for both checkouts; its
    # bytes are among the foreign ones that stay unchanged.
    assert uv_environment == foreign_uv and uv_environment.is_dir()
    assert foreign_bytes() == before
    # Linux VMs release their pins of the checkout and its state roots once,
    # just before the removal, while they still exist (HF-463).
    [(released, checkout_present)] = guest_releases
    assert checkout_present
    assert {wt, target} <= set(released)
    assert foreign_target not in released


def test_cleanup_refuses_unpushed(drv, origin_and_clone, tmp_path):
    _origin, main = origin_and_clone
    wt = _worktree_off(main, "wt_unpushed")
    _commit_file(wt, "local.py", "n = 1\n", "feat: unpushed local")
    git = drv.Git(wt)
    rc = molt_dev_retire.cleanup_worktree(
        git, wt, "origin/main", drv.DEFAULT_IGNORE_GLOBS, force_sha=None
    )
    assert rc == EXIT_FAIL
    assert wt.exists()  # NOT removed


def test_cleanup_refuses_dirty_tracked(drv, origin_and_clone, tmp_path):
    _origin, main = origin_and_clone
    wt = _worktree_off(main, "wt_dirty")
    # Modify a TRACKED file without committing -> dirty -> refuse.
    (wt / "README.md").write_text("seed\nlocal edit\n", encoding="utf-8")
    rc = molt_dev_retire.cleanup_worktree(
        drv.Git(wt), wt, "origin/main", drv.DEFAULT_IGNORE_GLOBS, force_sha=None
    )
    assert rc == EXIT_FAIL
    assert wt.exists()


def test_cleanup_refuses_an_untracked_file_it_would_destroy(
    drv: ModuleType, origin_and_clone: tuple[Path, Path], tmp_path: Path
) -> None:
    """Cleanup passed --force to `git worktree remove` whenever any untracked
    or ignored file remained, so 111 trees retired on 2026-12-12 lost such
    files unread. An untracked file now refuses."""
    _origin, main = origin_and_clone
    wt = _worktree_off(main, "wt_untracked")
    (wt / "notes.txt").write_text("only copy\n", encoding="utf-8")
    rc = molt_dev_retire.cleanup_worktree(
        drv.Git(wt), wt, "origin/main", drv.DEFAULT_IGNORE_GLOBS, force_sha=None
    )
    assert rc == EXIT_FAIL
    assert (wt / "notes.txt").exists()


def test_molt_dev_default_ignore_globs_use_dirty_tree_policy_authority(drv):
    assert drv.DEFAULT_IGNORE_GLOBS is dirty_tree_policy.DEFAULT_DIRTY_TREE_IGNORE_GLOBS


def test_cleanup_refuses_runtime_generation_churn(drv, origin_and_clone, tmp_path):
    _origin, main = origin_and_clone
    wt = _worktree_off(main, "wt_wasm")
    generation = wt / RUNTIME_GENERATION_MANIFEST
    generation.parent.mkdir(parents=True, exist_ok=True)
    generation.write_text("{}\n", encoding="utf-8")
    _git(wt, "add", "--", RUNTIME_GENERATION_MANIFEST)
    rc = molt_dev_retire.cleanup_worktree(
        drv.Git(wt), wt, "origin/main", drv.DEFAULT_IGNORE_GLOBS, force_sha=None
    )
    assert rc == EXIT_FAIL
    assert wt.exists()


def test_cleanup_force_requires_matching_sha(drv, origin_and_clone, tmp_path):
    _origin, main = origin_and_clone
    wt = _worktree_off(main, "wt_force")
    _commit_file(wt, "local.py", "n = 1\n", "feat: unpushed")
    git = drv.Git(wt)
    head = git.head_sha()
    # Wrong force sha -> refused.
    rc_wrong = molt_dev_retire.cleanup_worktree(
        git, wt, "origin/main", drv.DEFAULT_IGNORE_GLOBS, force_sha="0" * 40
    )
    assert rc_wrong == EXIT_FAIL
    assert wt.exists()
    # Correct force sha (the real HEAD) -> abandon proceeds.
    rc_right = molt_dev_retire.cleanup_worktree(
        git, wt, "origin/main", drv.DEFAULT_IGNORE_GLOBS, force_sha=head
    )
    assert rc_right == EXIT_OK
    assert not wt.exists()


def test_cleanup_refuses_main_worktree(drv, origin_and_clone, tmp_path):
    # Targeting the MAIN worktree must be refused (this is for disposable ones).
    _origin, main_clone = origin_and_clone
    rc = molt_dev_retire.cleanup_worktree(
        drv.Git(main_clone),
        main_clone,
        "origin/main",
        drv.DEFAULT_IGNORE_GLOBS,
        force_sha=None,
    )
    assert rc == EXIT_FAIL
    assert main_clone.exists()


# --------------------------------------------------------------------------
# Hazard 4: secure-wip captures staged + unstaged in one recovery commit
# --------------------------------------------------------------------------


def test_secure_wip_captures_staged_and_unstaged(drv, origin_and_clone):
    origin, work = origin_and_clone
    git = drv.Git(work)
    # A STAGED modification (index) ...
    (work / "README.md").write_text("seed\nstaged edit\n", encoding="utf-8")
    _git(work, "add", "--", "README.md")
    # ... and an UNSTAGED new tracked file added then edited without re-staging.
    (work / "new_tracked.py").write_text("x = 1\n", encoding="utf-8")
    _git(work, "add", "--", "new_tracked.py")
    (work / "new_tracked.py").write_text("x = 1\ny = 2\n", encoding="utf-8")
    # Now: README.md staged, new_tracked.py has staged+unstaged hunks.

    head_before = git.head_sha()
    ns = _ns(
        drv,
        repo=str(work),
        dry_run=False,
        message=None,
        ignore=None,
        include_untracked=False,
    )
    assert drv.cmd_secure_wip(ns) == EXIT_OK
    head_after = git.head_sha()
    assert head_after != head_before

    # The single recovery commit must contain BOTH paths at their FULL content
    # (the unstaged y=2 hunk too), proving staged+unstaged were both captured.
    subject = _git(work, "log", "-1", "--format=%s").stdout.strip()
    assert subject.startswith(drv.WIP_MARKER)
    files = set(_git(work, "show", "--name-only", "--format=", "HEAD").stdout.split())
    assert "README.md" in files
    assert "new_tracked.py" in files
    blob = _git(work, "show", "HEAD:new_tracked.py").stdout
    assert "y = 2" in blob  # the UNSTAGED hunk made it in
    # Tree is clean afterward (everything was committed).
    assert git.status_porcelain() == []


def _start_merge(work: Path, *, conflict: bool) -> None:
    """Leave `work` mid-merge: a side branch merged with --no-commit."""
    _git(work, "checkout", "-q", "-b", "side")
    path = "README.md" if conflict else "side.txt"
    (work / path).write_text("side\n", encoding="utf-8")
    _git(work, "add", "--", path)
    _git(work, "commit", "-q", "-m", "side")
    _git(work, "checkout", "-q", "-")
    (work / "README.md").write_text("seed\nmain\n", encoding="utf-8")
    _git(work, "commit", "-q", "-am", "main")
    _git(work, "merge", "--no-commit", "--no-ff", "side", check=False)


def test_secure_wip_commits_a_clean_merge_with_both_parents(
    drv: ModuleType, origin_and_clone: tuple[Path, Path]
) -> None:
    origin, work = origin_and_clone
    _start_merge(work, conflict=False)
    ns = _ns(
        drv,
        repo=str(work),
        dry_run=False,
        message=None,
        ignore=None,
        include_untracked=False,
    )
    assert drv.cmd_secure_wip(ns) == EXIT_OK
    parents = _git(work, "log", "-1", "--format=%P").stdout.split()
    assert len(parents) == 2
    assert _git(work, "show", "HEAD:side.txt").stdout == "side\n"
    assert drv.Git(work).status_porcelain() == []


def test_secure_wip_refuses_an_unresolved_merge(
    drv: ModuleType, origin_and_clone: tuple[Path, Path]
) -> None:
    origin, work = origin_and_clone
    _start_merge(work, conflict=True)
    head_before = drv.Git(work).head_sha()
    ns = _ns(
        drv,
        repo=str(work),
        dry_run=False,
        message=None,
        ignore=None,
        include_untracked=False,
    )
    with pytest.raises(drv.DriverError, match="unresolved paths: README.md"):
        drv.cmd_secure_wip(ns)
    assert drv.Git(work).head_sha() == head_before


def test_secure_wip_honors_ignore_set(drv, origin_and_clone):
    origin, work = origin_and_clone
    git = drv.Git(work)
    # A real tracked edit ...
    (work / "README.md").write_text("seed\nedit\n", encoding="utf-8")
    # ... plus explicitly operator-ignored scratch state that must be left behind.
    scratch = work / CUSTOM_IGNORED_PATH
    scratch.parent.mkdir(parents=True, exist_ok=True)
    scratch.write_text("scratch\n", encoding="utf-8")
    _git(work, "add", "--", CUSTOM_IGNORED_PATH)

    ns = _ns(
        drv,
        repo=str(work),
        dry_run=False,
        message="salvage",
        ignore=(CUSTOM_IGNORED_PATH,),
        include_untracked=False,
    )
    assert drv.cmd_secure_wip(ns) == EXIT_OK
    files = set(_git(work, "show", "--name-only", "--format=", "HEAD").stdout.split())
    assert "README.md" in files
    assert CUSTOM_IGNORED_PATH not in files  # excluded
    # The ignored file is still pending (not swept into the recovery commit).
    remaining = {p for _xy, p in git.status_porcelain()}
    assert CUSTOM_IGNORED_PATH in remaining


def test_secure_wip_excludes_untracked_by_default(drv, origin_and_clone):
    origin, work = origin_and_clone
    git = drv.Git(work)
    (work / "README.md").write_text("seed\nedit\n", encoding="utf-8")
    (work / "scratch.txt").write_text("scratch\n", encoding="utf-8")  # untracked
    ns = _ns(
        drv,
        repo=str(work),
        dry_run=False,
        message=None,
        ignore=None,
        include_untracked=False,
    )
    assert drv.cmd_secure_wip(ns) == EXIT_OK
    files = set(_git(work, "show", "--name-only", "--format=", "HEAD").stdout.split())
    assert "README.md" in files
    assert "scratch.txt" not in files
    # The untracked file remains untracked (not captured, not deleted).
    assert (work / "scratch.txt").exists()
    remaining = {p for _xy, p in git.status_porcelain()}
    assert "scratch.txt" in remaining


def test_secure_wip_dry_run_does_not_commit(drv, origin_and_clone):
    origin, work = origin_and_clone
    git = drv.Git(work)
    (work / "README.md").write_text("seed\nedit\n", encoding="utf-8")
    head_before = git.head_sha()
    ns = _ns(
        drv,
        repo=str(work),
        dry_run=True,
        message=None,
        ignore=None,
        include_untracked=False,
    )
    assert drv.cmd_secure_wip(ns) == EXIT_OK
    assert git.head_sha() == head_before  # no commit made


def test_secure_wip_clean_tree_is_noop(drv, origin_and_clone):
    origin, work = origin_and_clone
    git = drv.Git(work)
    head_before = git.head_sha()
    ns = _ns(
        drv,
        repo=str(work),
        dry_run=False,
        message=None,
        ignore=None,
        include_untracked=False,
    )
    assert drv.cmd_secure_wip(ns) == EXIT_OK
    assert git.head_sha() == head_before


# --------------------------------------------------------------------------
# Hazard 7: python-oracle pins and verifies the interpreter version
# --------------------------------------------------------------------------


def test_python_oracle_pins_current_version(drv):
    # The running interpreter's own version must resolve+verify successfully.
    mm = "%d.%d" % sys.version_info[:2]
    request = drv.python_interpreter.PythonInterpreterRequest(*sys.version_info[:2])
    from molt.python_environment_identity import PythonIdentityVerifier

    with PythonIdentityVerifier() as verifier:
        resolved = drv.python_interpreter.resolve_python_interpreter(
            request,
            prefer_uv=False,
            prefer_current=True,
            verifier=verifier,
        )
    assert resolved.major_minor == mm
    assert resolved.executable


def test_python_oracle_refuses_unavailable_version(drv):
    # An impossible version must raise LOUDLY (never silently fall back).
    with pytest.raises(ValueError, match="unsupported Python target version"):
        drv.python_interpreter.parse_target_python_version("2.0")


def test_python_oracle_rejects_bad_format(drv):
    with pytest.raises(ValueError, match="invalid Python target version"):
        drv.python_interpreter.parse_target_python_version("not-a-version")


def test_python_interpreter_identity_excludes_wrong_minor(drv):
    # The current interpreter does NOT report a wrong version.
    from molt.python_environment_identity import PythonIdentityVerifier

    with PythonIdentityVerifier() as verifier:
        resolved = drv.python_interpreter.probe_python_command(
            [sys.executable], verifier=verifier
        )
    assert resolved.major_minor != "9.99"


# --------------------------------------------------------------------------
# Hazard 8: content-marker verification within integrate
# --------------------------------------------------------------------------


def test_marker_parse_and_check(drv, tmp_path):
    f = tmp_path / "probe.txt"
    f.write_text("hello SETATTR world\n", encoding="utf-8")
    m_exists = drv.Marker.parse("exists:probe.txt")
    ok, _ = m_exists.check(tmp_path)
    assert ok is True
    m_contains = drv.Marker.parse("contains:probe.txt::SETATTR")
    ok, _ = m_contains.check(tmp_path)
    assert ok is True
    m_absent = drv.Marker.parse("contains:probe.txt::NOPE")
    ok, _ = m_absent.check(tmp_path)
    assert ok is False
    m_missing = drv.Marker.parse("exists:nope.txt")
    ok, _ = m_missing.check(tmp_path)
    assert ok is False


def test_marker_parse_rejects_bad_spec(drv):
    with pytest.raises(DriverError):
        drv.Marker.parse("contains:onlypath-no-needle")
    with pytest.raises(DriverError):
        drv.Marker.parse("garbage:foo")


def test_integrate_marker_mismatch_fails(drv, origin_and_clone):
    # A declared marker that is NOT satisfied post-rebase halts integrate before
    # push, LOUDLY (a DriverError — the fail-loud contract). We isolate the
    # marker step before the committed policy runs.
    origin, work = origin_and_clone
    _commit_file(work, "impl.py", "def f():\n    return 1\n", "feat: impl")
    ns = _integrate_ns(
        drv,
        repo=str(work),
        marker=["contains:impl.py::NONEXISTENT_TOKEN"],
        no_push=True,
    )
    with pytest.raises(DriverError) as exc:
        drv.cmd_integrate(ns)
    assert "content marker" in str(exc.value)
    # And origin is untouched (no push happened).
    origin_main = _git(work, "rev-parse", "origin/main").stdout.strip()
    seed = _git(work, "rev-list", "--max-parents=0", "origin/main").stdout.strip()
    assert origin_main == seed


def test_integrate_marker_mismatch_via_main_returns_fail(drv, origin_and_clone):
    # The same failure through the top-level main() must translate the
    # DriverError into EXIT_FAIL (the CI-facing exit-code contract).
    origin, work = origin_and_clone
    _commit_file(work, "impl.py", "def f():\n    return 1\n", "feat: impl")
    rc = drv.main(
        [
            "integrate",
            "--repo",
            str(work),
            "--candidate-controller",
            "--no-push",
            "--marker",
            "contains:impl.py::NONEXISTENT_TOKEN",
        ]
    )
    assert rc == EXIT_FAIL


# --------------------------------------------------------------------------
# Stable change ids: citations resolve to the landed commit ids
# --------------------------------------------------------------------------

_FEATURE_CHANGE = "I" + "3a" * 20


def _commit_with_change_id(repo: Path, rel: str, content: str, change: str) -> str:
    target = repo / rel
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(content, encoding="utf-8")
    _git(repo, "add", "--", rel)
    _git(repo, "commit", "-q", "--no-verify", "-m", f"feature\n\nChange-Id: {change}")
    return _git(repo, "rev-parse", "HEAD").stdout.strip()


def _advance_origin(origin: Path, work: Path) -> str:
    other = work.parent / "upstream"
    _git(work.parent, "clone", "-q", str(origin), str(other))
    _git(other, "config", "user.email", "upstream@example.test")
    _git(other, "config", "user.name", "Upstream")
    tip = _commit_file(other, "other.py", "other = 1\n", "upstream")
    _git(other, "push", "-q", "origin", "main")
    return tip


def test_integrate_resolves_change_citations_to_rebased_commits(drv, origin_and_clone):
    origin, work = origin_and_clone
    source = _commit_with_change_id(work, "feature.py", "x = 1\n", _FEATURE_CHANGE)
    # Bytes outside the citation survive exactly, including CRLF line ends.
    ledger = b"| HF-1 | fixed in change:" + _FEATURE_CHANGE[:11].encode() + b" |\r\n"
    (work / "docs").mkdir()
    (work / "docs" / "ledger.md").write_bytes(ledger)
    # Citation-shaped data outside docs/*.md is never rewritten.
    (work / "tests").mkdir()
    (work / "tests" / "data.py").write_text(
        f'TOKEN = "change:{_FEATURE_CHANGE[:11]}"\n', encoding="utf-8"
    )
    _git(work, "add", "--", "docs/ledger.md", "tests/data.py")
    _git(work, "commit", "-q", "--no-verify", "-m", "ledger")
    _advance_origin(origin, work)

    assert drv.cmd_integrate(_integrate_ns(drv, repo=str(work))) == EXIT_OK

    landed = _git(work, "ls-remote", "origin", "refs/heads/main").stdout.split()[0]
    assert landed == _git(work, "rev-parse", "HEAD").stdout.strip()
    feature = _git(work, "rev-parse", f"{landed}^").stdout.strip()
    assert feature != source, "the rebase gave the cited commit a new id"
    assert (
        _git(
            work, "log", "-1", "--format=%(trailers:key=Change-Id,valueonly)", feature
        ).stdout.strip()
        == _FEATURE_CHANGE
    )
    short = _git(work, "rev-parse", "--short=9", feature).stdout.strip()
    blob = run_guarded_test_process(
        ["git", "-C", str(work), "cat-file", "blob", f"{landed}:docs/ledger.md"],
        text=False,
        check=True,
    )
    assert blob.stdout == b"| HF-1 | fixed in " + short.encode() + b" |\r\n"
    assert (
        f"change:{_FEATURE_CHANGE[:11]}"
        in _git(work, "show", f"{landed}:tests/data.py").stdout
    )


@pytest.mark.parametrize(
    ("citation", "message"),
    [
        ("change:Ideadbeef00", "names no commit of this landing"),
        ("change:I" + "3a" * 4, "names several changes"),
        ("change:I" + "5b" * 5, "cites the landing's last commit"),
    ],
)
def test_integrate_refuses_unresolved_change_citations_before_gates(
    drv, origin_and_clone, capsys, citation, message
):
    _, work = origin_and_clone
    _commit_with_change_id(work, "a.py", "a = 1\n", _FEATURE_CHANGE)
    _commit_with_change_id(work, "b.py", "b = 1\n", "I" + "3a" * 4 + "c" * 32)
    (work / "docs").mkdir()
    (work / "docs" / "ledger.md").write_text(f"cites {citation}\n", encoding="utf-8")
    _git(work, "add", "--", "docs/ledger.md")
    _git(
        work, "commit", "-q", "--no-verify", "-m", "ledger\n\nChange-Id: I" + "5b" * 20
    )
    origin_before = _git(work, "ls-remote", "origin", "refs/heads/main").stdout
    head_before = _git(work, "rev-parse", "HEAD").stdout.strip()

    with pytest.raises(DriverError, match=message) as caught:
        drv.cmd_integrate(_integrate_ns(drv, repo=str(work)))

    assert "executed=0" in str(caught.value)
    captured = capsys.readouterr()
    assert "integration-policy" not in captured.out + captured.err, "no gate may run"
    assert _git(work, "rev-parse", "HEAD").stdout.strip() == head_before
    assert _git(work, "ls-remote", "origin", "refs/heads/main").stdout == origin_before


def test_integrate_refuses_a_donor_line_before_gates(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    capsys: pytest.CaptureFixture[str],
) -> None:
    # The push refused it after the gates. The request stayed pending and the
    # queue built the same batch again (review of a56d228f30).
    _, work = origin_and_clone
    donor = work / "src" / "molt" / "frontend"
    donor.mkdir(parents=True)
    (donor / "visitor.py").write_text("a = 1\n", encoding="utf-8")
    _git(work, "add", "--", "src/molt/frontend/visitor.py")
    _git(work, "commit", "-q", "--no-verify", "-m", "a donor line")
    origin_before = _git(work, "ls-remote", "origin", "refs/heads/main").stdout

    with pytest.raises(CandidateFailure, match="takes no new line"):
        drv.cmd_integrate(_integrate_ns(drv, repo=str(work)))

    captured = capsys.readouterr()
    assert "integration-policy" not in captured.out + captured.err, "no gate may run"
    assert _git(work, "ls-remote", "origin", "refs/heads/main").stdout == origin_before


def test_failed_landing_restores_unresolved_change_citations(drv, origin_and_clone):
    # The resolved form names commit ids the next rebase changes; a landing
    # that does not publish must leave the change: form for the next attempt.
    _, work = origin_and_clone
    (work / "tools" / "proof_plan.toml").write_text(
        'always = ["false"]\n', encoding="utf-8"
    )
    _git(work, "add", "--", "tools/proof_plan.toml")
    _git(work, "commit", "-q", "--no-verify", "-m", "a failing gate")
    _commit_with_change_id(work, "a.py", "a = 1\n", _FEATURE_CHANGE)
    (work / "docs").mkdir()
    citation = f"fixed in change:{_FEATURE_CHANGE[:9]}\n"
    (work / "docs" / "ledger.md").write_text(citation, encoding="utf-8")
    _git(work, "add", "--", "docs/ledger.md")
    _git(work, "commit", "-q", "--no-verify", "-m", "ledger")
    head = _git(work, "rev-parse", "HEAD").stdout.strip()

    with pytest.raises(GateFailure):
        drv.cmd_integrate(_integrate_ns(drv, repo=str(work)))

    assert _git(work, "rev-parse", "HEAD").stdout.strip() == head
    assert (work / "docs" / "ledger.md").read_text(encoding="utf-8") == citation


def test_integrate_dry_run_reports_change_citations_without_amending(
    drv, origin_and_clone, capsys
):
    _, work = origin_and_clone
    feature = _commit_with_change_id(work, "a.py", "a = 1\n", _FEATURE_CHANGE)
    (work / "docs").mkdir()
    (work / "docs" / "ledger.md").write_text(
        f"fixed in change:{_FEATURE_CHANGE[:9]}\n", encoding="utf-8"
    )
    _git(work, "add", "--", "docs/ledger.md")
    _git(work, "commit", "-q", "--no-verify", "-m", "ledger")
    head = _git(work, "rev-parse", "HEAD").stdout.strip()

    assert drv.cmd_integrate(_integrate_ns(drv, repo=str(work), dry_run=True)) == 0

    short = _git(work, "rev-parse", "--short=9", feature).stdout.strip()
    assert f"change:{_FEATURE_CHANGE[:9]} -> {short}" in capsys.readouterr().err
    assert _git(work, "rev-parse", "HEAD").stdout.strip() == head
    assert "change:" in (work / "docs" / "ledger.md").read_text(encoding="utf-8")


def test_integrate_marker_match_passes(drv, origin_and_clone):
    origin, work = origin_and_clone
    _commit_file(work, "impl.py", "def f():\n    return 1\n", "feat: impl")
    ns = _integrate_ns(
        drv,
        repo=str(work),
        marker=["exists:impl.py", "contains:impl.py::return 1"],
        no_push=True,  # stop before push so the test stays local
    )
    assert drv.cmd_integrate(ns) == EXIT_OK


# --------------------------------------------------------------------------
# Hazard 9: probe (file size+mtime, pid liveness)
# --------------------------------------------------------------------------


def test_probe_file_and_pid(drv, tmp_path):
    f = tmp_path / "x.log"
    f.write_text("data\n", encoding="utf-8")
    info = drv.probe_path(f)
    assert info["exists"] is True
    assert info["size"] == f.stat().st_size
    assert "mtime" in info
    live = drv.probe_pid(os.getpid())
    assert live["alive"] is True
    # A pid that is almost certainly dead.
    dead = drv.probe_pid(2_000_000_000)
    assert dead["alive"] is False


def test_probe_missing_file_is_nonzero(drv, tmp_path):
    ns = _ns(drv, file=[str(tmp_path / "nope.log")], pid=None, json=False)
    assert drv.cmd_probe(ns) == EXIT_FAIL


def test_probe_live_pid_is_zero(drv):
    ns = _ns(drv, file=None, pid=[os.getpid()], json=False)
    assert drv.cmd_probe(ns) == EXIT_OK


def test_probe_requires_target(drv):
    ns = _ns(drv, file=None, pid=None, json=False)
    with pytest.raises(DriverError) as exc:
        drv.cmd_probe(ns)
    assert exc.value.code == EXIT_USAGE


# --------------------------------------------------------------------------
# integrate: end-to-end gate selection + halt-on-failure, and full push path
# --------------------------------------------------------------------------


def test_integrate_runs_selected_gate_and_halts_on_failure(
    drv, origin_and_clone, tmp_path, capsys
):
    # A selected source check must stop the real driver before a later build
    # gate can execute or integration can push. The sentinel uses no compiler.
    origin, work = origin_and_clone
    _commit_file(work, "src/molt/m.py", "x = 1\n", "feat: py change")
    _commit_file(
        work,
        "tools/proof_plan.toml",
        """
always = []

[[rule]]
name = "source-check"
globs = ["src/molt/**/*.py"]
gates = ["exit 3"]

[[rule]]
name = "build-consumer"
globs = ["src/molt/**/*.py"]
gates = ["echo build-started > build-started.txt"]
""",
        "failing source check before build consumer",
    )
    ns = drv.build_parser().parse_args(
        ["integrate", "--repo", str(work), "--candidate-controller", "--no-push"]
    )
    assert not drv.molt_dev_controller.runs_from_pinned_controller(ns)
    # A failing gate halts integrate BEFORE push, as a candidate failure.
    with pytest.raises(GateFailure) as exc:
        drv.cmd_integrate(ns)
    assert re.search(r"gate failed \(exit 3\) after \d+\.\d s: exit 3", str(exc.value))
    assert re.search(r"gates: 1 in \d+\.\d s; slowest:", str(exc.value))
    assert str(exc.value).count("exit 3") == 3  # status, failed command, timing row
    assert not (work / "build-started.txt").exists()
    # Nothing was pushed (origin unchanged).
    origin_main = _git(work, "rev-parse", "origin/main").stdout.strip()
    seed = _git(work, "rev-list", "--max-parents=0", "origin/main").stdout.strip()
    assert origin_main == seed  # still just the seed commit
    events = [
        json.loads(line)
        for line in capsys.readouterr().out.splitlines()
        if line.startswith('{"schema": "molt.integration-progress.v1"')
    ]
    assert events and {event["controller"] for event in events} == {"candidate"}


def _wait_for(marker: str, *, then: str) -> str:
    """A gate that needs another gate to run beside it.

    Serially it waits forever, and the session's own deadline ends the test:
    a wall-clock bound here failed it on a loaded host.
    """
    return _integration_python(
        "import pathlib, sys, time\n"
        f"while not pathlib.Path({marker!r}).exists():\n"
        "    time.sleep(0.05)\n" + then
    )


def test_integrate_reports_each_completion_before_the_other_gate_can_finish(
    drv, origin_and_clone, monkeypatch, capfd, borrowed_gate_python
) -> None:
    _, work = origin_and_clone
    marker = str(work.parent / "second-ran")
    first = _wait_for(marker, then="print('first' + '-gate-output')")
    second = _integration_python("print('second' + '-gate-output')")
    _commit_integration_policy(work, [first, second])
    monkeypatch.setattr(drv, "concurrent_gate_limit", lambda: 2)
    emit = drv._IntegrationProgress.emit

    def release_first(
        progress: molt_dev._IntegrationProgress, event: str, **details: object
    ) -> None:
        emit(progress, event, **details)
        if event == "gate_finished" and details["gate_ordinal"] == 2:
            Path(marker).touch()

    monkeypatch.setattr(drv._IntegrationProgress, "emit", release_first)
    assert drv.cmd_integrate(_integrate_ns(drv, repo=str(work), no_push=True)) == 0
    output = capfd.readouterr()
    finished = [
        json.loads(line)["gate_ordinal"]
        for line in output.out.splitlines()
        if line.startswith("{") and '"gate_finished"' in line
    ]
    assert finished == [2, 1]
    assert kept_gate_stdout(output.out) == [
        "second-gate-output\n",
        "first-gate-output\n",
    ]
    assert "first-gate-output" not in output.out, (
        "a passing gate's output stays in its file"
    )
    # The proof executor ran the block and left a landing receipt.
    summary = next(
        line for line in output.err.splitlines() if "gate block: 2 gates in" in line
    )
    receipt = json.loads(
        Path(summary.rsplit("receipt ", 1)[1]).read_text(encoding="utf-8")
    )
    assert receipt["status"] == "success"
    assert receipt["execution"]["peak_active_commands"] == 2
    assert [row["status"] for row in receipt["commands"]] == ["success", "success"]
    assert all(row["duration_seconds"] > 0 for row in receipt["commands"])


@pytest.mark.parametrize("failure_ordinal", [1, 2], ids=["earlier", "later"])
def test_integrate_failure_cancels_live_sibling_and_skips_pending_gate(
    drv, origin_and_clone, monkeypatch, capfd, borrowed_gate_python, failure_ordinal
):
    _, work = origin_and_clone
    ready = work.parent / "sibling-ready"
    grandchild_ready = work.parent / "grandchild-ready"
    forbidden = work.parent / "third-started"
    marker = hung_child_marker()
    grandchild = (
        "from pathlib import Path\n"
        f"Path({str(grandchild_ready)!r}).touch()\n" + HUNG_CHILD_SOURCE
    )
    # Neither process exits naturally. The failing sibling waits until both
    # exist, so returning requires the actual guard's cancellation and closure.
    hung = shlex.join(
        [
            sys.executable,
            "-c",
            "import pathlib, subprocess, sys, time\n"
            f"subprocess.Popen([sys.executable, '-c', {grandchild!r}, {marker!r}])\n"
            f"while not pathlib.Path({str(grandchild_ready)!r}).exists():\n"
            "    time.sleep(0.01)\n"
            f"pathlib.Path({str(ready)!r}).touch()\n" + HUNG_CHILD_SOURCE,
            marker,
        ]
    )
    failure = _wait_for(
        str(ready), then="print('independent exit six', flush=True); sys.exit(6)"
    )
    first_two = [failure, hung] if failure_ordinal == 1 else [hung, failure]
    _commit_integration_policy(
        work,
        [
            *first_two,
            _integration_python(
                f"import pathlib; pathlib.Path({str(forbidden)!r}).touch()"
            ),
        ],
    )
    monkeypatch.setattr(drv, "concurrent_gate_limit", lambda: 2)
    try:
        with pytest.raises(GateFailure, match=r"gate failed \(exit 6\)"):
            drv.cmd_integrate(_integrate_ns(drv, repo=str(work), no_push=True))
        still_running = processes_carrying(marker)
    finally:
        stop_test_processes_carrying(marker)
    assert ready.exists() and grandchild_ready.exists()
    assert still_running == [], "the cancelled gate or grandchild still runs"
    assert not forbidden.exists()
    common = Path(
        _git(
            work, "rev-parse", "--path-format=absolute", "--git-common-dir"
        ).stdout.strip()
    )
    head = _git(work, "rev-parse", "HEAD").stdout.strip()
    receipt = json.loads(
        (
            storage_path(common.parent, "integration-receipts") / f"{head}.gates.json"
        ).read_text(encoding="utf-8")
    )
    assert receipt["execution"]["failure_policy"] == "cancel_remaining"
    assert receipt["execution"]["failure_trigger"] == {
        "command_id": f"local.always.{failure_ordinal}",
        "failure_scope": "partition",
        "reason": "exit 6",
    }
    records = {row["id"]: row for row in receipt["commands"]}
    failed = records[f"local.always.{failure_ordinal}"]
    cancelled = records[f"local.always.{3 - failure_ordinal}"]
    assert (failed["status"], failed["returncode"]) == ("failure", 6)
    assert (cancelled["status"], cancelled["returncode"]) == ("cancelled", 137)
    assert records["local.always.3"]["status"] == "skipped"
    assert Path(failed["stdout_path"]).read_text(encoding="utf-8") == (
        "independent exit six\n"
    )
    assert "independent exit six" in capfd.readouterr().err


def test_integrate_cancels_later_gates_after_an_earlier_failure(
    drv, origin_and_clone, monkeypatch, borrowed_gate_python
):
    _, work = origin_and_clone
    started = str(work.parent / "second-started")
    marker = hung_child_marker()
    # The second gate never ends by itself: only its cancellation ends it.
    hung = shlex.join(
        [
            sys.executable,
            "-c",
            f"import pathlib\npathlib.Path({started!r}).touch()\n" + HUNG_CHILD_SOURCE,
            marker,
        ]
    )
    _commit_integration_policy(work, [_wait_for(started, then="sys.exit(4)"), hung])
    monkeypatch.setattr(drv, "concurrent_gate_limit", lambda: 2)
    try:
        with pytest.raises(GateFailure, match=r"gate failed \(exit 4\)"):
            drv.cmd_integrate(_integrate_ns(drv, repo=str(work), no_push=True))
        still_running = processes_carrying(marker)
    finally:
        stop_test_processes_carrying(marker)
    assert still_running == [], "the cancelled gate still runs"


@pytest.mark.parametrize("mode", [LandingMode.PRESUBMIT, LandingMode.POSTSUBMIT])
def test_every_gate_run_holds_the_host_slot_for_its_heavy_block(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, mode: LandingMode
) -> None:
    # 2026-11-12: a batch-queue run started its heavy gates while a land
    # --fast try run held the host's slot, because only the try run took it.
    # The slot now wraps the heavy block of every gate run.
    from molt import host_capacity

    monkeypatch.delenv(host_capacity.HOST_WORK_HELD_ENV, raising=False)
    slot = tmp_path / "host-work"
    seen: dict[tuple[str, ...], tuple[str | None, bool]] = {}

    def run_captured_gate(
        command: Sequence[str],
        repo: Path,
        environment: object,
        cancelled: object,
        streams: object = None,
    ) -> molt_dev_gates.GateOutcome:
        seen[tuple(command)] = (
            host_capacity.held_slot_environment().get(host_capacity.HOST_WORK_HELD_ENV),
            (slot / "landing.holder").is_file(),
        )
        return _gate_outcome(0, "", "", None)

    class Progress:
        def emit(self, event: str, **details: object) -> None:
            pass

    environment = GateEnvironment(ProcessEnvironment(os.environ), None, False)
    runtime = molt_dev_gates.GateRuntime(
        repo=tmp_path,
        environments={("python",): environment, ("cargo",): environment},
        cargo_outputs={},
        capacity_requirements={},
        progress=Progress(),
        check_source=lambda: None,
        source_changes=lambda: (),
        source_identity=lambda: {"commit": "0" * 40, "tree": "1" * 40},
        policy_text="",
        executor_max_workers=None,
        resource_limits={},
        toolchains={},
        receipt_path=tmp_path / "receipt.json",
        output_dir=tmp_path / "receipt.d" / "run",
        run_captured_gate=run_captured_gate,
        observe_capacity=lambda *args, **kwargs: (),
        say=lambda message: None,
        ok=lambda message: None,
        mode=mode,
    )
    gates = [
        SelectedGate(command=("light",), toolchains=("python",)),
        SelectedGate(command=("heavy",), toolchains=("cargo",)),
    ]
    molt_dev_gates.run_selected_gates(gates, runtime, [], host_limit=lambda: 1)

    assert seen[("light",)] == (None, False)
    assert seen[("heavy",)] == (
        str(slot.resolve()),
        mode is LandingMode.PRESUBMIT,  # a landing goes ahead of other work
    )
    assert host_capacity.HOST_WORK_HELD_ENV not in os.environ


@pytest.mark.parametrize("cause", ["gate exit", "outside writer"])
def test_gate_block_blames_the_candidate_only_for_a_gate_exit(drv, tmp_path, cause):
    # The landing queue bisects on CandidateFailure. A gate's nonzero exit is
    # one; a runner stop (here the executor sees an outside writer dirty the
    # source and stops scheduling) must stay a plain DriverError.

    changes: list[tuple[str, ...]] = [()]
    ran: list[object] = []

    def run_captured_gate(command, repo, environment, cancelled, streams=None):
        ran.append(command)
        if cause == "outside writer":
            changes[0] = ("?? stray.txt",)
            return _gate_outcome(0, "", "", None)
        return _gate_outcome(3, "", "", None)

    class Progress:
        def emit(self, event, **details):
            pass

    environment = ProcessEnvironment(os.environ)
    runtime = molt_dev_gates.GateRuntime(
        repo=tmp_path,
        environments={("python",): GateEnvironment(environment, None, False)},
        cargo_outputs={},
        capacity_requirements={},
        progress=Progress(),
        check_source=lambda: None,
        source_changes=lambda: changes[0],
        source_identity=lambda: {"commit": "0" * 40, "tree": "1" * 40},
        policy_text="",
        executor_max_workers=None,
        resource_limits={},
        toolchains={},
        receipt_path=tmp_path / "receipt.json",
        output_dir=tmp_path / "receipt.d" / "run",
        run_captured_gate=run_captured_gate,
        observe_capacity=lambda *args, **kwargs: (),
        say=lambda message: None,
        ok=lambda message: None,
    )
    gates = [
        SelectedGate(
            command=("gate", str(index)), toolchains=("python",), concurrent=True
        )
        for index in (1, 2)
    ]
    with pytest.raises(DriverError) as exc:
        molt_dev_gates.run_selected_gates(gates, runtime, [], host_limit=lambda: 1)
    if cause == "gate exit":
        assert isinstance(exc.value, GateFailure)
        assert "gate failed (exit 3)" in str(exc.value)
    else:
        assert not isinstance(exc.value, CandidateFailure)
        assert "gate block stopped" in str(exc.value)
        assert "stray.txt" in str(exc.value)
    # One gate at a time: the second never starts after either cause.
    assert ran == [("gate", "1")]


def test_postsubmit_keeps_going_and_names_every_failed_gate(
    drv: ModuleType, tmp_path: Path
) -> None:
    # HF-937: a first-failure stop let one red static check hide every later
    # gate on main for 20 days. Postsubmit runs them all and names each one.
    ran: list[str] = []

    def run_captured_gate(
        command: Sequence[str],
        repo: Path,
        environment: object,
        cancelled: Callable[[], bool],
        streams: tuple[Path, ...] | None = None,
    ) -> object:
        name = next(
            (str(part) for part in command if str(part).startswith("tests/")),
            str(command[-1]),
        )
        if "--collect-only" in command:
            name = f"collect:{name}"
        ran.append(name)
        if streams is not None:
            for path in streams:
                path.open("x").close()
        failing = {
            "light-1",
            "light-3",
            "tests/test_heavy_1.py",
            "collect:tests/test_uncollectable.py",
        }
        return _gate_outcome(3 if name in failing else 0, "", "", None)

    class Progress:
        def emit(self, event: str, **details: object) -> None:
            pass

    runtime = molt_dev_gates.GateRuntime(
        repo=tmp_path,
        environments={
            ("python",): GateEnvironment(ProcessEnvironment(os.environ), None, False)
        },
        cargo_outputs={},
        capacity_requirements={},
        progress=Progress(),
        check_source=lambda: None,
        source_changes=lambda: (),
        source_identity=lambda: {"commit": "0" * 40, "tree": "1" * 40},
        policy_text="",
        executor_max_workers=None,
        resource_limits={},
        toolchains={},
        receipt_path=tmp_path / "receipt.json",
        output_dir=tmp_path / "receipt.d" / "run",
        run_captured_gate=run_captured_gate,
        observe_capacity=lambda *args, **kwargs: (),
        say=lambda message: None,
        ok=lambda message: None,
    )
    # The always block: every gate finishes and its receipt records each one.
    light = [
        SelectedGate(
            command=("gate", f"light-{index}"), toolchains=("python",), concurrent=True
        )
        for index in (1, 2, 3)
    ]
    heavy = [
        SelectedGate(
            command=("python", "-m", "pytest", "-q", f"tests/test_heavy_{index}.py"),
            toolchains=("python",),
            pytest=True,
        )
        for index in (1, 2)
    ]
    uncollectable = SelectedGate(
        command=("python", "-m", "pytest", "-q", "tests/test_uncollectable.py"),
        toolchains=("python",),
        pytest=True,
        collection_command=(
            "python",
            "-m",
            "pytest",
            "-q",
            "tests/test_uncollectable.py",
            "--collect-only",
        ),
    )
    with pytest.raises(CandidateFailure) as exc:
        molt_dev_gates.run_selected_gates(
            [uncollectable, *light, *heavy],
            runtime,
            [],
            host_limit=lambda: 1,
            keep_going=True,
        )
    message = str(exc.value)
    assert message.startswith("4 gate(s) failed:")
    for name in ("light-1", "light-3", "tests/test_heavy_1.py", "test_uncollectable"):
        assert name in message
    # A gate that does not collect never executes; the others still run.
    assert "tests/test_uncollectable.py" not in ran
    # Every gate ran after the first failure; the passing ones passed.
    assert {"light-1", "light-2", "light-3"} <= set(ran)
    assert "tests/test_heavy_2.py" in ran
    passed = {gate.command[-1] for gate in runtime.passed}
    assert passed == {"light-2", "tests/test_heavy_2.py"}
    receipt = json.loads(runtime.receipt_path.read_text(encoding="utf-8"))
    statuses = {record["argv"][-1]: record["status"] for record in receipt["commands"]}
    assert statuses == {
        "light-1": "failure",
        "light-2": "success",
        "light-3": "failure",
    }


def test_supersession_wins_over_an_earlier_gate_failure(
    drv: ModuleType, tmp_path: Path
) -> None:
    from types import SimpleNamespace

    ran: list[str] = []

    def run_captured_gate(
        command: Sequence[str],
        repo: Path,
        environment: object,
        cancelled: Callable[[], bool],
        streams: tuple[Path, ...] | None = None,
    ) -> object:
        ran.append(str(command[-1]))
        for path in streams or ():
            path.open("x").close()
        return _gate_outcome(3 if command[-1] == "light-1" else 0, "", "", None)

    failed: list[CandidateFailure] = []
    runtime = molt_dev_gates.GateRuntime(
        repo=tmp_path,
        environments={
            ("python",): GateEnvironment(ProcessEnvironment(os.environ), None, False)
        },
        cargo_outputs={},
        capacity_requirements={},
        progress=SimpleNamespace(emit=lambda *_args, **_kwargs: None),
        check_source=lambda: None,
        source_changes=lambda: (),
        source_identity=lambda: {"commit": "0" * 40, "tree": "1" * 40},
        policy_text="",
        executor_max_workers=None,
        resource_limits={},
        toolchains={},
        receipt_path=tmp_path / "receipt.json",
        output_dir=tmp_path / "receipt.d" / "run",
        run_captured_gate=run_captured_gate,
        observe_capacity=lambda *args, **kwargs: (),
        say=lambda message: None,
        ok=lambda message: None,
        cancelled=lambda: bool(failed),  # main has moved past the commit
        cancel_reason=molt_dev_gates.CancelReason.UPSTREAM_ADVANCED,
        failed=failed,
    )
    gates = [
        SelectedGate(command=("gate", f"light-{index}"), toolchains=("python",))
        for index in (1, 2)
    ]
    with pytest.raises(molt_dev_gates.GateCancellation) as exc:
        molt_dev_gates.run_selected_gates(gates, runtime, [], keep_going=True)
    assert exc.value.reason is molt_dev_gates.CancelReason.UPSTREAM_ADVANCED
    assert [error.shown for error in failed] == [("gate light-1",)]
    assert ran == ["light-1"]


def test_postsubmit_continuation_preserves_real_cancelled_streams(
    drv: ModuleType, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from dataclasses import replace
    import threading

    from molt import host_capacity
    from tools import molt_dev_common
    from tools.molt_dev_policy import LandingMode

    # Real guarded children create exclusive files. The first failure waits
    # until its sibling has started, so cancellation leaves actual streams.
    script = textwrap.dedent(
        """
        import pathlib, sys, time
        root, name = pathlib.Path(sys.argv[1]), sys.argv[2]
        count = root / (name + '.count')
        n = int(count.read_text()) + 1 if count.exists() else 1
        count.write_text(str(n))
        print(name, n, flush=True)
        if name == 'red-2' and n == 1:
            (root / 'sibling-started').touch()
            time.sleep(30)
        if name == 'red-1':
            deadline = time.monotonic() + 20
            while not (root / 'sibling-started').exists():
                assert time.monotonic() < deadline
                time.sleep(.01)
        sys.exit(3 if name.startswith('red') else 0)
        """
    )
    gates = [
        SelectedGate(
            command=(sys.executable, "-c", script, str(tmp_path), name),
            toolchains=("python", "cargo"),
        )
        for name in ("green-1", "red-1", "red-2", "green-2")
    ]
    green_done = threading.Event()
    launches: list[tuple[str, Path]] = []

    def run(
        command: tuple[str, ...],
        repo: Path,
        environment: GateEnvironment,
        cancelled: Callable[[], bool],
        streams: tuple[Path, Path],
    ) -> molt_dev_gates.GateOutcome:
        name = command[-1]
        launches.append((name, streams[0]))
        if name == "red-2" and (tmp_path / "red-2.count").exists():
            assert green_done.wait(_HANG_BOUND_S)
        outcome = molt_dev_gates.GateOutcome(
            molt_dev_common._run_captured_gate(
                command,
                repo=repo,
                env=environment.environment,
                cancelled=cancelled,
                streams=streams,
            )
        )
        if name == "green-2":
            green_done.set()
        return outcome

    monkeypatch.setattr(molt_dev_gates, "_local_cargo_gates", lambda: 2)
    runtime = replace(
        _heavy_runtime(molt_dev_gates, tmp_path, gates, run),
        mode=LandingMode.POSTSUBMIT,
    )
    # The fixture needs two simultaneous children. Its private slot isolates
    # the cancellation test from the enclosing pytest worker's resource grant.
    with (
        host_capacity.host_work_slot(
            host_capacity.host_work_dir(runtime.repo),
            label="postsubmit cancellation fixture",
            work=host_capacity.HostWorkClass.DEVELOPMENT,
            say=runtime.say,
        ),
        pytest.raises(CandidateFailure, match=r"2 gate\(s\) failed"),
    ):
        molt_dev_gates.run_selected_gates(
            gates, runtime, [], host_limit=lambda: 2, keep_going=True
        )
    assert {gate.command[-1] for gate in runtime.passed} == {"green-1", "green-2"}
    assert (tmp_path / "green-1.count").read_text(encoding="utf-8") == "1"
    assert (tmp_path / "green-2.count").read_text(encoding="utf-8") == "1"
    assert (tmp_path / "red-1.count").read_text(encoding="utf-8") == "1"
    assert (tmp_path / "red-2.count").read_text(encoding="utf-8") == "2"
    paths = [path for _name, path in launches]
    assert len(paths) == len(set(paths))
    assert all(path.is_file() and path.read_text(encoding="utf-8") for path in paths)
    first = runtime.output_dir / "gate-003.stdout.log"
    assert first.read_text(encoding="utf-8").strip() == "red-2 1"
    assert any("postsubmit-rest-1" in path.parts for path in paths)
    for gate in runtime.passed:
        assert runtime.passed_logs[molt_dev_gates.display(gate.command)].is_file()


@pytest.mark.usefixtures("ample_host_memory")
def test_postsubmit_stops_on_runner_fault_after_candidate_failure(
    drv: ModuleType, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    import threading

    from molt import host_capacity

    # Both simulated partitions must be admitted to exercise their cancellation
    # ordering. Their callback runner does not start any subprocesses.
    monkeypatch.setattr(host_capacity, "execution_cpu_count", lambda: 2)
    started = threading.Event()
    launched: list[str] = []

    def run(
        command: tuple[str, ...],
        repo: Path,
        environment: GateEnvironment,
        cancelled: Callable[[], bool],
        streams: tuple[Path, Path],
    ) -> molt_dev_gates.GateOutcome:
        name = next(part for part in command if part.startswith("tests/"))
        launched.append(name)
        for path in streams:
            path.open("x").close()
        if name == "tests/red.py":
            assert started.wait(_CALLBACK_BOUND_S)
            return _gate_outcome(3, "", "")
        assert name == "tests/runner.py"
        started.set()
        deadline = time.monotonic() + _CALLBACK_BOUND_S
        while not cancelled() and time.monotonic() < deadline:
            threading.Event().wait(0.01)
        assert cancelled()
        raise RuntimeError("real runner refusal")

    gates = [
        SelectedGate(
            ("python", "-m", "pytest", f"tests/{name}.py"), ("python",), pytest=True
        )
        for name in ("red", "runner", "unstarted")
    ]
    runtime = _heavy_runtime(molt_dev_gates, tmp_path, gates, run)
    with pytest.raises(GateFailure) as caught:
        molt_dev_gates.run_selected_gates(
            gates, runtime, [], host_limit=lambda: 2, keep_going=True
        )
    assert not caught.value.clean_closure
    assert any(
        "real runner refusal" in str(error) for error in caught.value.guard_errors
    )
    assert sorted(launched) == ["tests/red.py", "tests/runner.py"]


@pytest.mark.parametrize("second_rc", [0, 1])
def test_gate_infrastructure_retry_keeps_junit_with_its_actual_stream(
    tmp_path: Path, second_rc: int
) -> None:
    import errno
    from molt.process_spawn import ProcessLaunchError
    from tools import molt_dev_queue as queue

    gate = SelectedGate(
        ("python", "-m", "pytest", "tests/gate.py"), ("python",), pytest=True
    )
    attempts: list[Path] = []
    node = "tests/gate.py::test_value"

    def run(
        command: tuple[str, ...],
        repo: Path,
        environment: GateEnvironment,
        cancelled: Callable[[], bool],
        streams: tuple[Path, Path],
    ) -> molt_dev_gates.GateOutcome:
        attempts.append(streams[0])
        for path in streams:
            path.open("x").close()
        if len(attempts) == 1:
            error = ProcessLaunchError(
                command, OSError(errno.EAGAIN, "resource unavailable")
            )
            error.cleanup_closed = True
            raise error
        report = Path(_option_value(command, "--junitxml="))
        assert report.parent == streams[0].parent
        _junit_report(report, {node: "failed" if second_rc else "passed"})
        return _gate_outcome(second_rc, "", "")

    runtime = _heavy_runtime(molt_dev_gates, tmp_path, [gate], run)
    if second_rc:
        with pytest.raises(GateFailure):
            molt_dev_gates._run_executor_block([(1, gate)], runtime, [], 1)
        failed = molt_dev_gates._failed_tests(gate, 1, runtime.output_dir, runtime)
        assert failed is not None and failed.failed == (node,)
        assert queue._postsubmit_failures(runtime.output_dir) == (node,)
    else:
        molt_dev_gates._run_executor_block([(1, gate)], runtime, [], 1)
        passed = runtime.passed_logs[molt_dev_gates.display(gate.command)]
        assert passed == attempts[-1]
        assert molt_dev_gates.junit_path(passed.parent, 1).is_file()
    assert len(attempts) == 2 and len(set(attempts)) == 2
    assert attempts[0].is_file() and attempts[1].is_file()


@pytest.mark.parametrize("continuation", [False, True])
def test_postsubmit_terminal_memory_pressure_preserves_identity_and_stops(
    tmp_path: Path, continuation: bool
) -> None:
    node = "tests/pressure.py::test_value"
    launched: list[str] = []

    def run(
        command: tuple[str, ...],
        repo: Path,
        environment: GateEnvironment,
        cancelled: Callable[[], bool],
        streams: tuple[Path, Path],
    ) -> molt_dev_gates.GateOutcome:
        assert "tests/pressure.py" in command
        for path in streams:
            path.open("x").close()
        selected = _option_value(command, "--molt-run-nodes=")
        skipped = _option_value(command, "--molt-skip-nodes=")
        kind = "isolate" if selected else "continue" if skipped else "first"
        launched.append(kind)
        if continuation and not skipped:
            _junit_report(
                Path(_option_value(command, "--junitxml=")),
                {node: "passed" if selected else "failed"},
            )
            return _gate_outcome(0 if selected else 1, "", "")
        return _gate_outcome(
            137,
            "",
            "",
            violation=memory_guard.RssViolation(0, 1024, "gate", "process_tree"),
        )

    gate = SelectedGate(
        ("python", "-m", "pytest", "--maxfail=1", "tests/pressure.py"),
        ("python",),
        pytest=True,
    )
    sibling = SelectedGate(
        ("python", "-m", "pytest", "tests/unstarted.py"), ("python",), pytest=True
    )
    runtime = _heavy_runtime(molt_dev_gates, tmp_path, [gate, sibling], run)
    with pytest.raises(molt_dev_gates.GateMemoryPressure) as caught:
        molt_dev_gates.run_selected_gates(
            [gate, sibling], runtime, [], host_limit=lambda: 1, keep_going=True
        )
    assert caught.value.shown == (molt_dev_gates.display(gate.command),)
    assert not runtime.passed
    assert launched == (
        ["first", "isolate", "continue"] if continuation else ["first", "first"]
    )


@pytest.mark.parametrize("closed_replay", [True, False])
def test_postsubmit_memory_replay_requires_a_same_cell_pass(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, closed_replay: bool
) -> None:
    """A gate that passed in its class and is stopped there alone is red, and
    only a pass of the same cell repairs it. A raw exit 137 is no evidence."""
    from dataclasses import replace
    from tools import landing_verdicts as admission, molt_dev_queue as queue
    from tools.molt_dev_policy import failed_gate
    from molt import host_capacity

    # A real block used 15,152,074,752 bytes against a 15,096,453,120
    # byte class. Even the unpadded sample cannot be an admission floor.
    budget = host_capacity.HostBudget(24, 23_686_387_712)
    monkeypatch.setattr(
        host_capacity.HostBudget, "observe", staticmethod(lambda: budget)
    )
    monkeypatch.setattr(host_capacity, "cpu_count", lambda: 24)
    monkeypatch.setattr(
        host_capacity, "host_work_dir", lambda _repo: tmp_path / "credits"
    )

    gate = SelectedGate(
        ("python", "-m", "pytest", "tests/pressure.py"), ("python",), pytest=True
    )
    sibling = SelectedGate(("echo", "later"), ())
    launches: list[str] = []

    def run(
        command: tuple[str, ...],
        repo: Path,
        environment: GateEnvironment,
        cancelled: Callable[[], bool],
        streams: tuple[Path, Path],
    ) -> molt_dev_gates.GateOutcome:
        for stream in streams:
            stream.open("x").close()
        if "tests/pressure.py" not in command:
            launches.append("later")
            return _gate_outcome(0, "", "")
        assert environment.memory_lease is not None
        assert environment.memory_lease.ledger.budget_kb * 1024 <= 15_096_453_120
        launches.append("pressure")
        if not closed_replay and launches.count("pressure") == 2:
            return _gate_outcome(137, "", "")
        return _gate_outcome(
            137,
            "",
            "",
            violation=memory_guard.RssViolation(0, 14_796_948, "gate", "process_tree"),
        )

    runtime = replace(
        _heavy_runtime(molt_dev_gates, tmp_path, [gate, sibling], run),
        mode=LandingMode.POSTSUBMIT,
        passes={gate: 14_000_000_000},
    )
    base = runtime.source_identity()["commit"]
    with pytest.raises(DriverError) as stopped:
        molt_dev_gates.run_selected_gates(
            [gate, sibling], runtime, [], host_limit=lambda: 1, keep_going=True
        )
    assert launches.count("pressure") == 2
    units = tuple(admission.recorded_units(runtime.output_dir, base))
    if not closed_replay:
        assert not isinstance(stopped.value, CandidateFailure)
        assert not units
        return
    assert isinstance(stopped.value, CandidateFailure)
    assert stopped.value.shown == (molt_dev_gates.display(gate.command),)
    assert runtime.passed == [sibling]
    (unit,) = units
    (failure,) = unit.failures
    verdict = queue.RedVerdict(base, (failed_gate(gate),), (failure,))
    assert not unit.covers(failure)
    case = "tests/pressure.py::test_value"
    candidate = tmp_path / "candidate"
    candidate.mkdir()
    _junit_report(molt_dev_gates.junit_path(candidate, 0), {case: "passed"})
    admission.record_unit(
        gate,
        0,
        candidate,
        repo=tmp_path,
        output=candidate,
        commit="candidate",
        passed=True,
        returncode=0,
        pytest=True,
        mode=LandingMode.PRESUBMIT,
    )
    (passed,) = admission.recorded_units(candidate, "candidate")
    for evidence in (
        (),
        (unit,),
        (replace(passed, cell="other"),),
        (replace(passed, gate=sibling),),
        (replace(passed, passed_tests=frozenset()),),
        (passed,),
    ):
        decision = admission.decide(
            base=base,
            verdict=verdict,
            failed=(gate,) if evidence == (unit,) else (),
            uncovered=(),
            observations=evidence,
            absent={},
        )
        assert decision.outcome is (
            admission.Outcome.LANDED
            if evidence == (passed,)
            else admission.Outcome.UNDECIDED
        )


@pytest.mark.parametrize("passed", [None, 15_500_000_000])
def test_a_memory_stop_of_a_gate_that_never_passed_in_its_class_is_not_red(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, passed: int | None
) -> None:
    """A pass above the class shows nothing about the class. The first stop is
    not final either: with one worker the gate can still pass."""
    from dataclasses import replace
    from molt import host_capacity

    host = host_capacity.HostBudget(24, 23_686_387_712)
    monkeypatch.setattr(host_capacity.HostBudget, "observe", staticmethod(lambda: host))
    monkeypatch.setattr(host_capacity, "cpu_count", lambda: 24)
    monkeypatch.setattr(
        host_capacity, "host_work_dir", lambda _repo: tmp_path / "credits"
    )
    gate = SelectedGate(
        ("python", "-m", "pytest", "tests/pressure.py"), ("python",), pytest=True
    )
    launches: list[object] = []

    def run(
        command: tuple[str, ...],
        repo: Path,
        environment: GateEnvironment,
        cancelled: Callable[[], bool],
        streams: tuple[Path, Path],
    ) -> molt_dev_gates.GateOutcome:
        for stream in streams:
            stream.open("x").close()
        launches.append(command)
        stop = memory_guard.RssViolation(0, 14_796_948, "gate", "process_tree")
        return _gate_outcome(137, "", "", violation=stop)

    mode = LandingMode.POSTSUBMIT
    argv, profile = molt_dev_gates.gate_resource_key(gate, repo=tmp_path, mode=mode)
    receipt = tmp_path / "earlier.heavy.json"
    record = {
        "argv": argv.split("\0"),
        "backend_cargo_profile": profile,
        "peak_rss_bytes": passed or 14_000_000_000,
        "status": "failure" if passed is None else "success",
    }
    receipt.write_text(json.dumps({"commands": [record]}), encoding="utf-8")
    passes = molt_dev_gates.passed_peaks([gate], [receipt], repo=tmp_path, mode=mode)
    assert passes == ({} if passed is None else {gate: passed})
    runtime = replace(
        _heavy_runtime(molt_dev_gates, tmp_path, [gate], run), mode=mode, passes=passes
    )
    with pytest.raises(molt_dev_gates.GatesNotRun):
        molt_dev_gates.run_selected_gates([gate], runtime, [], keep_going=True)
    assert len(launches) == 2
    held = molt_dev_gates.postsubmit_class(host).memory_bytes
    assert held is not None
    assert runtime.not_run == [
        NotRun(gate, held, held, stopped_bytes=14_796_948 * 1024)
    ]


def test_a_memory_stop_on_one_backend_does_not_hide_a_wrong_answer_on_another(
    tmp_path: Path,
) -> None:
    """The program's one reason is the memory stop. The mismatch is main's."""
    from dataclasses import replace

    gate = SelectedGate(("python", "tests/molt_diff.py", "--jobs", "1", "p.py"), ())
    runtime = replace(
        _heavy_runtime(molt_dev_gates, tmp_path, [gate], None),
        mode=LandingMode.POSTSUBMIT,
    )
    stdout = tmp_path / "gate-001.stdout.log"
    record = {
        "status": molt_dev_gates.GateVerdict.FAILED,
        "peak_rss_bytes": 1024,
        "stdout_path": str(stdout),
    }
    passed = {"raw_status": "pass", "resource_failure": None}
    mismatch = {"raw_status": "fail", "resource_failure": None}
    stopped = {
        "raw_status": "oom",
        "resource_failure": "rss_limit_exceeded",
        "rss_limit_exceeded": True,
    }
    # The program printed the guard's words, or its own allocation failed.
    printed = {**stopped, "rss_limit_exceeded": False}
    allocation = {"raw_status": "oom", "resource_failure": "allocation_failed"}

    def peak(*backends: Mapping[str, object]) -> int | None:
        test = {"record_type": "test", "file": "p.py", "resolved_status": "oom"}
        rows = [
            test,
            *({"record_type": "backend", "file": "p.py", **b} for b in backends),
        ]
        stdout.with_suffix(".jsonl").write_text(
            "".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8"
        )
        return molt_dev_gates._programs_memory_peak(gate, record, runtime)

    assert peak(passed, stopped) == 1024
    for red in ((mismatch, stopped), (printed,), (allocation,), ()):
        assert peak(*red) is None


@pytest.mark.parametrize("postsubmit", [True, False])
def test_a_gate_that_its_class_can_never_hold_does_not_end_postsubmit(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, postsubmit: bool
) -> None:
    """HF-1602: at b59fcaec93 one such gate left 147 gates with no verdict."""
    from dataclasses import replace
    from molt import host_capacity
    from tools.molt_dev_try_run import TryRunClock

    gib = 1 << 30
    host = host_capacity.HostBudget(24, 22 * gib)
    monkeypatch.setattr(host_capacity.HostBudget, "observe", staticmethod(lambda: host))
    # A declared size is refused. A measured peak from a larger grant is not:
    # it asks for the whole class, and the run there decides.
    floor = (18 if postsubmit else 25) * gib
    wide = SelectedGate(
        (
            "python",
            "-m",
            "pytest",
            f"--molt-worker-memory-gb={floor // gib}",
            "tests/wide.py",
        ),
        ("python",),
        pytest=True,
    )
    narrow = SelectedGate(("cargo", "narrow"), ("cargo",))
    launches: list[object] = []

    def run(
        command: str | tuple[str, ...],
        repo: Path,
        environment: GateEnvironment,
        cancelled: Callable[[], bool],
        streams: tuple[Path, Path],
    ) -> molt_dev_gates.GateOutcome:
        for stream in streams:
            stream.open("x").close()
        launches.append(command)
        return _gate_outcome(0, "", "")

    # The post-submit class holds 14 GiB and a try 22 GiB.
    runtime = replace(
        _heavy_runtime(molt_dev_gates, tmp_path, [wide, narrow], run),
        mode=LandingMode.POSTSUBMIT if postsubmit else LandingMode.PRESUBMIT,
        try_run=None if postsubmit else TryRunClock("try run", 60.0),
        observations={narrow: molt_dev_gates.GateObservation(20 * gib, None)},
    )
    refusal = molt_dev_gates.GatesNotRun if postsubmit else molt_dev_gates.GateStopped
    held = (14 if postsubmit else 22) * gib
    sizes = (
        rf"needs at least (1 CPUs and )?{floor} bytes; "
        rf"its class holds (\d+ CPUs and )?{held} bytes"
    )
    with pytest.raises(refusal, match=sizes):
        molt_dev_gates.run_selected_gates(
            [wide, narrow], runtime, [], keep_going=postsubmit
        )
    assert runtime.passed == ([narrow] if postsubmit else [])
    assert len(launches) == len(runtime.passed)
    if postsubmit:
        record = json.loads(
            molt_dev_gates.prerequisite_receipt_path(runtime.receipt_path).read_text(
                encoding="utf-8"
            )
        )
        (item,) = record["deferred"]
        assert item["command"] == list(wide.argv)
        assert [need["kind"] for need in item["missing"]] == ["host class"]
        assert runtime.not_run == [NotRun(wide, floor, 14 * gib)]


def test_a_gate_that_did_not_run_is_never_a_farm_pass() -> None:
    """HF-1602: only an unproven or failed post-submit receipt may name one."""
    from tools import trunk_landing

    config = _gate_config()
    gates = [SelectedGate("echo ran", ()), SelectedGate("echo wide", ())]

    def admit(purpose: trunk_landing.FarmPurpose, **fields: object) -> None:
        request = trunk_landing.landing_request(
            "a" * 40,
            "b" * 40,
            gates,
            config=config,
            keep_going=True,
            purpose=purpose,
        )
        receipt = {
            **trunk_landing.landing_result(request),
            "source_tree_state": "clean",
            "status": "unproven",
            "passed": [0],
            "not_run": [{"gate": 1, "floor_bytes": 2, "class_bytes": 1}],
            "seconds": [1.0],
            "toolchains": {name: {} for name in config.admitted_toolchain_names(gates)},
            **fields,
        }
        trunk_landing.admit_result(receipt, request, config=config)

    postsubmit = trunk_landing.FarmPurpose.POSTSUBMIT
    admit(postsubmit)
    admit(postsubmit, status="failure", passed=[])
    for purpose, fields in (
        (postsubmit, {"status": "success"}),
        (postsubmit, {"passed": [0, 1]}),
        (postsubmit, {"not_run": []}),
        (trunk_landing.FarmPurpose.LANDING, {}),
        (trunk_landing.FarmPurpose.PRECHECK, {"status": "failure"}),
    ):
        with pytest.raises(DriverError, match="gates it did not run"):
            admit(purpose, **fields)


@pytest.mark.parametrize("light", [False, True])
def test_closed_postsubmit_memory_stop_releases_the_lease_before_one_replay(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, light: bool
) -> None:
    from dataclasses import replace
    from molt import host_capacity

    gib = 1 << 30
    state = tmp_path / "slots"
    launches: list[int] = []
    waits: list[int] = []
    gate = (
        SelectedGate(("echo", "probe"), ())
        if light
        else SelectedGate(("cargo", "check"), ("cargo",))
    )
    monkeypatch.setattr(host_capacity, "host_work_dir", lambda _repo: state)
    monkeypatch.setattr(host_capacity, "_POLL_SECONDS", 0)

    def observe() -> host_capacity.HostBudget:
        if launches and not waits:
            assert not list(state.glob("development.grants/*.grant"))
            waits.append(len(launches))
            return host_capacity.HostBudget(4, 64 * gib, gib)
        return host_capacity.HostBudget(4, 64 * gib, 30 * gib)

    monkeypatch.setattr(host_capacity.HostBudget, "observe", staticmethod(observe))

    def run(
        command: str | tuple[str, ...],
        repo: Path,
        environment: GateEnvironment,
        cancelled: Callable[[], bool],
        streams: tuple[Path, Path],
    ) -> molt_dev_gates.GateOutcome:
        for stream in streams:
            stream.open("x").close()
        launches.append(len(waits))
        if len(launches) == 1:
            return _gate_outcome(
                137,
                "",
                "",
                peak=8 * gib,
                violation=memory_guard.RssViolation(
                    0, 8 * gib // 1024, "gate", "process_tree"
                ),
            )
        return _gate_outcome(0, "", "")

    runtime = replace(
        _heavy_runtime(molt_dev_gates, tmp_path, [gate], run),
        mode=LandingMode.POSTSUBMIT,
    )
    molt_dev_gates.run_selected_gates([gate], runtime, [], keep_going=True)
    assert launches == [0, 1]
    assert runtime.passed == [gate]


@pytest.mark.parametrize("mode", ["presubmit", "postsubmit", "try-run"])
@pytest.mark.usefixtures("ample_host_memory")
def test_development_gate_groups_release_their_host_share(
    drv: ModuleType, tmp_path: Path, monkeypatch: pytest.MonkeyPatch, mode: str
) -> None:
    # Development releases the larger grant before the smaller group runs.
    # The integration block is exclusive and admits once.
    from collections.abc import Iterator
    from contextlib import contextmanager

    from molt import host_capacity
    from tools.molt_dev_policy import LandingMode
    from tools.molt_dev_precheck import GateRun
    from tools.molt_dev_try_run import TryRunClock, ignore_phase

    requests: list[tuple[host_capacity.HostWorkClass, host_capacity.Demand | None]] = []

    now = 0.0
    waited = 90.0 if mode == "try-run" else 0.0
    budget = TryRunClock("try run", 4.0, lambda: now) if mode == "try-run" else None
    admissions: list[tuple[str, int | None]] = []
    active: host_capacity.Demand | None = None

    @contextmanager
    def slot(
        state_dir: Path,
        *,
        label: str,
        work: host_capacity.HostWorkClass,
        say: Callable[[str], None],
        demand: host_capacity.Demand | None = None,
        **_kwargs: object,
    ) -> Iterator[host_capacity.HostWorkAdmission]:
        nonlocal active, now
        assert active is None
        requests.append((work, demand))
        active = demand
        try_memory = None if demand is None else demand.bytes_per_cpu
        admissions.append(("admit", try_memory))
        grant = (
            None
            if demand is None
            else host_capacity.Lease(
                demand.cpus, demand.memory_bytes, demand.memory_bytes
            )
        )
        now += waited
        try:
            yield host_capacity.HostWorkAdmission(waited, grant)
        finally:
            active = None
            admissions.append(("release", try_memory))

    monkeypatch.setattr(host_capacity, "host_work_slot", slot)
    monkeypatch.setattr(host_capacity, "cpu_count", lambda: 8)

    def run_captured_gate(
        command: Sequence[str],
        repo: Path,
        environment: object,
        cancelled: Callable[[], bool],
        streams: tuple[Path, ...] | None = None,
    ) -> object:
        nonlocal now
        assert not cancelled()
        now += 1.0
        assert streams is not None
        path_name = next(part for part in command if part.startswith("tests/"))
        admissions.append((path_name, None if active is None else active.bytes_per_cpu))
        for path in streams:
            path.open("x").close()
        return _gate_outcome(0, "", "", None)

    class Progress:
        def emit(self, event: str, **details: object) -> None:
            pass

    runtime = molt_dev_gates.GateRuntime(
        repo=tmp_path,
        environments={
            ("python",): GateEnvironment(ProcessEnvironment(os.environ), None, False)
        },
        cargo_outputs={},
        capacity_requirements={},
        progress=Progress(),
        check_source=lambda: None,
        source_changes=lambda: (),
        source_identity=lambda: {"commit": "0" * 40, "tree": "1" * 40},
        policy_text="",
        executor_max_workers=None,
        resource_limits={},
        toolchains={},
        receipt_path=tmp_path / "receipt.json",
        output_dir=tmp_path / "receipt.d" / "run",
        run_captured_gate=run_captured_gate,
        observe_capacity=lambda *args, **kwargs: (),
        say=lambda message: None,
        ok=lambda message: None,
        mode=LandingMode.POSTSUBMIT if mode == "postsubmit" else LandingMode.PRESUBMIT,
        try_run=budget,
        report_phase=budget.arm("host").report if budget else ignore_phase,
        cancelled=budget.expired if budget is not None else lambda: False,
        cancel_reason=molt_dev_gates.CancelReason.PRECHECK_BUDGET,
    )
    heavy = SelectedGate(
        command=(
            "python",
            "-m",
            "pytest",
            "-q",
            "--molt-worker-memory-gb=3",
            "-n",
            "0",
            "tests/test_heavy.py",
        ),
        toolchains=("python",),
        pytest=True,
    )
    small = SelectedGate(
        command=(
            "python",
            "-m",
            "pytest",
            "-q",
            "--molt-worker-memory-gb=0.75",
            "-n",
            "3",
            "tests/test_small.py",
        ),
        toolchains=("python",),
        pytest=True,
    )
    molt_dev_gates.run_selected_gates([heavy, small], runtime, [], host_limit=lambda: 4)
    if mode != "presubmit":
        work = (
            host_capacity.HostWorkClass.TRY_RUN
            if mode == "try-run"
            else host_capacity.HostWorkClass.POSTSUBMIT
        )
        assert requests == [
            (work, host_capacity.Demand(1, 3 << 30, 1, declared_floor_bytes=3 << 30)),
            (work, host_capacity.Demand(3, 1 << 30, 1, declared_floor_bytes=1 << 30)),
        ]
        assert admissions == [
            ("admit", 3 << 30),
            ("tests/test_heavy.py", 3 << 30),
            ("release", 3 << 30),
            ("admit", 1 << 30),
            ("tests/test_small.py", 1 << 30),
            ("release", 1 << 30),
        ]
        first = runtime.output_dir / "gate-001.stdout.log"
        second = runtime.output_dir / f"{mode}-rest-1" / "gate-002.stdout.log"
        assert first.is_file() and second.is_file()
        assert second.parent in molt_dev_gates.gate_evidence_directories(
            runtime.output_dir
        )
        if budget is not None:
            assert now == 182.0
            assert budget.record() == {
                "phase": "running",
                "bound_reached": False,
                "waited_seconds": 180.0,
                "wait_limit_seconds": budget.wait_seconds,
                "ran_seconds": 2.0,
                "run_limit_seconds": 4.0,
                "waits": [
                    {
                        "run": "host",
                        "holder": "the host's gate lease",
                        "seconds": 180.0,
                    }
                ],
            }
            run = GateRun(mode, runtime.output_dir, (heavy, small), runtime.passed_logs)
            assert [run.log(gate) for gate in run.gates] == [first, second]
            from tools.gate_yield import load_receipts

            assert {receipt.name for receipt, _ in load_receipts(tmp_path)} == {
                "receipt.heavy.json",
                "receipt.group-1.heavy.json",
            }
    else:
        assert requests == [(host_capacity.HostWorkClass.INTEGRATION, None)]
        assert admissions[0] == ("admit", None)
        assert admissions[-1] == ("release", None)
        assert sorted(admissions[1:-1]) == [
            ("tests/test_heavy.py", None),
            ("tests/test_small.py", None),
        ]


def test_incomplete_heavy_gate_preserves_the_first_failure(
    drv: ModuleType, tmp_path: Path
) -> None:
    attempts: dict[str, int] = {}
    said: list[str] = []

    def run_captured_gate(command, repo, environment, cancelled, streams=None):
        key = next(part for part in command if str(part).startswith("tests/"))
        attempts[key] = attempts.get(key, 0) + 1
        # The real boundary: memory_guard.run_guarded creates each stream
        # exclusively, so a rerun that reuses a path fails (FileExistsError).
        assert streams is not None
        for path in streams:
            path.open("x").close()
        if key == "tests/test_gate_1.py":
            return _gate_outcome(3, "", "", None)
        return _gate_outcome(0, "", "", None)

    class Progress:
        def emit(self, event, **details):
            pass

    environment = ProcessEnvironment(os.environ)
    runtime = molt_dev_gates.GateRuntime(
        repo=tmp_path,
        environments={("python",): GateEnvironment(environment, None, False)},
        cargo_outputs={},
        capacity_requirements={},
        progress=Progress(),
        check_source=lambda: None,
        source_changes=lambda: (),
        source_identity=lambda: {"commit": "0" * 40, "tree": "1" * 40},
        policy_text="",
        executor_max_workers=None,
        resource_limits={},
        toolchains={},
        receipt_path=tmp_path / "receipt.json",
        output_dir=tmp_path / "receipt.d" / "run",
        run_captured_gate=run_captured_gate,
        observe_capacity=lambda *args, **kwargs: (),
        say=said.append,
        ok=lambda message: None,
    )
    gates = [
        SelectedGate(
            command=("python", "-m", "pytest", "-q", f"tests/test_gate_{index}.py"),
            toolchains=("python",),
            pytest=True,
        )
        for index in (1, 2)
    ]
    with pytest.raises(GateFailure, match="gate failed .*exit 3"):
        molt_dev_gates.run_selected_gates(gates, runtime, [], host_limit=lambda: 1)
    assert attempts["tests/test_gate_1.py"] == 1


@pytest.mark.parametrize("second_rc", [0, 1, None])
@pytest.mark.parametrize(
    "gate_command",
    [
        "python tools/check_changed_crate_tests.py --base abc",
        # A consumer gate runs the crate tests inside; the rerun must not
        # land after its `--` as a path (molt-linux 2026-12-11).
        "python tools/consumer_gate.py run --base abc -- a.rs",
    ],
)
def test_a_failed_crate_test_gate_reruns_only_its_failed_tests(
    drv: ModuleType, tmp_path: Path, second_rc: int | None, gate_command: str
) -> None:
    # 2026-11-15: a whole rerun of changed-crate-tests spent 808.2 s to fail
    # the same two tests again. A run whose last line names its failed tests
    # reruns only those, from its own log, and never whole.
    from dataclasses import replace

    from tools.check_changed_crate_tests import RERUN_OPTION, SCHEMA

    launched: list[str] = []
    said: list[str] = []
    record = {
        "schema": SCHEMA,
        "status": "failed",
        "failures": ["[rule:x] cell exited 101"],
        "failed_tests": [
            {
                "cell": "rule:x",
                "argv": ["cargo", "test", "--", "--exact", "a::b"],
                "toolchains": ["cargo"],
                "packages": {"p": "p"},
                "tests": ["a::b"],
            }
        ],
    }

    def run_captured_gate(
        command: str,
        repo: Path,
        environment: GateEnvironment,
        cancelled: Callable[[], bool],
        streams: tuple[Path, Path] | None = None,
    ) -> object:
        assert streams is not None
        launched.append(command)
        if second_rc is None:
            record.pop("failed_tests")
            record["unverified"] = ["cell did not complete"]
        if RERUN_OPTION in command:
            assert second_rc is not None
            log = command.split(RERUN_OPTION, 1)[1].strip()
            assert Path(log) == tmp_path / "receipt.d/run/gate-001.stdout.log"
            streams[0].write_text("rerun\n", encoding="utf-8")
            streams[1].write_text("", encoding="utf-8")
            return _gate_outcome(second_rc, "", "", None)
        streams[0].write_text(
            "changed-crate-tests: running\n" + json.dumps(record) + "\n",
            encoding="utf-8",
        )
        streams[1].write_text("", encoding="utf-8")
        return _gate_outcome(1, "", "", None)

    gate = SelectedGate(
        command=gate_command,
        toolchains=("python", "cargo"),
        rules=("rust-test-changed",),
    )
    runtime = _heavy_runtime(molt_dev_gates, tmp_path, [gate], run_captured_gate)
    runtime = replace(runtime, say=said.append)
    if second_rc == 0:
        molt_dev_gates.run_selected_gates([gate], runtime, [], host_limit=lambda: 1)
        assert runtime.passed == [gate]
        flakes = json.loads(
            molt_dev_gates.flakes_path(runtime.output_dir).read_text(encoding="utf-8")
        )
        assert flakes[0]["tests"] == ["a::b"]
    else:
        with pytest.raises(GateFailure) as exc:
            molt_dev_gates.run_selected_gates([gate], runtime, [], host_limit=lambda: 1)
        if second_rc is None:
            assert launched == [gate_command]
            return
        assert any("first attempt" in note for note in exc.value.__notes__)
    # The first run, then only the failed-test rerun: never the whole gate.
    assert len(launched) == 2
    assert launched[1].startswith(
        f"python tools/check_changed_crate_tests.py {RERUN_OPTION} "
    )
    assert any("retry alone: 1 failed Rust test(s)" in line for line in said)


def _without_report_options(command: Sequence[str]) -> tuple[str, ...]:
    """A launched pytest argv without the JUnit report the landing adds."""
    kept: list[str] = []
    words = list(command)
    index = 0
    while index < len(words):
        word = words[index]
        if word == "-o" and words[index + 1 : index + 2] == ["junit_family=xunit1"]:
            index += 2
            continue
        if not str(word).startswith("--junitxml="):
            kept.append(word)
        index += 1
    return tuple(kept)


def _junit_report(path: Path, outcomes: dict[str, str]) -> None:
    """An xunit1 report as pytest writes it with the capacity plugin loaded."""
    from xml.sax.saxutils import quoteattr

    from molt.pytest_junit import COLLECTED_PROPERTY, NODE_ID_PROPERTY

    cases = []
    for node, outcome in outcomes.items():
        body = {"failed": "<failure message='boom'/>", "skipped": "<skipped/>"}.get(
            outcome, ""
        )
        cases.append(
            f"<testcase classname='x' name='y'><properties><property "
            f"name='{NODE_ID_PROPERTY}' value={quoteattr(node)}/></properties>"
            f"{body}</testcase>"
        )
    path.write_text(
        "<testsuites><testsuite><properties>"
        f"<property name='{COLLECTED_PROPERTY}' value='{len(outcomes)}'/></properties>"
        + "".join(cases)
        + "</testsuite></testsuites>",
        encoding="utf-8",
    )


def _option_value(command: Sequence[object], prefix: str) -> str | None:
    return next(
        (str(part)[len(prefix) :] for part in command if str(part).startswith(prefix)),
        None,
    )


@pytest.mark.usefixtures("ample_host_memory")
@pytest.mark.parametrize("named", [True, False])
def test_a_stop_cancelled_cargo_cleanup_permits_only_a_test_level_rerun(
    drv: ModuleType, tmp_path: Path, monkeypatch: pytest.MonkeyPatch, named: bool
) -> None:
    # Batch 04f8f19ff9: a flaky pytest gate's stop cancelled two compiling
    # Cargo gates, whose cleanup stayed unresolved (macOS never completes the
    # interrupted-compile inventory), so its failed test never reran alone.
    # Such cleanup still permits the test-level rerun, never a whole one.
    import threading

    failed = "tests/test_gate.py::test_flaky"
    launched: list[str] = []
    cargo_started = threading.Event()

    def run_captured_gate(
        command: Sequence[str],
        repo: Path,
        environment: object,
        cancelled: Callable[[], bool],
        streams: tuple[Path, Path] | None = None,
    ) -> molt_dev_gates.GateOutcome:
        assert streams is not None
        for path in streams:
            path.open("x").close()
        if command[0] == "cargo":
            launched.append("cargo")
            if launched.count("cargo") > 1:
                return _gate_outcome(0, "", "")
            cargo_started.set()
            deadline = time.monotonic() + _HANG_BOUND_S
            while not cancelled() and time.monotonic() < deadline:
                threading.Event().wait(0.01)
            return _gate_outcome(
                137,
                "",
                "",
                cancelled=True,
                cargo_incremental_quarantine=_DEFERRED_CARGO_RECOVERY,
            )
        assert cargo_started.wait(_HANG_BOUND_S)
        selected = _option_value(command, "--molt-run-nodes=")
        launched.append("isolate" if selected else "pytest")
        report = _option_value(command, "--junitxml=")
        if selected:
            _junit_report(Path(report), {failed: "passed"})
            return _gate_outcome(0, "", "")
        if named and report:
            _junit_report(Path(report), {failed: "failed"})
        return _gate_outcome(1, "", "")

    gates = [
        SelectedGate(("cargo", "test"), ("python", "cargo"), rules=("rust",)),
        # Without named tests: a heavy gate whose failure names no test.
        SelectedGate(
            ("python", "-m", "pytest", "-q", "tests/test_gate.py"),
            ("python",) if named else ("python", "cargo"),
            pytest=named,
            rules=() if named else ("other",),
        ),
    ]
    # Host memory sizes the local Cargo slots; both gates must run at once.
    monkeypatch.setattr(molt_dev_gates, "_local_cargo_gates", lambda: 2)
    runtime = _heavy_runtime(molt_dev_gates, tmp_path, gates, run_captured_gate)
    if named:
        molt_dev_gates.run_selected_gates(gates, runtime, [], host_limit=lambda: 2)
        # The failed test reran alone, then the cancelled Cargo gate reran.
        assert launched == ["cargo", "pytest", "isolate", "cargo"]
        assert set(runtime.passed) == set(gates)
    else:
        with pytest.raises(GateFailure) as caught:
            molt_dev_gates.run_selected_gates(gates, runtime, [], host_limit=lambda: 2)
        assert caught.value.stop_cleanup_only and not caught.value.clean_closure
        # Without named tests the gate would rerun whole: refused.
        assert launched == ["cargo", "pytest"]


@pytest.mark.parametrize("isolated_rc", [0, 1])
@pytest.mark.parametrize("keep_going", [False, True])
def test_a_failed_test_reruns_alone_then_the_tests_its_stop_left(
    drv: ModuleType, tmp_path: Path, isolated_rc: int, keep_going: bool
) -> None:
    # 2026-11-14: one flaky test cost a 449.8 s whole-gate retry, and a flake
    # in the gates a stop had cancelled failed a lane after 905 s. A failed
    # test reruns alone, in any round; a second failure is the candidate's.
    a1, a2, a3 = (f"tests/test_gate_1.py::test_{name}" for name in "abc")
    b1, b2 = (f"tests/test_gate_2.py::test_{name}" for name in "ab")
    runs: list[tuple[str, str, tuple[str, ...]]] = []

    def run_captured_gate(
        command: Sequence[str],
        repo: Path,
        environment: object,
        cancelled: object,
        streams: tuple[Path, Path] | None = None,
    ) -> molt_dev_gates.GateOutcome:
        assert streams is not None
        for path in streams:
            path.open("x").close()
        gate = next(part for part in command if str(part).startswith("tests/"))
        report = Path(_option_value(command, "--junitxml="))
        selected = _option_value(command, "--molt-run-nodes=")
        skipped = _option_value(command, "--molt-skip-nodes=")
        listed = tuple(
            json.loads(Path(selected or skipped).read_text(encoding="utf-8"))
            if selected or skipped
            else ()
        )
        kind = "isolate" if selected else "continue" if skipped else "first"
        runs.append((gate, kind, listed))
        if kind == "isolate":
            assert command[command.index("-n") + 1] == "0" or "-n0" in command
            _junit_report(
                report,
                {node: "failed" if isolated_rc else "passed" for node in listed},
            )
            return _gate_outcome(isolated_rc, "", "", None)
        if gate == "tests/test_gate_1.py":
            if kind == "first":
                # xdist's --maxfail stop: exit 2, test_c never ran.
                _junit_report(report, {a1: "passed", a2: "failed"})
                return _gate_outcome(2, "", "", None)
            assert set(listed) == {a1, a2}
            _junit_report(report, {a3: "passed"})
            return _gate_outcome(0, "", "", None)
        if kind == "first" and not any(run[0] == gate for run in runs[:-1]):
            # --maxfail=1 with exit 1: tests may remain, so a continuation runs.
            _junit_report(report, {b1: "passed", b2: "failed"})
            return _gate_outcome(1, "", "", None)
        if kind == "continue":
            assert set(listed) == {b1, b2}
            _junit_report(report, {})
            return _gate_outcome(0, "", "", None)
        raise AssertionError(f"unexpected run of {gate}: {kind}")

    class Progress:
        def emit(self, event: str, **details: object) -> None:
            pass

    said: list[str] = []
    runtime = molt_dev_gates.GateRuntime(
        repo=tmp_path,
        environments={
            ("python",): GateEnvironment(ProcessEnvironment(os.environ), None, False)
        },
        cargo_outputs={},
        capacity_requirements={},
        progress=Progress(),
        check_source=lambda: None,
        source_changes=lambda: (),
        source_identity=lambda: {"commit": "0" * 40, "tree": "1" * 40},
        policy_text="",
        executor_max_workers=None,
        resource_limits={},
        toolchains={},
        receipt_path=tmp_path / "receipt.json",
        output_dir=tmp_path / "receipt.d" / "run",
        run_captured_gate=run_captured_gate,
        observe_capacity=lambda *args, **kwargs: (),
        say=said.append,
        ok=lambda message: None,
    )
    gates = [
        SelectedGate(
            command=(
                "python",
                "-m",
                "pytest",
                "-q",
                "--maxfail=1",
                f"tests/test_gate_{index}.py",
            ),
            toolchains=("python",),
            pytest=True,
        )
        for index in (1, 2)
    ]
    if isolated_rc:
        with pytest.raises(CandidateFailure if keep_going else GateFailure) as exc:
            molt_dev_gates.run_selected_gates(
                gates, runtime, [], host_limit=lambda: 1, keep_going=keep_going
            )
        if keep_going:
            assert str(exc.value).startswith("2 gate(s) failed:")
            assert runs == [
                ("tests/test_gate_1.py", "first", ()),
                ("tests/test_gate_1.py", "isolate", (a2,)),
                ("tests/test_gate_2.py", "first", ()),
                ("tests/test_gate_2.py", "isolate", (b2,)),
            ]
            return
        assert any("first attempt" in note for note in exc.value.__notes__)
        # The failed test reran once, alone; the gate never reran whole.
        assert runs == [
            ("tests/test_gate_1.py", "first", ()),
            ("tests/test_gate_1.py", "isolate", (a2,)),
        ]
        assert not molt_dev_gates.recorded_flaky_tests(runtime.output_dir)
        return
    molt_dev_gates.run_selected_gates(
        gates, runtime, [], host_limit=lambda: 1, keep_going=keep_going
    )
    assert runs == [
        ("tests/test_gate_1.py", "first", ()),
        ("tests/test_gate_1.py", "isolate", (a2,)),
        ("tests/test_gate_1.py", "continue", (a1, a2)),
        # The stop cancelled gate 2; its own flake reruns alone too.
        ("tests/test_gate_2.py", "first", ()),
        ("tests/test_gate_2.py", "isolate", (b2,)),
        ("tests/test_gate_2.py", "continue", (b1, b2)),
    ]
    assert runtime.passed == gates
    assert molt_dev_gates.recorded_flaky_tests(runtime.output_dir) == {a2, b2}
    # The receipt reads the last passing run's log, never the failed one's.
    for gate in gates:
        log = runtime.passed_logs[molt_dev_gates.display(gate.command)]
        assert ".isolation" in str(log)


def test_gate_block_keeps_every_stream_and_shows_a_failure_briefly(
    drv, tmp_path, capsys
):
    # A failure must say why, and a passing gate must cost the caller nothing:
    # every stream is kept beside the receipt, which names it, and the
    # terminal gets the failed gate's bounded tail and the file's path.

    huge = "x" * 34_000
    streams = {
        ("gate", "1"): _gate_outcome(0, "chatty\n" * 1000, "", None),
        ("gate", "2"): _gate_outcome(
            1, "", f"{huge}\nruff format failed: timed out after 60 s\n", None
        ),
    }

    class Progress:
        def emit(self, event, **details):
            pass

    receipt = tmp_path / "receipt.json"
    runtime = molt_dev_gates.GateRuntime(
        repo=tmp_path,
        environments={
            ("python",): GateEnvironment(ProcessEnvironment(os.environ), None, False)
        },
        cargo_outputs={},
        capacity_requirements={},
        progress=Progress(),
        check_source=lambda: None,
        source_changes=lambda: (),
        source_identity=lambda: {"commit": "0" * 40, "tree": "1" * 40},
        policy_text="",
        executor_max_workers=None,
        resource_limits={},
        toolchains={},
        receipt_path=receipt,
        output_dir=tmp_path / "receipt.d" / "run",
        run_captured_gate=_writing_gate(streams),
        observe_capacity=lambda *args, **kwargs: (),
        say=lambda message: None,
        ok=lambda message: None,
    )
    gates = [
        SelectedGate(
            command=("gate", str(index)), toolchains=("python",), concurrent=True
        )
        for index in (1, 2)
    ]
    with pytest.raises(GateFailure, match=r"gate failed \(exit 1\)"):
        molt_dev_gates.run_selected_gates(gates, runtime, [], host_limit=lambda: 1)

    records = json.loads(receipt.read_text(encoding="utf-8"))["commands"]
    kept = {
        tuple(r["argv"]): (Path(r["stdout_path"]), Path(r["stderr_path"]))
        for r in records
    }
    for command, outcome in streams.items():
        stdout, stderr = kept[command]
        assert stdout.read_text(encoding="utf-8") == outcome.stdout
        assert stderr.read_text(encoding="utf-8") == outcome.stderr
    shown = capsys.readouterr().err
    assert f"full stderr: {kept[('gate', '2')][1]}" in shown
    assert "ruff format failed: timed out after 60 s" in shown
    assert "... (34000 chars)" in shown and huge not in shown
    assert "chatty" not in shown and len(shown) < 4096


def _gate_runtime_fixture(molt_dev_gates, tmp_path, outcomes, *, output_dir):
    class Progress:
        def emit(self, event, **details):
            pass

    return molt_dev_gates.GateRuntime(
        repo=tmp_path,
        environments={
            ("python",): GateEnvironment(ProcessEnvironment(os.environ), None, False)
        },
        cargo_outputs={},
        capacity_requirements={},
        progress=Progress(),
        check_source=lambda: None,
        source_changes=lambda: (),
        source_identity=lambda: {"commit": "0" * 40, "tree": "1" * 40},
        policy_text="",
        executor_max_workers=None,
        resource_limits={},
        toolchains={},
        receipt_path=tmp_path / "receipt.json",
        output_dir=output_dir,
        run_captured_gate=_writing_gate(outcomes),
        observe_capacity=lambda *args, **kwargs: (),
        say=lambda message: None,
        ok=lambda message: None,
    )


def test_farm_gate_retires_only_after_its_last_reader(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Exercise the nested slot and target paths that lost admission in 72ec9c1b."""
    from dataclasses import replace
    from molt.disk_capacity import (
        require_build_capacity,
        DiskCapacityError,
        minimum_headroom_bytes,
    )
    from molt.storage_settings import HOST_STORAGE

    slot = tmp_path.resolve() / "slot"
    run = slot / "run"
    run.mkdir(parents=True)
    monkeypatch.setattr(Path, "is_mount", lambda path: path == slot)
    tools = ("cargo",)
    environment = GateEnvironment(
        ProcessEnvironment(
            {
                "MOLT_EXT_ROOT": str(tmp_path),
                "MOLT_RUN_WORKSPACE": str(run),
                "CARGO_TARGET_DIR": str(run / "cargo"),
            }
        ),
        None,
        False,
    )
    producer, private, reader, final = [
        SelectedGate(("cargo", name), tools, rules=(rule,))
        for name, rule in (
            ("build", "pair"),
            ("check", "other"),
            ("verify", "pair"),
            ("last", "last"),
        )
    ]
    outputs: list[Path] = []

    def execute(
        argv: str | tuple[str, ...],
        repo: Path,
        context: GateEnvironment,
        cancelled: Callable[[], bool],
        streams: tuple[Path, Path] | None,
    ) -> molt_dev_gates.GateOutcome:
        env = context.environment
        target = Path(env["CARGO_TARGET_DIR"])
        assert target.is_relative_to(run) and target != run / "cargo"
        assert env["MOLT_DIFF_CARGO_TARGET_DIR"] == str(target)
        target.mkdir(exist_ok=True)
        artifact = target / "artifact"
        if argv == producer.command:
            growth = 9_129_959_424
            required = growth + HOST_STORAGE.declared_write_reserve.bytes

            def free(path: Path) -> int:
                return required if path == target else minimum_headroom_bytes({})

            receipt = require_build_capacity([target], env=env, measure_free_bytes=free)
            assert {p.required_bytes for p in receipt.probes} == {
                required,
                minimum_headroom_bytes({}),
            }
            with pytest.raises(DiskCapacityError) as error:
                require_build_capacity(
                    [target],
                    env=env,
                    measure_free_bytes=lambda path: free(path) - int(path == target),
                )
            assert error.value.shortfall() is None
            artifact.write_bytes(b"producer")
        elif argv == private.command:
            assert not artifact.exists() and outputs[0].exists()
            artifact.write_bytes(b"private")
        elif argv == reader.command:
            assert artifact.read_bytes() == b"producer" and not outputs[1].exists()
        else:
            assert not any(path.exists() for path in outputs)
        outputs.append(artifact)
        return _gate_outcome(0, "", "")

    runtime = replace(
        _gate_runtime_fixture(molt_dev_gates, tmp_path, {}, output_dir=tmp_path),
        environments={tools: environment},
        observations={
            producer: molt_dev_gates.GateObservation(1024, None, 9_129_959_424)
        },
        run_captured_gate=execute,
    )
    molt_dev_gates.run_selected_gates(
        [producer, private, reader, final], runtime, [], host_limit=lambda: 1
    )
    assert len(outputs) == 4 and not any(run.iterdir())


def test_a_cheap_failing_gate_runs_first_and_stops_the_expensive_ones(
    tmp_path: Path,
) -> None:
    """On 2026-12-06 a landing paid 2,074 s of changed-crate tests and 334 s
    of Clippy while a 5.8 s pytest gate failed: gates start cheapest first,
    by the durations the evidence store's receipts recorded."""
    from dataclasses import replace

    def gate(name: str, rule: str, *extra: str) -> SelectedGate:
        return SelectedGate(
            ("python", "-m", "pytest", f"tests/{name}.py", *extra),
            ("python",),
            pytest=True,
            rules=(rule,),
        )

    def recorded(name: str, *extra: str, seconds: float) -> dict[str, object]:
        return {
            "argv": ["python", "-m", "pytest", f"tests/{name}.py", *extra],
            "status": "success",
            "duration_seconds": seconds,
        }

    # Commit ids differ between landings.
    crate_tests = gate("crate_tests", "a", "--base", "d" * 40)
    clippy = gate("clippy", "b")
    op_kinds = gate("op_kinds", "c")
    # The same rule keeps its declared order whatever the costs.
    consumer = gate("consumer", "a")
    (tmp_path / "earlier.gates.heavy.json").write_text(
        json.dumps(
            {
                "commands": [
                    recorded("crate_tests", "--base", "c" * 40, seconds=2074.0),
                    recorded("clippy", seconds=334.0),
                    recorded("op_kinds", seconds=5.8),
                    recorded("consumer", seconds=0.1),
                ]
            }
        ),
        encoding="utf-8",
    )
    history = molt_dev_gates.recorded_gate_history(
        tmp_path.glob("*.heavy.json")
    ).seconds

    # A build that failed by itself is a demand. A killed run is not: the
    # second record is the receipt of 2026-12-23 in every field history reads.
    def failed(
        name: str, scope: str, code: int, *, timed_out: bool = False
    ) -> dict[str, object]:
        return {
            "argv": ["python", f"tools/{name}.py"],
            "status": "failure",
            "failure_scope": scope,
            "returncode": code,
            "peak_rss_bytes": 75_538_456_576,
            "build_growth_bytes": 7_396_851_712,
            "guard_outcome": {
                "descendants_closed": True,
                "memory_violation": None,
                "timed_out": timed_out,
            },
        }

    (tmp_path / "stops.gates.heavy.json").write_text(
        json.dumps(
            {
                "commands": [
                    failed("grew", "partition", 1),
                    failed("ran_away", "global", 137),
                    failed("looped", "partition", 124, timed_out=True),
                ]
            }
        ),
        encoding="utf-8",
    )
    demands = molt_dev_gates.recorded_gate_history(
        tmp_path.glob("stops.*.heavy.json")
    ).resources
    assert [key.rsplit("/", 1)[-1] for key, _ in demands] == ["grew.py"]

    # The total of a five-job differential is no floor for one job: the gate
    # must still shrink on a host with less free memory.
    from tools.molt_dev_policy import LandingMode, changed_differential_gate

    several = changed_differential_gate(
        [f"tests/differential/basic/p{n}.py" for n in range(5)],
        LandingMode.PRESUBMIT,
    )
    (tmp_path / "shared.gates.heavy.json").write_text(
        json.dumps(
            {
                "commands": [
                    {
                        "argv": list(several.argv),
                        "status": "success",
                        "differential_jobs": 5,
                        "peak_rss_bytes": 45 << 30,
                    }
                ]
            }
        ),
        encoding="utf-8",
    )
    (shared,) = molt_dev_gates.recorded_gate_history(
        tmp_path.glob("shared.*.heavy.json")
    ).resources.values()
    assert shared.peak_bytes == 9 << 30
    demand = molt_dev_gates._gate_work_demand(
        several, tmp_path, 5, shared, starvation_read=True
    )
    assert demand.memory_for(1) == molt_dev_gates.NATIVE_SHARD_BYTES
    declared = list(enumerate((crate_tests, clippy, consumer, op_kinds), start=1))
    assert [
        g
        for _ordinal, g in molt_dev_gates.cost_order(
            declared,
            lambda g: history.get(molt_dev_gates.gate_cost_key(g.command), 0.0),
        )
    ] == [op_kinds, clippy, crate_tests, consumer]

    launched: list[str] = []
    said: list[str] = []

    def run(command, repo, environment, cancelled, streams=None):  # noqa: ANN001, ANN202
        name = next(word for word in command if word.startswith("tests/"))
        launched.append(name)
        return _gate_outcome(1 if name == "tests/op_kinds.py" else 0, "", "")

    runtime = replace(
        _gate_runtime_fixture(
            molt_dev_gates, tmp_path, {}, output_dir=tmp_path / "logs"
        ),
        run_captured_gate=run,
        say=said.append,
    )
    with pytest.raises(GateFailure):
        molt_dev_gates.run_selected_gates(
            [crate_tests, clippy, op_kinds], runtime, [], host_limit=lambda: 1
        )
    # Only the cheap gate ran (and its one alone retry); no expensive gate started.
    assert set(launched) == {"tests/op_kinds.py"}
    (line,) = [
        message for message in said if "not run after the first failure" in message
    ]
    assert "tests/crate_tests.py" in line and "tests/clippy.py" in line


def test_a_farm_landing_is_sent_cheapest_first_from_collected_receipts(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """HF-1092: the farm keeps no run history, so rollup 9f5b5cb3 ran 48
    gates in declared order and a 7.5 s failing gate ran 47th."""
    from molt import dx
    from tools import trunk_landing, trunk_loop
    from tools.proof_plan import CargoTargetAccess

    def gate(name: str) -> SelectedGate:
        return SelectedGate(
            ("python", "-m", "pytest", f"tests/{name}.py"),
            ("python",),
            pytest=True,
            rules=(name,),
            cargo_target_access=CargoTargetAccess.NONE,
        )

    run = tmp_path / "evidence/trunk-loop" / ("e" * 40) / "molt-gate/landing/r1"
    run.mkdir(parents=True)
    (run / "proof.heavy.json").write_text(
        json.dumps(
            {
                "commands": [
                    {
                        "argv": ["python", "-m", "pytest", f"tests/{name}.py"],
                        "status": "success",
                        "duration_seconds": seconds,
                    }
                    for name, seconds in (("slow", 418.2), ("fast", 7.5))
                ]
            }
        ),
        encoding="utf-8",
    )
    monkeypatch.setattr(trunk_landing, "place_run", lambda *_, **__: ("molt-gate", {}))
    monkeypatch.setattr(dx, "artifact_root", lambda _repo: tmp_path)
    monkeypatch.setattr(trunk_loop, "checked", lambda *_a, **_k: "2" * 40)
    sent: list[list[str]] = []

    def start(_args, *, landing, repo):  # noqa: ANN001, ANN202
        sent.append([record["command"][-1] for record in landing["gates"]])
        raise RuntimeError("stop after the request")

    monkeypatch.setattr(trunk_loop, "start", start)
    with pytest.raises(DriverError, match="stop after the request"):
        trunk_landing.run_remote(
            tmp_path,
            "1" * 40,
            [gate("slow"), gate("fast")],
            config=GateConfig.load(REPO_ROOT / "tools" / "proof_plan.toml"),
            purpose=trunk_landing.FarmPurpose.LANDING,
        )
    assert sent == [["tests/fast.py", "tests/slow.py"]]


@pytest.mark.parametrize("parallel", [False, True])
@pytest.mark.parametrize("defect", ["closure", "infrastructure", "cargo"])
@pytest.mark.parametrize(
    "reason",
    [
        molt_dev_gates.CancelReason.PRECHECK_BUDGET,
        molt_dev_gates.CancelReason.UPSTREAM_ADVANCED,
    ],
)
@pytest.mark.usefixtures("ample_host_memory")
def test_owner_cancellation_preserves_the_reason_and_unresolved_guard(
    tmp_path: Path,
    parallel: bool,
    defect: str,
    reason: molt_dev_gates.CancelReason,
) -> None:
    from dataclasses import replace

    from tools.memory_guard_core.cargo_quarantine import CargoIncrementalQuarantineMove
    from tools.proof_plan import CargoTargetAccess

    requested = False
    launched = []
    # A successfully moved profile does not make the interruption inventory
    # complete. Both serial and executor paths must retain this refusal.
    quarantine = replace(
        _DEFERRED_CARGO_RECOVERY,
        ownership_status="quarantined",
        errors=(),
        moved_paths=(
            CargoIncrementalQuarantineMove(
                original_path=str(tmp_path / "incremental"),
                quarantined_path=str(tmp_path / "quarantined" / "incremental"),
            ),
        ),
    )

    def run(command, repo, environment, cancelled, streams=None):
        nonlocal requested
        requested = True  # The owner cancels after the gate launched.
        launched.append(command)
        return _gate_outcome(
            137,
            "",
            "",
            cancelled=True,
            descendants_closed=defect != "closure",
            infrastructure_failure=_INDETERMINATE_CUSTODY
            if defect == "infrastructure"
            else None,
            cargo_incremental_quarantine=quarantine if defect == "cargo" else None,
        )

    runtime = replace(
        _gate_runtime_fixture(
            molt_dev_gates, tmp_path, {}, output_dir=tmp_path / "logs"
        ),
        cancelled=lambda: requested,
        cancel_reason=reason,
        run_captured_gate=run,
    )
    toolchains = ("python", "cargo") if defect == "cargo" else ("python",)
    runtime = replace(
        runtime, environments={toolchains: runtime.environments[("python",)]}
    )
    gates = [
        SelectedGate(
            ("python", "-m", "pytest", f"test_{n}.py"),
            toolchains,
            pytest=True,
            cargo_target_access=(
                CargoTargetAccess.SHARED
                if defect == "cargo"
                else CargoTargetAccess.NONE
            ),
        )
        for n in range(2 if parallel else 1)
    ]
    with pytest.raises(molt_dev_gates.GateCancellation) as caught:
        molt_dev_gates.run_selected_gates(gates, runtime, [], host_limit=lambda: 2)
    assert caught.value.reason is reason
    assert reason.value in str(caught.value)
    assert caught.value.unresolved
    for item in caught.value.unresolved:
        declared = tuple(shlex.split(item.partition(":")[0]))
        assert any(tuple(command[: len(declared)]) == declared for command in launched)
        assert item in str(caught.value)
    if defect == "cargo":
        assert "Cargo quarantine ownership or recovery is unresolved" in str(
            caught.value
        )
    assert runtime.passed == []


@pytest.mark.usefixtures("ample_host_memory")
def test_gate_adapter_preserves_real_outcomes_after_shared_cancellation(
    tmp_path, monkeypatch
):
    from dataclasses import replace
    import threading

    # Use the real executor, with all four runners admitted before one fails.
    # Observe its actual shared event so no sleep/order guess supplies the race.
    entered = threading.Barrier(4)
    events = {}
    execute = molt_dev_gates.proof_executor.execute_commands

    def observe_executor(*args, **kwargs):
        run = kwargs["_run_command"]

        def observe(plan, command, cancel, allocation):
            events[command.gate.command] = cancel
            return run(plan, command, cancel, allocation)

        kwargs["_run_command"] = observe
        return execute(*args, **kwargs)

    monkeypatch.setattr(
        molt_dev_gates.proof_executor, "execute_commands", observe_executor
    )
    outcomes = {
        ("race", "1"): _gate_outcome(7, "independent seven\n", ""),
        ("race", "2"): _gate_outcome(6, "trigger six\n", ""),
        ("race", "3"): _gate_outcome(137, "", "closed cancellation\n", cancelled=True),
        ("race", "4"): _gate_outcome(0, "completed successfully\n", ""),
    }

    def run(command, repo, environment, cancelled, streams=None):
        entered.wait(timeout=_CALLBACK_BOUND_S)
        if command != ("race", "2"):
            assert events[command].wait(timeout=_CALLBACK_BOUND_S), (
                "executor did not cancel siblings"
            )
            assert cancelled()
        outcome = outcomes[command]
        if streams is not None:
            streams[0].write_text(outcome.stdout, encoding="utf-8")
            streams[1].write_text(outcome.stderr, encoding="utf-8")
        return outcome

    runtime = replace(
        _gate_runtime_fixture(
            molt_dev_gates, tmp_path, {}, output_dir=tmp_path / "gate-output"
        ),
        run_captured_gate=run,
    )
    gates = [
        SelectedGate(command=command, toolchains=("python",), concurrent=True)
        for command in outcomes
    ]
    with pytest.raises(GateFailure, match=r"gate failed \(exit 6\)"):
        molt_dev_gates.run_selected_gates(gates, runtime, [], host_limit=lambda: 4)
    receipt = json.loads((tmp_path / "receipt.json").read_text(encoding="utf-8"))
    assert receipt["execution"]["failure_trigger"] == {
        "command_id": "local.always.2",
        "failure_scope": "partition",
        "reason": "exit 6",
    }
    assert [row["status"] for row in receipt["commands"]] == [
        "failure",
        "failure",
        "cancelled",
        "success",
    ]
    assert [row["returncode"] for row in receipt["commands"]] == [7, 6, 137, 0]
    assert [row["guard_outcome"]["cancelled"] for row in receipt["commands"]] == [
        False,
        False,
        True,
        False,
    ]
    assert all(
        row["guard_outcome"]["descendants_closed"] is True
        for row in receipt["commands"]
    )
    for row in receipt["commands"]:
        expected = outcomes[tuple(row["argv"])]
        assert Path(row["stdout_path"]).read_text(encoding="utf-8") == expected.stdout
        assert Path(row["stderr_path"]).read_text(encoding="utf-8") == expected.stderr
    assert outcomes[("race", "1")].guard_result.cancelled is False
    assert outcomes[("race", "2")].guard_result.cancelled is False


# Receipt e6bd27dc9f (HF-605): the trigger failed at partition scope with exit
# 1, and the executor's cancellation killed a sibling (guard 137, child -9)
# whose guard then reported deferred Cargo recovery or indeterminate custody.
_DEFERRED_CARGO_RECOVERY = memory_guard.CargoIncrementalQuarantine(
    reason="signal_exit",
    recorded_at="2026-10-30T11:40:33Z",
    target_dir="/fixture/target/sessions/devtool",
    quarantine_dir=None,
    command=("synthetic-gate",),
    cwd="/fixture/sandbox",
    errors=(
        "ValueError: no birth-custodied rustc incremental observations; "
        "recovery deferred",
    ),
    ownership_status="deferred",
    interruption_inventory_complete=False,
    interruption_inventory_error=(
        "interruption inventory unavailable after owner_cancellation"
    ),
)
_INDETERMINATE_CUSTODY = memory_guard.GuardInfrastructureFailure(
    "temporary_artifact_custody",
    (
        "guarded descendant closure remained indeterminate",
        "temporary artifact terminal state is 'indeterminate'",
    ),
)


def _observe_gate_cancellation(monkeypatch) -> dict:
    """Each gate's cancellation event from the real executor, so a fixture
    waits on the actual shared event instead of guessing an order."""
    events: dict = {}
    execute = molt_dev_gates.proof_executor.execute_commands

    def observe_executor(*args, **kwargs):
        run = kwargs["_run_command"]

        def observe(plan, command, cancel, allocation):
            events[command.gate.command] = cancel
            return run(plan, command, cancel, allocation)

        kwargs["_run_command"] = observe
        return execute(*args, **kwargs)

    monkeypatch.setattr(
        molt_dev_gates.proof_executor, "execute_commands", observe_executor
    )
    return events


def _run_block_beside_cancelled_sibling(
    events: dict, root: Path, *, trigger: str, cleanup: str, access: str
) -> None:
    """Run two pytest gates through the real executor: the first ends with
    ``trigger``, and the executor's cancellation ends the second, whose guard
    reports ``cleanup``. The block always raises; its receipt is
    ``root / "receipt.heavy.json"``."""
    from dataclasses import replace
    import threading

    from tools.proof_plan import CargoTargetAccess

    root.mkdir(parents=True, exist_ok=True)
    entered = threading.Barrier(2)
    first = (
        _gate_outcome(1, "1 failed\n", "")
        if trigger == "candidate"
        else _gate_outcome(
            125,
            "",
            "guard custody refused\n",
            child_returncode=125,
            infrastructure_failure=_INDETERMINATE_CUSTODY,
        )
    )
    sibling = _gate_outcome(
        137,
        "",
        "cancelled\n",
        cancelled=True,
        child_returncode=-9,
        descendants_closed=cleanup != "custody",
        infrastructure_failure=(
            _INDETERMINATE_CUSTODY if cleanup == "custody" else None
        ),
        cargo_incremental_quarantine=(
            _DEFERRED_CARGO_RECOVERY if cleanup == "cargo" else None
        ),
    )
    outcomes = {("pytest", "first"): first, ("pytest", "sibling"): sibling}

    concurrent_run: set[tuple[str, ...]] = set()

    def run(command, repo, environment, cancelled, streams=None):
        command = _without_report_options(command)
        assert command[-2] == "-n" and int(command[-1]) > 0
        command = command[:-2]
        # The two gates meet only in the first, concurrent block; a retry runs
        # each alone.
        if command not in concurrent_run:
            concurrent_run.add(command)
            entered.wait(timeout=_HANG_BOUND_S)
        if command == ("pytest", "sibling"):
            assert events[command].wait(timeout=_HANG_BOUND_S), (
                "executor did not cancel"
            )
            assert cancelled()
        outcome = outcomes[command]
        if streams is not None:
            streams[0].write_text(outcome.stdout, encoding="utf-8")
            streams[1].write_text(outcome.stderr, encoding="utf-8")
        return outcome

    fixture = _gate_runtime_fixture(
        molt_dev_gates, root, {}, output_dir=root / "gate-output"
    )
    runtime = replace(
        fixture,
        environments={
            **fixture.environments,
            ("cargo", "python"): fixture.environments[("python",)],
        },
        run_captured_gate=run,
    )
    gates = [
        SelectedGate(command=("pytest", "first"), toolchains=("python",), pytest=True),
        SelectedGate(
            command=("pytest", "sibling"),
            toolchains=("cargo", "python"),
            pytest=True,
            cargo_target_access=CargoTargetAccess(access),
        ),
    ]
    molt_dev_gates.run_selected_gates(gates, runtime, [], host_limit=lambda: 2)
    pytest.fail("a block with a failed gate returned")


@pytest.mark.parametrize(
    ("cleanup", "access", "evidence"),
    [
        ("cargo", "none", None),
        ("cargo", "shared", "Cargo quarantine ownership or recovery is unresolved"),
        ("custody", "none", "guard infrastructure or ownership failure"),
    ],
)
@pytest.mark.usefixtures("ample_host_memory")
def test_cancelled_sibling_leaves_the_candidate_failure_to_the_queue(
    tmp_path, monkeypatch, cleanup, access, evidence
):
    events = _observe_gate_cancellation(monkeypatch)
    with pytest.raises(GateFailure, match=r"gate failed \(exit 1\)"):
        _run_block_beside_cancelled_sibling(
            events, tmp_path, trigger="candidate", cleanup=cleanup, access=access
        )
    receipt = json.loads((tmp_path / "receipt.heavy.json").read_text("utf-8"))
    assert receipt["execution"]["failure_trigger"] == {
        "command_id": "local.gate.1",
        "failure_scope": "partition",
        "reason": "exit 1",
    }
    first, sibling = receipt["commands"]
    assert (first["status"], first["returncode"]) == ("failure", 1)
    # The executor stopped the sibling; it never reached a verdict of its own.
    assert sibling["status"] == "cancelled"
    assert sibling["failure_scope"] == "none"
    assert sibling["failure_reason"] == "executor cancellation"
    assert sibling["returncode"] == 137
    assert sibling["guard_outcome"]["child_returncode"] == -9
    # The guard's closure verdict stays evidence. A gate without Cargo target
    # access makes no claim on the shared target's recovery.
    assert sibling["cancellation_cleanup"] == evidence
    quarantine = sibling["guard_outcome"]["cargo_incremental_quarantine"]
    assert (quarantine or {}).get("ownership_status") == (
        "deferred" if cleanup == "cargo" else None
    )


@pytest.mark.usefixtures("ample_host_memory")
def test_global_failure_without_a_candidate_trigger_stops_the_block(
    tmp_path, monkeypatch
):
    events = _observe_gate_cancellation(monkeypatch)
    with pytest.raises(DriverError, match="gate block stopped") as caught:
        _run_block_beside_cancelled_sibling(
            events,
            tmp_path,
            trigger="infrastructure",
            cleanup="cargo",
            access="shared",
        )
    assert not isinstance(caught.value, CandidateFailure)
    receipt = json.loads((tmp_path / "receipt.heavy.json").read_text("utf-8"))
    assert receipt["execution"]["failure_trigger"] == {
        "command_id": "local.gate.1",
        "failure_scope": "global",
        "reason": "guard infrastructure or ownership failure",
    }
    assert [row["status"] for row in receipt["commands"]] == ["failure", "cancelled"]


@pytest.mark.parametrize("trigger", ["candidate", "infrastructure"])
@pytest.mark.usefixtures("ample_host_memory")
def test_queue_bisects_a_candidate_failure_beside_a_cancelled_sibling(
    drv, origin_and_clone, tmp_path, monkeypatch, trigger
):
    from tools import molt_dev_queue as queue

    _, work = origin_and_clone
    _counting_policy(work, tmp_path / "gate-runs.txt")
    heads = [
        _lane(work, "a", {"a.py": "a = 1\n"}),
        _lane(work, "b", {"b.py": "b = 1\n"}),
    ]
    paths, requests = _enqueue(drv, work, *heads)
    blocks: list[Path] = []
    events = _observe_gate_cancellation(monkeypatch)

    def integrate(_args):
        blocks.append(tmp_path / "blocks" / str(len(blocks)))
        _run_block_beside_cancelled_sibling(
            events, blocks[-1], trigger=trigger, cleanup="cargo", access="shared"
        )

    monkeypatch.setattr(drv, "cmd_integrate", integrate)
    if trigger == "candidate":
        assert _run_queue(drv, work) == EXIT_OK
        # [a b] fails and bisects; [a] and [b] then fail alone.
        assert len(blocks) == 3
        assert _statuses(paths, requests) == ["failed", "failed"]
        assert (
            "gate failed (exit 1)" in queue.read_result(paths, requests[0].id)["detail"]
        )
    else:
        # No gate failed for its own reason: the runner stops, blames no lane
        # and leaves the batch pending for an operator.
        with pytest.raises(DriverError, match="gate block stopped") as caught:
            _run_queue(drv, work)
        assert not isinstance(caught.value, CandidateFailure)
        assert len(blocks) == 1
        assert [request.id for request in queue.pending(paths)] == [
            request.id for request in requests
        ]


def test_queue_records_a_closed_farm_refusal_and_serves_the_next_batch(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from tools import molt_dev_queue as queue

    _, work = origin_and_clone
    _counting_policy(work, tmp_path / "gate-runs.txt")
    heads = [
        _lane(work, name, {f"{name}.py": f"{name} = 1\n"}) for name in ("a", "b", "c")
    ]
    paths, requests = _enqueue(drv, work, *heads)
    queue._write_plan(paths, [[r.id for r in requests[:2]], [requests[2].id]])
    attempts = []

    def integrate(_args: argparse.Namespace) -> None:
        attempts.append(len(queue.pending(paths)))
        if len(attempts) == 1:
            raise GateStopped("remote landing published no receipt: disk admission")
        raise CandidateFailure("later candidate was tested")

    monkeypatch.setattr(drv, "cmd_integrate", integrate)
    assert _run_queue(drv, work) == EXIT_OK
    assert attempts == [3, 1]
    assert _statuses(paths, requests) == ["stopped", "stopped", "failed"]
    assert not queue.pending(paths)
    assert "disk admission" in queue.read_result(paths, requests[0].id)["detail"]


@pytest.mark.parametrize(
    "defect",
    [
        "missing",
        "wrong-type",
        "unclosed",
        "infrastructure",
        "invalid-cancel",
        "cancelled-success",
    ],
)
@pytest.mark.parametrize("concurrent", [True, False], ids=["executor", "serial"])
def test_gate_adapter_refuses_unsafe_or_missing_guard_outcomes(
    tmp_path, defect, concurrent
):
    from dataclasses import replace

    progress = []

    class Progress:
        def emit(self, event, **details):
            progress.append((event, details))

    if defect == "missing":
        outcome = None
    elif defect == "wrong-type":
        outcome = molt_dev_gates.GateOutcome(
            subprocess.CompletedProcess(["synthetic-gate"], 7, "", "")
        )
    elif defect == "unclosed":
        outcome = _gate_outcome(137, "", "", cancelled=True, descendants_closed=False)
    elif defect == "infrastructure":
        outcome = _gate_outcome(
            137,
            "",
            "",
            cancelled=True,
            infrastructure_failure=memory_guard.GuardInfrastructureFailure(
                "temporary_artifact_custody", ("independent custody refusal",)
            ),
        )
    else:
        outcome = _gate_outcome(
            0 if defect == "cancelled-success" else 7, "", "", cancelled=True
        )

    def run(command, repo, environment, cancelled, streams=None):
        assert command == ("gate", "1"), "unsafe outcome scheduled pending gate"
        # Keep the stream writer from dereferencing the deliberately malformed
        # outcome: the production adapter must own its boundary refusal.
        if streams is not None:
            streams[0].write_text("", encoding="utf-8")
            streams[1].write_text("", encoding="utf-8")
        return outcome

    runtime = replace(
        _gate_runtime_fixture(
            molt_dev_gates, tmp_path, {}, output_dir=tmp_path / "gate-output"
        ),
        run_captured_gate=run,
        progress=Progress(),
    )
    gates = [
        SelectedGate(
            command=("gate", "1"), toolchains=("python",), concurrent=concurrent
        )
    ]
    if concurrent:
        # A single concurrent gate takes the serial path. Two selected gates
        # enter the executor; host=1 keeps the second pending after refusal.
        gates.append(
            SelectedGate(command=("gate", "2"), toolchains=("python",), concurrent=True)
        )
    with pytest.raises(DriverError) as caught:
        molt_dev_gates.run_selected_gates(gates, runtime, [], host_limit=lambda: 1)
    assert not isinstance(caught.value, CandidateFailure)
    if concurrent:
        receipt = json.loads((tmp_path / "receipt.json").read_text(encoding="utf-8"))
        record, skipped = receipt["commands"]
        assert skipped["id"] == "local.always.2" and skipped["status"] == "skipped"
        assert record["status"] == "failure"
        assert record["failure_scope"] == "global"
        assert receipt["execution"]["failure_trigger"]["failure_scope"] == "global"
    else:
        finished = [details for event, details in progress if event == "gate_finished"]
        (record,) = finished
    if defect not in {"missing", "wrong-type"}:
        assert record["status"] == "failure"
        assert record["failure_scope"] == "global"
        guard = record["guard_outcome"]
        assert guard["command"] == ["synthetic-gate"]
        assert guard["cancelled"] is True
        assert guard["descendants_closed"] is (defect != "unclosed")
        assert (
            guard["returncode"]
            == {
                "unclosed": 137,
                "infrastructure": 137,
                "invalid-cancel": 7,
                "cancelled-success": 0,
            }[defect]
        )
        assert guard["infrastructure_failure"] == (
            {
                "phase": "temporary_artifact_custody",
                "details": ["independent custody refusal"],
            }
            if defect == "infrastructure"
            else None
        )


@pytest.mark.parametrize("concurrent", [True, False], ids=["executor", "serial"])
@pytest.mark.parametrize(
    ("declared", "sibling_linker"),
    [(True, True), (False, True), (True, False)],
    ids=["declared-beside-linker", "undeclared", "missing-linker"],
)
def test_gate_adapter_admits_windows_helper_only_from_selected_policy(
    tmp_path, concurrent, declared, sibling_linker
):
    from dataclasses import replace
    from tools import proof_plan, win_job

    image = tmp_path / "MSVC" / "bin" / "vctip.exe"
    image.parent.mkdir(parents=True)
    image.write_bytes(b"")
    if sibling_linker:
        image.with_name("link.exe").write_bytes(b"")
    # Real canonical payload types: no platform switch or classifier mock.
    accounting = win_job.WindowsJobAccounting(1, 0, 1, 4096, 0, 0, 0)
    resources = win_job.WindowsSystemResources(1, 1, 1, 1, 1, 2, 1, 2, 1)
    cleanup = win_job.WindowsJobCleanup(
        before=replace(accounting, active_processes=1),
        after=accounting,
        system_before=resources,
        system_after=resources,
        terminated_remaining_processes=True,
        remaining_processes=((720, str(image)),),
        elapsed_s=0.01,
        initial_process_ids=(720,),
        escalation_process_ids=(),
        natural_exit_wait_s=0.0,
    )
    policy = proof_plan.ToolchainPolicy(
        "rustc",
        {"linker_process_helpers": {"link.exe": ["vctip.exe"]}},
        tmp_path,
    )
    outcomes = {
        ("gate", "1"): _gate_outcome(0, "", "", windows_job_cleanup=cleanup),
        ("gate", "2"): _gate_outcome(0, "", ""),
    }
    progress = []

    class Progress:
        def emit(self, event, **details):
            progress.append((event, details))

    runtime = replace(
        _gate_runtime_fixture(
            molt_dev_gates, tmp_path, outcomes, output_dir=tmp_path / "gate-output"
        ),
        progress=Progress(),
        toolchain_policies=(policy,) if declared else (),
    )
    gates = [
        SelectedGate(
            command=("gate", "1"), toolchains=("python",), concurrent=concurrent
        )
    ]
    if concurrent:
        gates.append(
            SelectedGate(command=("gate", "2"), toolchains=("python",), concurrent=True)
        )
    admitted = declared and sibling_linker
    if admitted:
        molt_dev_gates.run_selected_gates(gates, runtime, [], host_limit=lambda: 1)
    else:
        with pytest.raises(DriverError) as caught:
            molt_dev_gates.run_selected_gates(gates, runtime, [], host_limit=lambda: 1)
        assert not isinstance(caught.value, CandidateFailure)
    if concurrent:
        receipt = json.loads((tmp_path / "receipt.json").read_text(encoding="utf-8"))
        record, following = receipt["commands"]
        assert following["status"] == ("success" if admitted else "skipped")
    else:
        (record,) = [details for event, details in progress if event == "gate_finished"]
    assert record["status"] == ("success" if admitted else "failure")
    assert record["failure_scope"] == ("none" if admitted else "global")
    evidence = record["guard_outcome"]["windows_job_cleanup"]
    assert evidence["completed"] is True
    assert evidence["remaining_processes"] == [{"pid": 720, "image": str(image)}]
    assert evidence["initial_process_ids"] == [720]


@pytest.mark.parametrize("defect", ["missing", "wrong-type", "wrong-argv"])
def test_captured_gate_refuses_missing_or_mismatched_guard_result(
    tmp_path, monkeypatch, defect
):
    from tools import molt_dev_common

    if defect == "missing":
        result = None
    elif defect == "wrong-type":
        result = subprocess.CompletedProcess(["synthetic-gate"], 0, "", "")
    else:
        result = _gate_outcome(
            0, "", "", args=["a-different-request"], launched_argv=["synthetic-gate"]
        ).guard_result
    monkeypatch.setattr(
        harness_memory_guard,
        "guarded_completed_process",
        lambda *args, **kwargs: result,
    )
    with pytest.raises(DriverError) as caught:
        molt_dev_common._run_captured_gate(
            ("synthetic-gate",),
            repo=tmp_path,
            env=ProcessEnvironment(os.environ),
            cancelled=lambda: False,
        )
    assert not isinstance(caught.value, CandidateFailure)


@pytest.mark.parametrize("concurrent", [True, False])
def test_unkept_gate_output_never_changes_the_verdict_or_hides_the_reason(
    drv, tmp_path, capsys, concurrent
):
    # A log that cannot be written must not turn a pass into a runner fault
    # or a failure into silence: the failed gate's streams print whole.

    blocked = tmp_path / "not-a-directory"
    blocked.write_text("", encoding="utf-8")
    outcomes = {
        ("gate", "1"): _gate_outcome(0, "fine\n", "", None),
        ("gate", "2"): _gate_outcome(2, "", "the real reason\n", None),
    }
    runtime = _gate_runtime_fixture(
        molt_dev_gates, tmp_path, outcomes, output_dir=blocked / "run"
    )
    gates = [
        SelectedGate(
            command=("gate", str(index)), toolchains=("python",), concurrent=concurrent
        )
        for index in (1, 2)
    ]
    with pytest.raises(GateFailure, match=r"gate failed \(exit 2\)"):
        molt_dev_gates.run_selected_gates(gates, runtime, [], host_limit=lambda: 2)
    receipt = molt_dev_gates.prerequisite_receipt_path(runtime.receipt_path)
    assert json.loads(receipt.read_text(encoding="utf-8"))["deferred"] == []
    shown = capsys.readouterr().err
    assert "gate output not kept (" in shown and "the real reason" in shown


def test_serial_gate_keeps_its_streams_and_names_them_in_the_failure(
    drv, tmp_path, capsys
):

    outcomes = {
        ("gate", "1"): _gate_outcome(1, "", "x" * 5000 + "\nserial reason\n", None)
    }
    output_dir = tmp_path / "receipt.d" / "run"
    runtime = _gate_runtime_fixture(
        molt_dev_gates, tmp_path, outcomes, output_dir=output_dir
    )
    gate = SelectedGate(command=("gate", "1"), toolchains=("python",), concurrent=False)
    with pytest.raises(GateFailure) as failure:
        molt_dev_gates.run_selected_gates([gate], runtime, [], host_limit=lambda: 1)
    log = output_dir / "gate-001.stderr.log"
    assert "serial reason" in log.read_text(encoding="utf-8")
    assert f"full stderr: {log}" in str(failure.value)
    shown = capsys.readouterr().err
    assert "serial reason" in shown and "... (5000 chars)" in shown


def test_a_gate_writes_its_streams_to_files_while_it_runs(drv, tmp_path):
    # The guarded child writes each stream to its file; the outcome holds
    # only the bounded end, and the files hold everything.
    from tools import molt_dev_common

    streams, stream_error = molt_dev_gates.prepare_gate_streams(tmp_path, 1)
    assert streams is not None and stream_error is None
    lines = 20_000
    script = (
        f"import sys\nfor i in range({lines}): print('line', i)\n"
        "print('the reason', file=sys.stderr)\nraise SystemExit(3)\n"
    )
    outcome = drv.run_captured_gate(
        (sys.executable, "-c", script),
        tmp_path,
        drv.prepare_gate_environment(
            tmp_path,
            ProcessEnvironment(os.environ).updated({"MOLT_VENV": sys.prefix}),
            requires_python=True,
        ),
        lambda: False,
        streams,
    )
    assert outcome.returncode == 3
    full = streams[0].read_text(encoding="utf-8")
    assert full.count("\n") == lines and full.endswith(f"line {lines - 1}\n")
    assert len(outcome.stdout) <= molt_dev_common.GATE_STREAM_TAIL_BYTES
    assert outcome.stdout.endswith(f"line {lines - 1}\n")
    assert streams[1].read_text(encoding="utf-8") == "the reason\n"


def test_gate_logs_reserve_a_private_directory_per_invocation(tmp_path: Path) -> None:
    from tools import molt_dev_gates

    receipt = tmp_path / "precheck.json"
    first = molt_dev_gates.gate_output_dir(receipt)
    second = molt_dev_gates.gate_output_dir(receipt)

    for directory, outcome in ((first, "first"), (second, "second")):
        with (directory / "gate-001.stdout.log").open("x", encoding="utf-8") as log:
            log.write(outcome)

    assert first.parent == second.parent == receipt.with_suffix(".d")
    assert (first / "gate-001.stdout.log").read_text(encoding="utf-8") == "first"


def test_idle_receipts_and_gate_logs_retire_together_in_daily_gc(tmp_path):
    from tools import disk_guard
    from tests.test_dx_run_context import _git
    from molt.checkout_state import INTEGRATION_EVIDENCE_IDLE_S

    main = tmp_path / "molt-src"
    main.mkdir()
    _git(main, "init", "-q")
    receipts = main / ".git/molt-integrate/receipts"
    receipts.mkdir(parents=True)
    now = time.time()
    for name, age in {
        "old": INTEGRATION_EVIDENCE_IDLE_S + 60,
        "recent": INTEGRATION_EVIDENCE_IDLE_S - 60,
    }.items():
        receipt = receipts / f"{name}.gates.json"
        receipt.write_text("{}", encoding="utf-8")
        run = receipts / f"{name}.gates.d/run"
        run.mkdir(parents=True)
        (run / "gate-001.stderr.log").write_text("a retained reason", encoding="utf-8")
        for path in [receipt, run.parent, run, run / "gate-001.stderr.log"]:
            os.utime(path, (now - age,) * 2)
    result = disk_guard.gc(root=tmp_path, env={}, now_fn=lambda: now, log=False)
    old_receipt, old_logs = receipts / "old.gates.json", receipts / "old.gates.d"
    assert not result.errors
    assert not old_receipt.exists() and not old_logs.exists()
    assert old_receipt.with_name(old_receipt.name + ".storage-index.json").is_file()
    with tarfile.open(result.retirements[str(old_receipt)]) as archive:
        assert archive.extractfile("old.gates.json").read() == b"{}"
    with tarfile.open(result.retirements[str(old_logs)]) as archive:
        assert (
            archive.extractfile("old.gates.d/run/gate-001.stderr.log").read()
            == b"a retained reason"
        )
    assert (receipts / "recent.gates.json").is_file()
    assert (receipts / "recent.gates.d/run/gate-001.stderr.log").is_file()


# The name is old: the try's own lease keeps the receipts now, and the test
# shows that the integration lock is free. A landing reads a new name as a
# lost pass.
def test_gate_receipts_stay_while_the_integration_lock_is_held(
    tmp_path: Path,
) -> None:
    from tools import disk_guard
    from tests.test_dx_run_context import _git
    from molt.checkout_state import INTEGRATION_EVIDENCE_IDLE_S
    from molt.file_locks import _try_acquire_file_lock, _release_file_lock

    main = tmp_path / "molt-src"
    main.mkdir()
    _git(main, "init", "-q")
    receipts = main / ".git/molt-integrate/receipts"
    receipts.mkdir(parents=True)
    receipt = receipts / "old.gates.json"
    receipt.write_text("{}", encoding="utf-8")
    now = time.time()
    os.utime(receipt, (now - INTEGRATION_EVIDENCE_IDLE_S - 60,) * 2)
    with molt_dev.landing_try_lease(main):
        publisher = _try_acquire_file_lock(main / ".git/molt-integrate.lock")
        assert publisher is not None, "a try must not hold the integration lock"
        _release_file_lock(publisher)
        result = disk_guard.gc(root=tmp_path, env={}, now_fn=lambda: now, log=False)
        assert receipt.is_file() and not result.retirements
    result = disk_guard.gc(root=tmp_path, env={}, now_fn=lambda: now, log=False)
    assert not receipt.exists() and str(receipt) in result.retirements


def test_the_keepalive_label_names_only_the_gate_commands_first_words(drv, monkeypatch):
    seen = []

    def fake(cmd, **kwargs):
        seen.append(kwargs["label"])
        return _gate_outcome(0, "", "").guard_result

    monkeypatch.setattr(drv, "_run_captured_gate", fake)
    monkeypatch.setattr(
        drv, "_gate_environment", lambda cmd, repo, context: (cmd, context.environment)
    )
    drv.run_captured_gate(
        "python tools/a.py --one --two --three",
        Path("."),
        GateEnvironment(ProcessEnvironment(os.environ), None, False),
        lambda: False,
    )
    drv.run_captured_gate(
        ("cargo", "test"),
        Path("."),
        GateEnvironment(ProcessEnvironment(os.environ), None, False),
        lambda: False,
    )
    assert seen == ["gate python tools/a.py --one --two ...", "gate cargo test"]


@pytest.mark.usefixtures("ample_host_memory")
def test_gates_overlap_across_classes_and_rules_cargo_gates_overlap(
    drv: ModuleType, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Read-only checks run first; then the heavy gates share one executor: a
    # pytest session and a Cargo gate overlap, two rules' Cargo gates overlap
    # (Cargo's build lock serializes their builds on the shared target), and
    # each gate gets a memory slice.
    import threading

    from molt import host_capacity

    lock = threading.Lock()
    active: dict[str, int] = {}
    peak: dict[str, int] = {}
    overlap = {"cargo_and_pytest": False}
    slices: list[str | None] = []

    def run_captured_gate(command, repo, environment, cancelled, streams=None):
        assert environment.python_root == tmp_path / "planned-image"
        assert environment.managed is True
        name = command[0]
        with lock:
            active[name] = active.get(name, 0) + 1
            peak[name] = max(peak.get(name, 0), active[name])
            if active.get("cargo", 0) and active.get("pytest", 0):
                overlap["cargo_and_pytest"] = True
            slices.append(environment.environment.get(host_capacity.MEMORY_SLICE_ENV))
        time.sleep(0.3)
        with lock:
            active[name] -= 1
        return _gate_outcome(0, "", "", None)

    class Progress:
        def emit(self, event, **details):
            pass

    # The base environment carries no slice (a guard running this test may
    # export one); the executor must add its own.
    environment = ProcessEnvironment(os.environ).without(
        (host_capacity.MEMORY_SLICE_ENV,)
    )
    gates = [
        SelectedGate(command=("static", "1"), toolchains=("python",), concurrent=True),
        SelectedGate(command=("static", "2"), toolchains=("python",), concurrent=True),
        SelectedGate(
            command=("cargo", "a"), toolchains=("python", "cargo"), rules=("one",)
        ),
        SelectedGate(command=("pytest", "a"), toolchains=("python",), pytest=True),
        SelectedGate(
            command=("cargo", "b"), toolchains=("python", "cargo"), rules=("two",)
        ),
        SelectedGate(command=("pytest", "b"), toolchains=("python",), pytest=True),
    ]
    # Host memory sizes the local Cargo slots; this test fixes them.
    monkeypatch.setattr(molt_dev_gates, "_local_cargo_gates", lambda: 2)
    runtime = molt_dev_gates.GateRuntime(
        repo=tmp_path,
        environments={
            gate.toolchains: GateEnvironment(
                environment, tmp_path / "planned-image", True
            )
            for gate in gates
        },
        cargo_outputs={},
        capacity_requirements={},
        progress=Progress(),
        check_source=lambda: None,
        source_changes=lambda: (),
        source_identity=lambda: {"commit": "0" * 40, "tree": "1" * 40},
        policy_text="",
        executor_max_workers=4,
        resource_limits={
            "repository-policy": 4,
            "python-tests": 2,
            "compiler-build-resource": 1,
        },
        toolchains={},
        receipt_path=tmp_path / "receipt.json",
        output_dir=tmp_path / "receipt.d" / "run",
        run_captured_gate=run_captured_gate,
        observe_capacity=lambda *args, **kwargs: (),
        say=lambda message: None,
        ok=lambda message: None,
    )
    seconds: list[tuple[float, str]] = []
    molt_dev_gates.run_selected_gates(gates, runtime, seconds, host_limit=lambda: 4)

    assert overlap["cargo_and_pytest"]
    assert peak["cargo"] == 2
    assert peak["pytest"] == 2
    assert [shown for _elapsed, shown in seconds] == [
        molt_dev_gates.display(gate.command) for gate in gates
    ]
    # The read-only checks ran (and passed) before any heavy gate started.
    light = json.loads((tmp_path / "receipt.json").read_text(encoding="utf-8"))
    heavy = json.loads((tmp_path / "receipt.heavy.json").read_text(encoding="utf-8"))
    assert [row["id"] for row in light["commands"]] == [
        "local.always.1",
        "local.always.2",
    ]
    assert [row["id"] for row in heavy["commands"]] == [
        "local.gate.3",
        "local.gate.4",
        "local.gate.5",
        "local.gate.6",
    ]
    # Every gate gets a slice; the read-only block's two gates share one.
    assert len(slices) == len(gates) and all(int(value) > 0 for value in slices)
    assert len(set(slices[:2])) == 1
    # A guard nested in a heavy gate reads its tree limit here: the block
    # budget, the same for every gate, never one gate's declared share.
    assert len(set(slices[2:])) == 1


def test_landing_gate_memory_uses_its_own_envelope(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from tools import molt_dev_gates

    tests = SelectedGate(
        (
            "python",
            "-m",
            "pytest",
            "-n",
            "auto",
            "--molt-worker-memory-gb=6.25",
            "tests/test_fixture.py",
        ),
        ("python",),
        pytest=True,
    )
    cargo = SelectedGate(("cargo", "check"), ("cargo",))
    from tools import trunk_landing
    from tools.molt_dev_policy import LandingMode, changed_differential_gate

    side = changed_differential_gate(
        ["tests/differential/basic/hello.py"], LandingMode.PRESUBMIT
    )
    minimum = molt_dev_gates._gate_work_demand(side, tmp_path, 1).memory_for(1)
    assert minimum == molt_dev_gates.NATIVE_SHARD_BYTES
    # The host bounds the jobs of a named comparison, never a constant. A host
    # that cannot report CPU starvation runs one job.
    from tools.compat import admitted_clock

    several = changed_differential_gate(
        [f"tests/differential/basic/p{n}.py" for n in range(3)],
        LandingMode.PRESUBMIT,
    )
    for reported, limit, jobs in ((True, 12, 3), (True, 2, 2), (False, 12, 1)):
        monkeypatch.setattr(admitted_clock, "starvation_reported", lambda r=reported: r)
        demand = molt_dev_gates._gate_work_demand(several, tmp_path, limit)
        assert demand.cpus == jobs
        assert demand.memory_for(jobs) == jobs * molt_dev_gates.NATIVE_SHARD_BYTES
    # Only the presubmit comparison lets a mismatch run once more, at one job.
    for mode, bound in (
        (LandingMode.PRESUBMIT, "90.0"),
        (LandingMode.POSTSUBMIT, None),
    ):
        compared = molt_dev_gates.gate_result_environment(
            changed_differential_gate(["p.py"], mode),
            GateEnvironment(ProcessEnvironment({}), None, False),
            tmp_path / f"{mode.value}.stdout.log",
            deadline_s=90.0,
        )
        assert compared.environment.get("MOLT_DIFF_RERUN_WITHIN_S") == bound
    # Such a controller still states the size that a Linux farm host gives it.
    placed = molt_dev_gates._gate_work_demand(
        several, tmp_path, 12, starvation_read=True
    )
    assert placed.cpus == 3
    small = trunk_landing.FarmState(90 << 30, 24, 0, 24 << 30, 24 << 30, (), 0)
    large = trunk_landing.FarmState(90 << 30, 24, 0, 94 << 30, 94 << 30, (), 0)
    assert not small.fits_comparison(16 << 30)
    assert not small.fits_comparison(minimum)
    assert large.fits_comparison(16 << 30)
    pressured = trunk_landing.FarmState(90 << 30, 24, 0, 94 << 30, 24 << 30, (), 0)
    assert not pressured.fits_comparison(16 << 30)
    assert small.fits_comparison(2 << 30)
    testing = molt_dev_gates._gate_work_demand(tests, tmp_path, 6)
    building = molt_dev_gates._gate_work_demand(cargo, tmp_path, 6)
    assert (testing.cpus, testing.bytes_per_cpu) == (6, int(6.25 * 1024**3))
    assert (building.cpus, building.memory_floor_bytes) == (6, 8 << 30)
    observed = molt_dev_gates.GateObservation(1 << 30, 3)
    measured = molt_dev_gates._gate_work_demand(cargo, tmp_path, 6, observed)
    assert measured.cpus == 3
    assert measured.memory_for(1) == 8 << 30

    # Land37: candidate ran 11 workers, the replay took the last one and
    # spent 600 seconds waiting for callbacks that could never be admitted.
    from dataclasses import replace
    from molt import host_capacity
    from tools import landing_verdicts

    monkeypatch.setattr(host_capacity, "cpu_count", lambda: 24)
    cohort = replace(
        tests,
        command=(
            "python",
            "-m",
            "pytest",
            "-n",
            "auto",
            "--molt-worker-memory-gb=1.75",
            "tests/test_fixture.py",
        ),
    )
    assert not list(landing_verdicts._base_parts(cohort, tmp_path, None))
    from tools.molt_dev_policy import PytestGrant

    expected = PytestGrant(11, 20_669_530_112)
    (part,) = landing_verdicts._base_parts(cohort, tmp_path, 717, grant=expected)
    assert SelectedGate.from_record(part.record()).pytest_grant == expected
    runtime = replace(
        _heavy_runtime(molt_dev_gates, tmp_path, [part], lambda *_: None),
        integration=False,
        base_controller="a" * 40,
    )
    ((_, demand),) = molt_dev_gates._heavy_gate_batches(
        [(1, part)], runtime, lambda: 24
    )
    assert demand is not None
    budget = host_capacity.HostBudget(24, 23_686_387_712)
    grant = host_capacity.admit(budget, demand, ())
    assert isinstance(grant, host_capacity.Lease)
    assert (grant.cpus, grant.memory_bytes) == (11, 20_669_530_112)
    # A lone candidate can receive spare bytes above workers * unit.
    spare = replace(part, pytest_grant=PytestGrant(11, 21 << 30))
    ((_, extra),) = molt_dev_gates._heavy_gate_batches(
        [(1, spare)], runtime, lambda: 24
    )
    assert extra is not None and extra.memory_bytes == 21 << 30
    assert isinstance(
        host_capacity.admit(budget, demand, (grant,)), host_capacity.Refusal
    )


def test_landing_gate_executor_projects_the_live_host_grant(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A single granted CPU bounds both pytest and Cargo on an 18-CPU host."""
    from dataclasses import replace

    from molt import host_capacity
    from tools import molt_dev_gates

    calls: list[tuple[tuple[str, ...], int, str | None]] = []
    corpus_workers = []

    def run(
        command: tuple[str, ...],
        repo: Path,
        environment: GateEnvironment,
        cancelled: Callable[[], bool],
        streams: tuple[Path, Path],
    ) -> molt_dev_gates.GateOutcome:
        for path in streams:
            path.open("x").close()
        env = environment.environment
        if "tests/molt_diff.py" in command:
            corpus_workers.append(
                (env["MOLT_DIFF_MAX_JOBS"], env["MOLT_DIFF_MEM_PER_JOB_GB"])
            )
        calls.append(
            (
                tuple(command),
                int(env[host_capacity.MEMORY_SLICE_ENV]),
                env.get("CARGO_BUILD_JOBS"),
            )
        )
        return _gate_outcome(0, "", "")

    gates = [
        SelectedGate(
            ("python", "-m", "pytest", "-n", "auto", "tests/test_fixture.py"),
            ("python",),
            pytest=True,
        ),
        SelectedGate(("cargo", "check"), ("cargo",)),
    ]
    monkeypatch.setattr(host_capacity, "cpu_count", lambda: 18)
    monkeypatch.delenv("CARGO_BUILD_JOBS", raising=False)
    runtime = replace(
        _heavy_runtime(molt_dev_gates, tmp_path, gates, run),
        host_lease=host_capacity.Lease(1, 1 << 30, 1 << 30),
    )
    # The default 2.5 GiB worker cannot start in a 1 GiB grant.
    with pytest.raises(
        DriverError, match="needs 2684354560 bytes for one worker, grant is 1073741824"
    ):
        molt_dev_gates.run_selected_gates(gates[:1], runtime, [], host_limit=lambda: 6)
    assert not calls

    # Keep the same grant and declare a worker that fits it exactly.
    gates[0] = replace(gates[0], command=(*gates[0].argv, "--molt-worker-memory-gb=1"))
    runtime = replace(
        runtime,
        output_dir=tmp_path / "admitted.d" / "run",
        receipt_path=tmp_path / "admitted.json",
    )
    molt_dev_gates.run_selected_gates(gates, runtime, [], host_limit=lambda: 6)
    assert len(calls) == 2
    assert all(0 < memory <= 1 << 30 for _argv, memory, _jobs in calls)
    pytest_run = next(argv for argv, _, _ in calls if "pytest" in argv)
    assert pytest_run[pytest_run.index("-n", pytest_run.index("auto") + 1) + 1] == "1"
    assert next(jobs for argv, _, jobs in calls if argv[0] == "cargo") == "1"
    assert molt_dev_gates.cargo_jobs_per_gate(18, 2) == 9
    assert molt_dev_gates.cargo_jobs_per_gate(1, 3) == 1

    corpus = SelectedGate(
        (
            "python",
            "tests/molt_diff.py",
            "--target",
            "native",
            "--json",
            "tests/differential",
        ),
        ("python", "cargo"),
        rules=("native-differential-corpus",),
    )
    host = host_capacity.HostBudget(24, 23_686_387_712)
    monkeypatch.setattr(host_capacity.HostBudget, "observe", lambda: host)
    lease = host_capacity.admit(
        molt_dev_gates._postsubmit_budget(),
        molt_dev_gates._gate_work_demand(corpus, tmp_path, 12),
        [],
    )
    assert isinstance(lease, host_capacity.Lease)
    # A 14.06 GiB grant cannot hold two compilers (16.12 GiB in 230778ff).
    assert lease.cpus == 1
    assert lease.memory_bytes == 14 << 30
    wider = host_capacity.admit(
        host_capacity.HostBudget(12, 28 << 30),
        molt_dev_gates._gate_work_demand(corpus, tmp_path, 12),
        [],
    )
    assert isinstance(wider, host_capacity.Lease)
    assert wider.cpus == 2
    (tmp_path / "corpus").mkdir()
    runtime = replace(
        _heavy_runtime(molt_dev_gates, tmp_path / "corpus", [corpus], run),
        host_lease=lease,
    )
    molt_dev_gates.run_selected_gates([corpus], runtime, [], host_limit=lambda: 12)
    assert corpus_workers == [("1", "14")]


@pytest.fixture
def ample_host_memory(monkeypatch: pytest.MonkeyPatch) -> None:
    """Give synthetic gate batches a fixed CPU and memory budget."""
    from molt import host_capacity

    monkeypatch.delenv(host_capacity.MEMORY_SLICE_ENV, raising=False)
    monkeypatch.setattr(
        host_capacity, "_probe_memory_bytes", lambda: (256 << 30, 256 << 30)
    )
    monkeypatch.setattr(host_capacity, "cpu_count", lambda: 8)
    monkeypatch.setattr(host_capacity, "execution_cpu_count", lambda: 8)


def test_a_comparison_shares_its_batch_only_with_gates_that_fit_at_full_width(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A session keeps its launch width, so a long one must not start narrow."""
    from dataclasses import replace

    from molt import host_capacity
    from tools import molt_dev_gates
    from tools.compat import admitted_clock
    from tools.cross_run import FarmPurpose
    from tools.molt_dev_policy import PytestGrant, changed_differential_gate
    from tools.proof_plan import CargoTargetAccess

    GIB = 1 << 30

    def tests(name: str, unit: str | None) -> SelectedGate:
        declared = () if unit is None else (f"--molt-worker-memory-gb={unit}",)
        return SelectedGate(
            ("python", "-m", "pytest", "-n", "auto", *declared, f"tests/{name}.py"),
            ("python",),
            pytest=True,
        )

    monkeypatch.setattr(admitted_clock, "starvation_reported", lambda: True)
    monkeypatch.setattr(host_capacity, "cpu_count", lambda: 12)
    light, lighter = tests("test_light", "2.5"), tests("test_lighter", "0.5")
    long, silent = tests("test_long", "8"), tests("test_silent", None)
    ordered = replace(tests("test_ordered", "0.5"), rules=("one-rule",))
    replay = replace(
        tests("test_replay", "0.5"),
        command=("python", "-m", "pytest", "-n", "2", "--molt-worker-memory-gb=0.5"),
        pytest_grant=PytestGrant(2, 2 * GIB),
    )
    compared = changed_differential_gate(
        [f"tests/differential/basic/p{n}.py" for n in range(9)],
        LandingMode.PRESUBMIT,
    )
    gates = [light, silent, ordered, compared, lighter, long]
    runtime = replace(
        _heavy_runtime(molt_dev_gates, tmp_path, gates, lambda *_: None),
        integration=False,
        batch_cpus=7,
        work={compared: 900.0, light: 2000.0, lighter: 1000.0, long: 9000.0},
    )

    def batches(
        total_gib: int, selected: list[SelectedGate], *, collect: bool = True
    ) -> list[tuple[list[SelectedGate], host_capacity.Demand | None]]:
        host = host_capacity.HostBudget(12, total_gib * GIB, total_gib * GIB)
        monkeypatch.setattr(host_capacity.HostBudget, "observe", lambda: host)
        return [
            ([gate for _ordinal, gate in batch], demand)
            for batch, demand in molt_dev_gates._heavy_gate_batches(
                list(enumerate(selected, 1)), runtime, lambda: 0, collect=collect
            )
        ]

    def alone(
        found: list[tuple[list[SelectedGate], host_capacity.Demand | None]],
    ) -> bool:
        return all(len(batch) == 1 or compared not in batch for batch, _ in found)

    found = batches(80, gates)
    # The comparison is first. The rest keep their order around the batch.
    assert [batch for batch, _ in found] == [
        [silent],
        [ordered],
        [compared, light, lighter],
        [long],
    ]
    demand = found[2][1]
    assert demand is not None and demand.minimum_cpus is None
    # Three jobs, and all seven CPUs at the widest worker.
    assert demand.cpus == 7
    assert 0 <= demand.memory_bytes - (3 * 14 * GIB + 7 * 5 * GIB // 2) < 7
    # The room that placement keeps for the try holds this batch.
    budget = host_capacity.HostBudget.observe()
    alike = [
        molt_dev_gates._gate_work_demand(gate, tmp_path, 7, starvation_read=True)
        for gate in gates
        if gate != long
    ]
    kept = molt_dev_gates.widest_batch(alike, 7, budget, demand)
    assert budget.most_cpus(kept) == 7
    assert kept.memory_for(7) >= demand.memory_bytes
    assert kept.declared_floor_bytes >= demand.memory_bytes
    # No room for the full width.
    assert alone(batches(48, gates))
    # The long file stays alone, also beside one job and on a large host.
    single = changed_differential_gate(
        ["tests/differential/basic/p0.py"], LandingMode.PRESUBMIT
    )
    runtime = replace(runtime, work={**runtime.work, single: 100.0})
    for one in (compared, single):
        found = batches(512, [light, one, long])
        assert [batch for batch, _ in found] == [[one, light], [long]]
    # The owner's CPUs cover a landing's try and no other work.
    assert FarmPurpose.PRECHECK.batch_cpus(7) == 7
    assert FarmPurpose.EXEC.batch_cpus(7) is None
    # A failure would cancel its peers, and a replay owns its exact grant.
    assert alone(batches(80, gates, collect=False))
    joining = runtime
    # The host's definition states no batch, as on a developer's machine.
    runtime = replace(joining, batch_cpus=None)
    assert alone(batches(80, gates))
    # Five jobs alone take 180 s, and three take 300 s. The light gates must
    # save more than those 120 s: 840 CPU-seconds at seven CPUs.
    for seconds, joins in ((839.0, False), (841.0, True)):
        runtime = replace(joining, work={compared: 900.0, light: seconds})
        assert alone(batches(80, gates)) is not joins
    # No record of the comparison.
    runtime = replace(joining, work={light: 2000.0, lighter: 1000.0})
    assert alone(batches(80, gates))
    runtime = replace(
        joining, base_controller="a" * 40, work={compared: 900.0, replay: 9000.0}
    )
    assert alone(batches(80, [compared, replay]))
    # A session waits for a comparison only when both write one target.
    building = replace(
        light,
        toolchains=("python", "cargo"),
        cargo_target_access=CargoTargetAccess.SHARED,
    )
    runtime = _heavy_runtime(
        molt_dev_gates, tmp_path, [compared, building], lambda *_: None
    )
    artifacts = tmp_path / "artifacts"
    owned = replace(
        runtime,
        environments={
            tools: environment.overlay(
                {
                    "MOLT_EXT_ROOT": str(artifacts),
                    "MOLT_RUN_WORKSPACE": str(artifacts / "run"),
                }
            )
            for tools, environment in runtime.environments.items()
        },
    )
    for placed, waits in ((runtime, True), (owned, False)):
        first, second = molt_dev_gates._shared_target_order(
            [
                molt_dev_gates._local_command(n, gate, "local", repo=tmp_path)
                for n, gate in enumerate((compared, building), 1)
            ],
            lambda ordinal, gate: molt_dev_gates.shared_cargo_target(
                ordinal, gate, placed
            ),
        )
        assert first.gate == compared
        assert second.dependencies == ((first.id,) if waits else ())


def test_a_red_comparison_keeps_the_results_of_the_gates_beside_it(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Each gate of a shared batch gets its own part and its own verdict."""
    from dataclasses import replace

    from molt import host_capacity
    from tools import molt_dev_gates
    from tools.compat import admitted_clock
    from tools.compat.diff_results import RESULTS_ENV
    from tools.molt_dev_policy import changed_differential_gate

    shares: dict[str, str | None] = {}

    def run(
        command: tuple[str, ...],
        _repo: Path,
        environment: GateEnvironment,
        _cancelled: Callable[[], bool],
        streams: tuple[Path, Path],
    ) -> molt_dev_gates.GateOutcome:
        for path in streams:
            path.open("x").close()
        env = environment.environment
        red = "tests/molt_diff.py" in command
        shares["comparison" if red else "session"] = env.get(
            host_capacity.SHARED_JOBS_ENV
        )
        if red:
            rows = [
                {"record_type": "test", "file": name, "resolved_status": status}
                for name, status in (
                    ("a.py", "fail"),
                    ("b.py", "pass"),
                    ("c.py", "skip"),
                )
            ]
            Path(env[RESULTS_ENV]).write_text(
                "".join(f"{json.dumps(row)}\n" for row in rows), encoding="utf-8"
            )
        return _gate_outcome(int(red), "", "")

    compared = changed_differential_gate(
        [f"tests/differential/basic/p{n}.py" for n in range(9)],
        LandingMode.PRESUBMIT,
    )
    session = SelectedGate(
        (
            *("python", "-m", "pytest", "-n", "auto"),
            *("--molt-worker-memory-gb=2.5", "tests/test_light.py"),
        ),
        ("python",),
        pytest=True,
    )
    monkeypatch.setattr(admitted_clock, "starvation_reported", lambda: True)
    monkeypatch.setattr(host_capacity, "cpu_count", lambda: 12)
    monkeypatch.delenv(host_capacity.SHARED_JOBS_ENV, raising=False)
    memory = 3 * (14 << 30) + 7 * (5 << 29)
    runtime = replace(
        _heavy_runtime(molt_dev_gates, tmp_path, [compared, session], run),
        integration=False,
        host_lease=host_capacity.Lease(7, memory, memory),
        retry_failures=False,
    )
    with pytest.raises(CandidateFailure):
        molt_dev_gates._run_heavy_gates(
            [(1, compared), (2, session)],
            runtime,
            [],
            host_limit=lambda: 7,
            collect=True,
        )
    receipt = json.loads((tmp_path / "receipt.heavy.json").read_text(encoding="utf-8"))
    red, green = receipt["commands"]
    assert (red["status"], green["status"]) == ("failure", "success")
    # A skipped program costs nothing.
    assert (red["differential_jobs"], red["compared_programs"]) == (3, 2)
    assert shares == {"comparison": "2", "session": None}


@pytest.mark.parametrize("held", [False, True])
def test_a_shared_batch_never_waits_for_its_width(
    held: bool, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Behind a second try the wait can outlast all that the batch saves."""
    from collections.abc import Generator
    from contextlib import contextmanager
    from dataclasses import replace

    from molt import host_capacity
    from tools import molt_dev_gates
    from tools.compat import admitted_clock
    from tools.molt_dev_policy import changed_differential_gate

    host = host_capacity.HostBudget(12, 80 << 30, 80 << 30)
    compared = changed_differential_gate(
        [f"tests/differential/basic/p{n}.py" for n in range(9)],
        LandingMode.PRESUBMIT,
    )
    light = SelectedGate(
        (
            *("python", "-m", "pytest", "-n", "auto"),
            *("--molt-worker-memory-gb=2.5", "tests/test_light.py"),
        ),
        ("python",),
        pytest=True,
    )
    ran: list[list[SelectedGate]] = []

    @contextmanager
    def slot(
        _state: Path,
        *,
        demand: host_capacity.Demand,
        on_wait: Callable[[str], None],
        **_kwargs: object,
    ) -> Generator[host_capacity.HostWorkAdmission]:
        if held:
            on_wait("a second try")
        yield host_capacity.HostWorkAdmission(
            0.0, host_capacity.Lease(demand.cpus, demand.memory_bytes, None)
        )

    monkeypatch.setattr(admitted_clock, "starvation_reported", lambda: True)
    monkeypatch.setattr(host_capacity, "cpu_count", lambda: 12)
    monkeypatch.setattr(host_capacity.HostBudget, "observe", lambda: host)
    monkeypatch.setattr(host_capacity, "host_work_slot", slot)
    monkeypatch.setattr(
        molt_dev_gates,
        "_run_heavy_gates",
        lambda gates, *_args, **_kwargs: ran.append([gate for _, gate in gates]),
    )
    runtime = replace(
        _heavy_runtime(molt_dev_gates, tmp_path, [light, compared], lambda *_: None),
        integration=False,
        batch_cpus=7,
        work={compared: 900.0, light: 2000.0},
        retry_failures=False,
    )
    molt_dev_gates._run_heavy_batches(
        [(1, light), (2, compared)], runtime, [], lambda: 7, True, [], None
    )
    assert ran == ([[light], [compared]] if held else [[compared, light]])


def test_gate_work_reads_every_batch_of_a_recorded_run(tmp_path: Path) -> None:
    """A run's own receipt holds its first batch only."""
    from tools import molt_dev_gates
    from tools.molt_dev_policy import changed_differential_gate

    def compared(*names: str) -> SelectedGate:
        return changed_differential_gate(
            [f"tests/differential/basic/{name}.py" for name in names],
            LandingMode.PRESUBMIT,
        )

    session = SelectedGate(
        ("python", "-m", "pytest", "-n", "auto", "tests/test_light.py"),
        ("python",),
        pytest=True,
    )
    first, second = tmp_path / "run", tmp_path / "run" / "postsubmit-rest-1"
    second.mkdir(parents=True)
    argv = list(molt_dev_gates._local_command(0, session, "", repo=tmp_path).argv)
    for directory, record in (
        (first, {"argv": argv, "child_cpu_seconds": 30.0}),
        (
            second,
            {
                "argv": list(compared("a", "b", "c").argv),
                "compared_programs": 3,
                "duration_seconds": 60.0,
                "differential_jobs": 2,
            },
        ),
    ):
        (directory / "proof.heavy.json").write_text(
            json.dumps({"commands": [{**record, "status": "success"}]}),
            encoding="utf-8",
        )
    selected = [session, compared("d", "e")]
    batches = list(tmp_path.glob("*/*/proof.heavy.json"))
    # Three programs took 120 job-seconds, so two take 80.
    assert molt_dev_gates.recorded_gate_work(selected, batches, repo=tmp_path) == {
        session: 30.0,
        selected[1]: 80.0,
    }


def _heavy_runtime(molt_dev_gates, tmp_path, gates, run_captured_gate):
    class Progress:
        def emit(self, event, **details):
            pass

    return molt_dev_gates.GateRuntime(
        repo=tmp_path,
        environments={
            gate.toolchains: GateEnvironment(
                ProcessEnvironment(os.environ), None, False
            )
            for gate in gates
        },
        cargo_outputs={},
        capacity_requirements={},
        progress=Progress(),
        check_source=lambda: None,
        source_changes=lambda: (),
        source_identity=lambda: {"commit": "0" * 40, "tree": "1" * 40},
        policy_text="",
        executor_max_workers=8,
        resource_limits={
            "repository-policy": 4,
            "python-tests": 2,
            "compiler-build-resource": 1,
        },
        toolchains={},
        receipt_path=tmp_path / "receipt.json",
        output_dir=tmp_path / "receipt.d" / "run",
        run_captured_gate=run_captured_gate,
        observe_capacity=lambda *args, **kwargs: (),
        say=lambda message: None,
        ok=lambda message: None,
    )


@pytest.mark.usefixtures("ample_host_memory")
def test_a_building_pytest_session_counts_as_a_session_and_waits_for_earlier_builds(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from dataclasses import replace

    from molt import host_capacity

    def run_captured_gate(
        *_args: object, **_kwargs: object
    ) -> molt_dev_gates.GateOutcome:
        return _gate_outcome(0, "", "", None)

    gates = [
        SelectedGate(
            command=("cargo", "build", "first"),
            toolchains=("python", "cargo"),
            rules=("first",),
        ),
        SelectedGate(
            command=("pytest", "build"), toolchains=("python", "cargo"), pytest=True
        ),
        SelectedGate(command=("pytest", "a"), toolchains=("python",), pytest=True),
        SelectedGate(command=("pytest", "b"), toolchains=("python",), pytest=True),
        SelectedGate(
            command=("cargo", "build", "last"),
            toolchains=("python", "cargo"),
            rules=("last",),
        ),
    ]
    monkeypatch.setattr(molt_dev_gates, "_local_cargo_gates", lambda: 3)
    # A development batch uses the declared session limit. An admitted
    # integration batch instead sizes its sessions to the host grant.
    runtime = replace(
        _heavy_runtime(molt_dev_gates, tmp_path, gates, run_captured_gate),
        integration=False,
        host_lease=host_capacity.Lease(8, 64 << 30, 64 << 30),
    )
    molt_dev_gates._run_heavy_gates(
        list(enumerate(gates, start=1)), runtime, [], host_limit=lambda: 8
    )
    receipt = json.loads((tmp_path / "receipt.heavy.json").read_text(encoding="utf-8"))
    assert [row["resource_class"] for row in receipt["commands"]] == [
        "compiler-build-resource",
        "python-tests",
        "python-tests",
        "python-tests",
        "compiler-build-resource",
    ]
    assert receipt["execution"]["peak_active_by_resource"]["python-tests"] == 2
    assert [row["dependencies"] for row in receipt["commands"]] == [
        [],
        ["local.gate.1"],
        [],
        [],
        [],
    ]


def test_the_stdlib_intrinsic_audit_runs_after_the_backend_prebuild() -> None:
    # HF-1096: the audit's classification admits the syntax facts backend. As
    # a static gate it built that backend cold in the lane precheck (241 s).
    from tools.molt_dev_gates import _local_command, _shared_target_order
    from tools.molt_dev_policy import backend_prebuild_command, with_backend_prebuild

    config = GateConfig.load(REPO_ROOT / "tools/proof_plan.toml")
    config.rules = [
        rule for rule in config.rules if rule.name == "stdlib-intrinsic-contracts"
    ]
    config.always = {}
    config.dependency_graph = None
    gates, _ = config.select(["src/molt/stdlib/json/__init__.py"])
    prebuild, audit = _shared_target_order(
        [
            _local_command(index, gate, "local", repo=REPO_ROOT)
            for index, gate in enumerate(with_backend_prebuild(gates))
        ]
    )
    assert prebuild.gate.command == backend_prebuild_command()
    assert not audit.gate.static
    assert audit.dependencies == (prebuild.id,)


@pytest.mark.usefixtures("ample_host_memory")
def test_python_selector_overlaps_its_rules_cargo_writer_without_overlapping_writers(
    tmp_path,
):
    import threading

    (tmp_path / "tests").mkdir()
    (tmp_path / "tests/test_a.py").touch()
    config = GateConfig.parse(
        """
[[toolchain_policy]]
name = "python"
[[rule]]
name = "mixed"
globs = ["src/**"]
gates = ["cargo build", "cargo check"]
toolchains = ["python", "cargo"]
pytest_select = [{k="pure", targets=["tests/test_a.py"], toolchains=["python"]}]
""",
        "mixed selector",
        root=tmp_path,
    )
    gates, _ = config.select(["src/changed.py"])
    writer_started = threading.Event()
    pure_started = threading.Event()
    active_writers = 0
    peak_writers = 0
    lock = threading.Lock()

    def run(command, repo, environment, cancelled, streams=None):
        nonlocal active_writers, peak_writers
        if isinstance(command, str):
            with lock:
                active_writers += 1
                peak_writers = max(peak_writers, active_writers)
            try:
                writer_started.set()
                assert pure_started.wait(_HANG_BOUND_S), (
                    "Python selector waited for the Cargo writer"
                )
            finally:
                with lock:
                    active_writers -= 1
        else:
            assert writer_started.wait(_HANG_BOUND_S)
            pure_started.set()
        return _gate_outcome(0, "", "", None)

    runtime = _heavy_runtime(molt_dev_gates, tmp_path, gates, run)
    molt_dev_gates.run_selected_gates(gates, runtime, [], host_limit=lambda: 4)
    receipt = json.loads((tmp_path / "receipt.heavy.json").read_text(encoding="utf-8"))
    assert peak_writers == 1
    assert [row["dependencies"] for row in receipt["commands"]] == [
        [],
        ["local.gate.1"],
        [],
    ]
    assert receipt["execution"]["peak_active_by_resource"]["python-tests"] == 1


def test_a_gate_runner_error_keeps_its_streams_in_the_receipt(drv, tmp_path):

    def run_captured_gate(command, repo, environment, cancelled, streams=None):
        if command[1] == "raises":
            streams[0].write_text("partial\n", encoding="utf-8")
            raise DriverError("the runner lost its child")
        return _gate_outcome(0, "", "", None)

    gates = [
        SelectedGate(command=("pytest", "raises"), toolchains=("python",), pytest=True),
        SelectedGate(command=("pytest", "ok"), toolchains=("python",), pytest=True),
    ]
    runtime = _heavy_runtime(molt_dev_gates, tmp_path, gates, run_captured_gate)
    with pytest.raises(DriverError, match="the runner lost its child"):
        molt_dev_gates.run_selected_gates(gates, runtime, [], host_limit=lambda: 8)
    heavy = json.loads((tmp_path / "receipt.heavy.json").read_text(encoding="utf-8"))
    record = next(r for r in heavy["commands"] if r["id"] == "local.gate.1")
    assert Path(record["stdout_path"]).read_text(encoding="utf-8") == "partial\n"
    assert record["stderr_path"] and record["duration_seconds"] is not None
    assert "the runner lost its child" in record["executor_error"]


def test_concurrent_gate_limit_comes_from_host_capacity(drv, monkeypatch):
    from molt import host_capacity

    calls = []

    def worker_count(*, bytes_per_worker, headroom_bytes, cpus=None):
        calls.append(bytes_per_worker)
        return 3

    monkeypatch.setattr(host_capacity, "worker_count", worker_count)
    assert drv.concurrent_gate_limit() == 3
    assert calls == [molt_dev_gates.CONCURRENT_GATE_BYTES]


def test_integrate_gates_never_write_bytecode_into_the_checkout(
    drv, origin_and_clone, monkeypatch
):
    # Bytecode a gate writes under src/ changes the checkout's import topology
    # while later gates read it: a fresh worktree's first landing failed with
    # "Python import topology changed during operation: <worktree>/src/molt".
    # The caller's shell may already set the policy; integrate must not rely on it.
    monkeypatch.delenv("PYTHONDONTWRITEBYTECODE", raising=False)
    origin, work = origin_and_clone
    observed = work.parent / "bytecode.json"
    _commit_file(work, "src/probe_import.py", "VALUE = 1\n", "feat: probe")
    # The gate runs the host `python3`; Python 3.15 removed module `__cached__`,
    # so read the bytecode path from the module spec.
    probe = (
        "import json, sys; sys.path.insert(0, 'src'); import probe_import; "
        f"open({str(observed)!r}, 'w').write(json.dumps([sys.pycache_prefix, "
        "sys.dont_write_bytecode, probe_import.__spec__.cached]))"
    )
    _commit_file(
        work,
        "tools/proof_plan.toml",
        f"""
always = []

[[rule]]
name = "imports-source"
globs = ["src/*.py"]
gates = [{json.dumps(shlex.join(["env", "python3", "-c", probe]))}]
""",
        "a gate that imports checkout source",
    )
    ns = _integrate_ns(drv, repo=str(work), no_push=True)
    drv.cmd_integrate(ns)
    assert not list((work / "src").rglob("__pycache__"))
    # Gates share one bytecode prefix outside the checkout instead.
    prefix, no_write, cached = json.loads(observed.read_text(encoding="utf-8"))
    assert prefix and not Path(prefix).resolve().is_relative_to(work.resolve())
    assert no_write is False
    assert Path(cached).is_file() and Path(cached).is_relative_to(prefix)


@pytest.mark.parametrize("pin_upstream", [False, True])
def test_integrate_full_push_and_confirm(
    drv, origin_and_clone, monkeypatch, pin_upstream
):
    # The happy path end-to-end: a passing gate, real push, fetch+ancestor
    # confirm. Proves the push-confirm gate accepts a genuinely-landed tip.
    origin, work = origin_and_clone
    feature = _commit_file(work, "src/molt/ok.py", "ok = True\n", "feat: ok")
    _git(work, "commit", "--allow-empty", "-qm", "intentional empty source commit")
    git = drv.Git(work)
    tip = git.head_sha()
    upstream = git.rev_parse("origin/main")
    commands = _record_driver_git_commands(drv, monkeypatch)
    ns = _integrate_ns(
        drv,
        repo=str(work),
        no_push=False,
        expected_upstream=upstream if pin_upstream else None,
    )
    assert drv.cmd_integrate(ns) == EXIT_OK
    _assert_no_patch_diff_work(commands)
    assert not any(args[0] == "rebase" for args in commands)
    assert git.head_sha() == tip
    assert _git(work, "ls-remote", "origin", "refs/heads/main").stdout.split()[0] == tip
    assert _git(work, "show", f"{tip}:src/molt/ok.py").stdout == "ok = True\n"
    assert git.is_ancestor(feature, tip)
    # origin/main now contains the tip (confirmed by the same ancestor check).
    git.fetch("origin", "main")
    assert git.is_ancestor(tip, "origin/main")
    # Its receipt admits exactly the pushed commit on the main it replaced.
    from tools import landing_receipt

    receipt = landing_receipt.read_receipt(
        drv._git_common_directory(work),
        tree=git.rev_parse(f"{tip}^{{tree}}"),
        base=upstream,
    )
    assert receipt is not None and receipt["mode"] == "queue"
    assert receipt["commits"] == [tip] and receipt["deferred_to_postsubmit"] == []


@pytest.mark.parametrize("needs_rebase", [False, True])
def test_integrate_dry_run_mutates_nothing(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    monkeypatch: pytest.MonkeyPatch,
    needs_rebase: bool,
    capsys: pytest.CaptureFixture[str],
) -> None:
    origin, work = origin_and_clone
    _commit_file(work, "src/molt/d.py", "d = 1\n", "feat: d")
    if needs_rebase:
        other = work.parent / "dry-upstream"
        _git(work.parent, "clone", "-q", str(origin), str(other))
        _git(other, "config", "user.email", "other@example.test")
        _git(other, "config", "user.name", "Other")
        _commit_file(other, "upstream.txt", "advance\n", "upstream advance")
        _git(other, "push", "-q", "origin", "main")
        _git(work, "fetch", "-q", "origin", "main")
    commands = _record_driver_git_commands(drv, monkeypatch)
    git = drv.Git(work)
    head_before = git.head_sha()
    origin_before = _git(work, "rev-parse", "origin/main").stdout.strip()
    ns = _integrate_ns(
        drv,
        repo=str(work),
        dry_run=True,
        no_push=False,
    )
    assert drv.cmd_integrate(ns) == EXIT_OK
    assert git.head_sha() == head_before
    assert _git(work, "rev-parse", "origin/main").stdout.strip() == origin_before
    _assert_no_patch_diff_work(commands)
    assert not any(args[0] == "rebase" for args in commands)

    # An unowned modified test file runs during recovery, even if the
    # ordinary selection contains no pytest gate: the changed test when only
    # its body changed, the whole file when a test left it.
    from tools import molt_dev_land_fast, molt_dev_queue

    path = "tests/test_changed.py"
    both = "def test_x(): pass\ndef test_y(): pass\n"
    _commit_file(work, path, both, "base witness")
    _git(work, "update-ref", molt_dev_queue.LAST_GREEN_REF, head_before)
    for text, target in (
        (both.replace("test_x(): pass", "test_x(): assert False"), f"{path}::test_x"),
        ("def test_x(): assert False\n", path),
    ):
        base = git.head_sha()
        _commit_file(work, path, text, "change witness")
        head = git.head_sha()
        capsys.readouterr()
        assert molt_dev_land_fast._dry_run(git, work, head=head, base=base) == EXIT_OK
        assert any(
            "try-run" in line and "pytest" in line and line.endswith(target)
            for line in capsys.readouterr().err.splitlines()
        )
        assert git.head_sha() == head


@pytest.mark.parametrize("has_source", [False, True])
def test_integrate_no_rebase_rejects_head_drift_before_selection(
    drv, origin_and_clone, monkeypatch, has_source
):
    _, work = origin_and_clone
    upstream = _git(work, "rev-parse", "origin/main").stdout.strip()
    if has_source:
        _commit_file(work, "feature.py", "value = 1\n", "feature")
    captured = _git(work, "rev-parse", "HEAD").stdout.strip()
    trigger = f"{captured}..{upstream}" if has_source else f"{upstream}..{captured}"
    original = drv.Git._run
    changed = False

    def move_head(self, arguments, **kwargs):
        nonlocal changed
        result = original(self, arguments, **kwargs)
        if arguments[0] in {"log", "rev-list"} and trigger in arguments and not changed:
            changed = True
            _git(work, "commit", "--allow-empty", "-qm", "concurrent source drift")
        return result

    monkeypatch.setattr(drv.Git, "_run", move_head)
    commands = _record_driver_git_commands(drv, monkeypatch)
    with pytest.raises(DriverError, match="source HEAD changed"):
        drv.cmd_integrate(_integrate_ns(drv, repo=str(work)))
    assert changed
    assert _git(work, "rev-parse", "HEAD").stdout.strip() != captured
    assert (
        _git(work, "ls-remote", "origin", "refs/heads/main").stdout.split()[0]
        == upstream
    )
    _assert_no_patch_diff_work(commands)


def test_integrate_nothing_to_do_is_green(drv, origin_and_clone):
    # HEAD already on origin/main -> integrate is a green no-op.
    origin, work = origin_and_clone
    ns = _integrate_ns(drv, repo=str(work), no_push=True)
    assert drv.cmd_integrate(ns) == EXIT_OK


@pytest.mark.parametrize(
    "primary_name",
    [
        "primary with spaces",
        pytest.param(
            "primary\rwith control character",
            marks=pytest.mark.host("non_windows", "invalid Windows path"),
        ),
    ],
)
def test_integration_lock_path_is_shared_by_real_sibling_worktrees(
    drv, origin_and_clone, tmp_path, primary_name
):
    _, work = origin_and_clone
    moved = tmp_path / primary_name
    work.rename(moved)
    work = moved
    sibling = tmp_path / "sibling worktree"
    _git(work, "worktree", "add", "-q", "--detach", str(sibling))
    assert (work / ".git").is_dir()
    assert (sibling / ".git").is_file()
    # The primary checkout's actual Git directory is an independent oracle;
    # deriving this expected path through the helper would hide per-worktree locks.
    expected = work / ".git" / "molt-integrate.lock"
    assert drv._integration_lock_path(work) == expected.resolve()
    assert drv._integration_lock_path(sibling) == expected.resolve()
    assert not expected.exists(), "resolving a lock path must not create its file"


def test_integrate_cross_process_sibling_contention_and_release(
    drv, origin_and_clone, tmp_path, monkeypatch
):
    _, work = origin_and_clone
    sibling = tmp_path / "competing worktree"
    _git(work, "worktree", "add", "-q", "--detach", str(sibling))
    entered = tmp_path / "contender-entered.txt"
    child_source = """
import argparse
import json
import sys
from pathlib import Path
from tools import molt_dev
from tools.driver_errors import DriverError

assert Path(molt_dev.__file__).resolve() == Path(sys.argv[3]).resolve()
def exclusive(args, *, progress, place=None):
    Path(sys.argv[2]).write_text("entered", encoding="utf-8")
    return 73
molt_dev._integrate_exclusive = exclusive
try:
    code = molt_dev.cmd_integrate(argparse.Namespace(
        repo=sys.argv[1], dry_run=False, pinned_controller=None, wait_for_lock=False
    ))
except DriverError as error:
    result = {"busy": True, "message": str(error)}
else:
    result = {"busy": False, "code": code}
print(json.dumps(result))
"""
    env = dict(os.environ)
    env["PYTHONPATH"] = os.pathsep.join(
        (str(REPO_ROOT / "src"), str(REPO_ROOT), env.get("PYTHONPATH", ""))
    )

    def contend():
        result = run_guarded_test_process(
            [
                sys.executable,
                "-c",
                child_source,
                str(sibling),
                str(entered),
                str(SCRIPT_PATH),
            ],
            cwd=REPO_ROOT,
            env=ProcessEnvironment(env),
            timeout=30,
        )
        assert result.returncode == 0, result.stdout + result.stderr
        return json.loads(result.stdout.splitlines()[-1])

    def exclusive(
        args: argparse.Namespace,
        *,
        progress: molt_dev._IntegrationProgress,
        place: TryPlace | None = None,
    ) -> int:
        assert Path(args.repo) == work
        observed = contend()
        assert observed["busy"] is True
        assert observed["message"] == (
            "another integration owns this Git repository; no fetch or gates ran. "
            "Retry after it finishes; do not remove the integration lock file."
        )
        # Any admitted exclusive body would be able to fetch and run gates.
        assert not entered.exists()
        return EXIT_OK

    monkeypatch.setattr(drv, "_integrate_exclusive", exclusive)
    assert drv.cmd_integrate(_integrate_ns(drv, repo=str(work))) == EXIT_OK
    lock_path = work / ".git" / "molt-integrate.lock"
    identity = lock_path.stat()
    assert contend() == {"busy": False, "code": 73}
    assert entered.read_text(encoding="utf-8") == "entered"
    after = lock_path.stat()
    assert (after.st_dev, after.st_ino) == (identity.st_dev, identity.st_ino)


# A stand-in for main's driver: it reports how it was launched, then exits 41.
_CONTROLLER_STUB = """\
import json, os, sys
from pathlib import Path
Path(os.environ["MOLT_TEST_CONTROLLER_REPORT"]).write_text(json.dumps({{
    "role": {role!r}, "file": __file__, "argv": sys.argv[1:],
    "isolated": sys.flags.isolated, "prefix": sys.prefix,
}}), encoding="utf-8")
raise SystemExit(41)
"""


def _publish_controller_stub(work: Path, role: str) -> str:
    (work / "pyproject.toml").write_text(
        '[project]\nname = "fixture"\nversion = "0"\nrequires-python = ">=3.12"\n'
        "dependencies = []\n",
        encoding="utf-8",
    )
    (work / ".python-version").write_text("3.12\n", encoding="utf-8")
    uv = os.environ.get("UV") or shutil.which("uv")
    assert uv, "the pinned controller requires uv"
    locked = _run_fast_captured_command([uv, "lock", "--offline", "--quiet"], cwd=work)
    assert locked.returncode == 0, locked.stderr
    _git(work, "add", "--", "pyproject.toml", ".python-version", "uv.lock")
    # Every controller path exists on main (controller_source.CONTROLLER_PATHS).
    _commit_file(work, "config/tool_releases.toml", "", "config")
    _commit_file(work, "src/molt/__init__.py", "", "molt package")
    # This stand-in has an empty package and no startup behavior; real driver
    # origins copy the genuine startup source through the shared file owner.
    _commit_file(work, "src/sitecustomize.py", "", "fixture Python startup")
    _commit_file(work, "tests/__init__.py", "", "tests package")
    _commit_file(work, "tests/findings/__init__.py", "", "findings package")
    tip = _commit_file(
        work, "tools/molt_dev.py", _CONTROLLER_STUB.format(role=role), "main driver"
    )
    _git(work, "push", "-q", "origin", "HEAD:main")
    return tip


def _land_through_real_driver(
    work: Path, report: Path, command: tuple[str, ...] = ("integrate", "--no-push")
) -> tuple[int, dict]:
    env = dict(os.environ)
    env["MOLT_TEST_CONTROLLER_REPORT"] = str(report)
    name, *options = command
    result = run_guarded_test_process(
        [sys.executable, str(SCRIPT_PATH), name, "--repo", str(work), *options],
        cwd=REPO_ROOT,
        env=ProcessEnvironment(env),
        timeout=60,
    )
    assert report.is_file(), result.stdout + result.stderr
    return result.returncode, json.loads(report.read_text(encoding="utf-8"))


@pytest.mark.parametrize(
    "command",
    [("integrate", "--no-push"), ("land", "--wait")],
    ids=["integrate", "land"],
)
def test_landing_commands_run_main_pinned_controller_not_the_candidate(
    origin_and_clone, tmp_path, command
):
    _, work = origin_and_clone
    main_tip = _publish_controller_stub(work, "main")
    # The candidate changes the driver; its version must not run its own
    # landing, nor write its queue request and start its runner.
    _commit_file(
        work, "tools/molt_dev.py", _CONTROLLER_STUB.format(role="candidate"), "edit"
    )
    returncode, report = _land_through_real_driver(
        work, tmp_path / "report.json", command
    )

    assert report["role"] == "main"
    assert returncode == 41, "exec hands the landing's exit status through"
    assert report["isolated"] == 1
    controllers = controller_source.controllers_root(work / ".git")
    (root,) = controllers.iterdir()
    assert Path(report["file"]) == (root / "tools" / "molt_dev.py").resolve()
    # It runs in the environment built from main's lock, not the caller's.
    assert Path(report["prefix"]).resolve() == (root / ".venv").resolve()
    expected_argv = [
        command[0],
        "--repo",
        str(work),
        *command[1:],
        "--repo",
        str(work.resolve()),
        "--pinned-controller",
        root.name,
    ]
    if os.name == "nt":
        expected_argv.extend(["--controller-cwd", str(REPO_ROOT.resolve())])
    if os.name == "posix":
        from molt.process_spawn import ExecStateHandoff

        assert report["argv"][-2] == "--controller-state-handoff"
        handoff = ExecStateHandoff.from_json(report["argv"][-1])
        assert controller_source.source_lock_path(root) in {
            item.path for item in handoff.descriptors
        }
        assert report["argv"][:-2] == expected_argv
    else:
        assert report["argv"] == expected_argv
    record = json.loads((root / ".molt-controller.json").read_text(encoding="utf-8"))
    assert record == {
        "schema": controller_source.SCHEMA,
        "key": root.name,
        "commit": main_tip,
        "common_dir": str(work / ".git"),
        "state": "ready",
    }


def test_pinned_controller_is_reused_per_tree_and_replaced_when_main_changes(
    origin_and_clone, tmp_path
):
    _, work = origin_and_clone
    _publish_controller_stub(work, "main")
    _land_through_real_driver(work, tmp_path / "first.json")
    controllers = controller_source.controllers_root(work / ".git")
    (first,) = controllers.iterdir()
    planted = first / "tools" / "planted.txt"
    planted.write_text("reuse proof\n", encoding="utf-8")

    # A landing that changes nothing the controller runs reuses its extraction.
    _commit_file(work, "README.md", "unrelated\n", "docs")
    _git(work, "push", "-q", "origin", "HEAD:main")
    _land_through_real_driver(work, tmp_path / "second.json")
    assert planted.read_text(encoding="utf-8") == "reuse proof\n"
    assert list(controllers.iterdir()) == [first]

    # A change to main's tools tree selects a new controller.
    _commit_file(work, "tools/helper.py", "VALUE = 1\n", "tools change")
    _git(work, "push", "-q", "origin", "HEAD:main")
    _, report = _land_through_real_driver(work, tmp_path / "third.json")
    second = Path(report["file"]).parents[1]
    assert second != first.resolve() and second.parent == controllers.resolve()
    assert (second / "tools" / "helper.py").read_text(encoding="utf-8") == "VALUE = 1\n"
    assert not (second / "tools" / "planted.txt").exists()

    # Startup code is executable controller input even outside the package tree.
    startup = "# changed startup authority\n"
    _commit_file(work, "src/sitecustomize.py", startup, "Python startup change")
    _git(work, "push", "-q", "origin", "HEAD:main")
    _, report = _land_through_real_driver(work, tmp_path / "fourth.json")
    third = Path(report["file"]).parents[1]
    assert third != second and third.parent == controllers.resolve()
    assert (third / "src" / "sitecustomize.py").read_text(encoding="utf-8") == startup


# 187 s in the 2026-11-28 consumer gate: a real landing through the
# pinned controller; postsubmit runs it.
@pytest.mark.slow
def test_real_driver_lands_and_retires_a_worktree_as_pinned_controller(
    driver_origin_and_clone, tmp_path
):
    _, work = driver_origin_and_clone
    (work / "tools" / "proof_plan.toml").write_text(
        'always = ["echo controller-gate"]\n', encoding="utf-8"
    )
    _git(work, "add", "--", "tools/proof_plan.toml")
    _git(work, "commit", "-q", "--no-verify", "-m", "main driver")
    _git(work, "push", "-q", "origin", "HEAD:main")
    lane = tmp_path / "lane"
    _git(work, "worktree", "add", "-q", "-b", "lane/controller", str(lane))
    lane_tip = _commit_file(lane, "feature.txt", "landed\n", "feature")

    result = run_guarded_test_process(
        [
            sys.executable,
            str(SCRIPT_PATH),
            "integrate",
            "--repo",
            str(lane),
            "--cleanup-worktree",
        ],
        cwd=REPO_ROOT,
        env=ProcessEnvironment(os.environ),
        timeout=300,
    )
    output = result.stdout + result.stderr
    assert result.returncode == EXIT_OK, output
    events = [
        json.loads(line)
        for line in result.stdout.splitlines()
        if line.startswith('{"schema": "molt.integration-progress.v1"')
    ]
    (root,) = controller_source.controllers_root(work / ".git").iterdir()
    assert {event["controller"] for event in events} == {f"pinned:{root.name}"}
    assert events[-1]["status"] == "completed"
    assert "controller-gate" in output
    origin_main = _git(work, "ls-remote", "origin", "refs/heads/main").stdout.split()[0]
    assert origin_main == lane_tip
    assert not lane.exists(), "the controller survives the worktree it retires"


@pytest.mark.slow
def test_lane_start_and_retire_run_through_mains_controller_by_default(
    driver_origin_and_clone,
):
    """Main's pinned controller starts and retires a lane in a default shell.

    A lane start reads the controller's config/tool_releases.toml; the controller once lacked config/ and every
    lane start crashed after creating its worktree (review v2, B-1, B-2).
    The fixture cannot provision the Acorn tree or the Git hooks (it carries
    neither), so the start may report those inputs; it must record the lane.
    """
    _, work = driver_origin_and_clone
    env = dict(os.environ)
    env.pop("MOLT_RUST_COMPILER_CACHE", None)
    env["MOLT_AGENT_ID"] = "controller-test"  # every lane has an owner
    hook = work / ".git/hooks/reference-transaction"
    hook.parent.mkdir(exist_ok=True)
    hook.write_bytes((REPO_ROOT / ".githooks/reference-transaction").read_bytes())
    hook.chmod(0o755)

    def lane(*argv: str):
        result = run_guarded_test_process(
            [sys.executable, str(SCRIPT_PATH), "lane", *argv, "--repo", str(work)],
            cwd=REPO_ROOT,
            env=ProcessEnvironment(env),
            timeout=300,
        )
        output = result.stdout + result.stderr
        assert "Traceback" not in output, output
        return result.returncode, output

    returncode, output = lane(
        "start",
        "handoff",
        "--root",
        str(work.parent / "lanes"),
        "--dispatch-reason",
        "integrator_ledger",
        "--reason",
        "controller fixture",
    )
    (controller,) = controller_source.controllers_root(work / ".git").iterdir()
    assert f"pinned controller {controller.name}" in output, output
    assert returncode in {EXIT_OK, EXIT_FAIL}, output
    if returncode == EXIT_FAIL:
        # Only the inputs the fixture lacks may fail; a failed start prints
        # failures alone, so any other input's name means it failed.
        assert "the lane exists; finish provisioning" in output, output
        # The restart hint repeats this start's dispatch (HF-674).
        assert (
            "lane start handoff --dispatch-reason integrator_ledger "
            "--reason 'controller fixture'"
        ) in output, output
        assert "uv-environment:" not in output, output
    record_path = work / "logs" / "agents" / "lane-handoff" / "coordination.json"
    assert record_path.is_file(), output
    record = json.loads(record_path.read_text(encoding="utf-8"))
    assert record["status"] == "running", output
    worktree = Path(record["lane"]["worktree"])
    assert worktree.is_dir()
    assert not list((work / ".git/molt/lane-start").glob("*.creating"))
    # A suffix-matching tag must not count as an existing local branch.
    _git(work, "tag", "refs/heads/lane/unclaimed", "HEAD")
    for checkout in (work, worktree):
        denied = _git(checkout, "branch", "lane/unclaimed", check=False)
        assert denied.returncode and "no matching creation claim" in denied.stderr
    _git(work, "update-ref", "refs/heads/lane/handoff", "HEAD")
    assert not _git(work, "branch", "--list", "lane/unclaimed").stdout
    assert _git(work, "switch", "-c", "manual", check=False).returncode
    claims = work / ".git/molt/lane-start"
    events = (claims / "creation.log").read_text(encoding="utf-8")
    assert " admitted " in events and " refused " in events
    # Stop between the Git transaction and publication of the record.
    base = record["lane"]["base_commit"]
    pending = claims / "lost.creating"
    pending.write_text(
        f"token {base} refs/heads/lane/lost\n"
        + json.dumps(
            {
                "agent": record["agent"],
                "lane": {
                    "creation_id": "token",
                    "branch": "lane/lost",
                    "worktree": str(worktree.parent / "slot-02"),
                    "base_commit": base,
                },
                "status": "blocked",
                "dispatch": record["dispatch"],
            }
        ),
        encoding="utf-8",
    )
    code, refusal = lane(
        "start",
        "third",
        "--separate",
        "--root",
        str(worktree.parent),
        "--dispatch-reason",
        "integrator_ledger",
        "--reason",
        "same worker",
    )
    assert code and "holds 2 open lanes" in refusal and "lane/lost" in refusal, refusal
    assert pending.exists() and not _git(work, "branch", "--list", "lane/third").stdout
    damaged = json.loads(pending.read_text(encoding="utf-8").split("\n", 1)[1])
    damaged["dispatch"] = {}
    pending.write_text(
        f"token {base} refs/heads/lane/lost\n" + json.dumps(damaged), encoding="utf-8"
    )
    code, refusal = lane("dispatch", "--plan")
    assert code and "cannot read interrupted" in refusal, refusal
    pending.unlink()

    # A live landing in the lane's checkout stops its retirement first.
    before = record_path.read_bytes()
    with molt_dev.landing_checkout_lease(worktree):
        code, refusal = lane("retire", "handoff")
    assert code and "landing works in" in refusal, refusal
    assert worktree.is_dir() and record_path.read_bytes() == before

    returncode, output = lane("retire", "handoff")
    assert returncode == EXIT_OK, output
    assert f"pinned controller {controller.name}" in output, output
    assert worktree.name == "slot-01"
    assert not worktree.exists()
    assert (
        f"worktree {worktree.resolve()}"
        not in _git(work, "worktree", "list", "--porcelain").stdout.splitlines()
    )
    assert _git(work, "branch", "--list", "lane/handoff").stdout.strip() == ""
    record = json.loads(record_path.read_text(encoding="utf-8"))
    assert record["status"] == "landed"


def test_a_record_without_its_lane_branch_claims_no_slot(tmp_path: Path) -> None:
    """HF-1104: a lane that ended outside `lane retire` left a running record."""
    from tools import molt_dev_lanes as lanes
    from tools.coordination_records import CoordinationRecord

    pool = tmp_path / "worktrees"
    first, second = (lanes.lane_slot_path(pool, index) for index in (1, 2))

    def claim(path: Path) -> CoordinationRecord:
        lane = {"branch": "lane/gone", "worktree": str(first)}
        return CoordinationRecord(
            "lane-gone", path, {"status": "running", "lane": lane}
        )

    def chosen(record: CoordinationRecord, branches: frozenset[str]) -> Path:
        slot, reused = lanes._choose_slot(
            [],
            pool,
            (),
            preferred_repo=tmp_path,
            records=[record],
            lane_branches=branches,
        )
        assert not reused
        return slot

    published = claim(tmp_path / "logs/agents/lane-gone/coordination.json")
    assert chosen(published, frozenset()) == first
    assert chosen(published, frozenset({"lane/gone"})) == second
    # A start that has not created its branch yet keeps the slot it chose.
    assert chosen(claim(tmp_path / "lane-start/gone.creating"), frozenset()) == second


def test_lane_refuses_a_scratch_holder_before_fetch(
    origin_and_clone: tuple[Path, Path], tmp_path: Path
) -> None:
    from tools import molt_dev_lanes as lanes

    _, work = origin_and_clone
    main = work.rename(tmp_path / "molt-src")
    pool, scratch = tmp_path / "worktrees", tmp_path / "scratch"
    pool.mkdir()
    _git(main, "worktree", "add", "-b", "lane/draft", str(scratch))
    (pool / "escape").symlink_to(scratch, target_is_directory=True)
    for command in (
        [
            "start",
            "draft2",
            "--root",
            str(pool / "escape"),
            "--owner",
            "test",
            "--candidate-controller",
        ],
        ["dispatch", "draft", "--adopt", "test"],
    ):
        args = molt_dev.build_parser().parse_args(
            ["lane", *command, "--repo", str(main), "--remote", "absent"]
        )
        with pytest.raises(lanes.DriverError, match="outside.*worktrees"):
            args.func(args)
    assert not _git(main, "branch", "--list", "lane/draft2").stdout
    holder = pool / "nested" / "recovered"
    holder.parent.mkdir()
    _git(main, "worktree", "move", str(scratch), str(holder))
    assert (
        lanes._adoption_holder(molt_dev.Git(main), main, "lane/draft").path
        == holder.resolve()
    )


def test_published_lane_survives_failure_reporting_progress(
    driver_origin_and_clone: tuple[Path, Path], monkeypatch: pytest.MonkeyPatch
) -> None:
    from tools import agent_coordination, molt_dev_lanes

    _, work = driver_origin_and_clone
    publish = agent_coordination.write_json

    def fail_after_publication(path: Path, payload: dict[str, object]) -> None:
        publish(path, payload)
        if path.name == "coordination.json":
            raise OSError("progress unavailable")

    monkeypatch.setattr(agent_coordination, "write_json", fail_after_publication)
    args = molt_dev.build_parser().parse_args(
        [
            "lane",
            "start",
            "published",
            "--repo",
            str(work),
            "--candidate-controller",
            "--owner",
            "writer",
            "--root",
            str(work.parent / "lanes"),
            "--dispatch-reason",
            "integrator_ledger",
            "--reason",
            "test publication",
        ]
    )
    with pytest.raises(molt_dev_lanes.DriverError, match="coordination changed"):
        molt_dev_lanes.cmd_lane_start(args)
    record = json.loads(
        (work / "logs/agents/lane-published/coordination.json").read_bytes()
    )
    cwd = Path(record["lane"]["worktree"])
    assert _git(cwd, "branch", "--show-current").stdout.strip() == "lane/published"
    assert not (work / ".git/molt/lane-start/published.creating").exists()


def test_main_without_a_controller_refuses_before_any_gate(
    origin_and_clone: tuple[Path, Path],
) -> None:
    _, work = origin_and_clone
    env = dict(os.environ)
    result = run_guarded_test_process(
        [
            sys.executable,
            str(SCRIPT_PATH),
            "integrate",
            "--repo",
            str(work),
            "--no-push",
        ],
        cwd=REPO_ROOT,
        env=ProcessEnvironment(env),
        timeout=60,
    )
    assert result.returncode == EXIT_FAIL
    assert "git rev-parse" in result.stdout + result.stderr
    assert "integration-policy" not in result.stdout, "no gate may run"
    assert not (work / ".git" / "molt" / "controllers").exists()


def test_pinned_controller_claim_must_match_this_process(drv, origin_and_clone):
    _, work = origin_and_clone
    key = "0" * 32
    with pytest.raises(DriverError, match="has no record"):
        drv.cmd_integrate(_integrate_ns(drv, repo=str(work), pinned_controller=key))
    record = (
        controller_source.controllers_root(work / ".git")
        / key
        / ".molt-controller.json"
    )
    record.parent.mkdir(parents=True)
    record.write_text("{}\n", encoding="utf-8")
    with pytest.raises(DriverError, match="has no record for this driver source"):
        drv.cmd_integrate(_integrate_ns(drv, repo=str(work), pinned_controller=key))


def test_controller_retention_keeps_recent_and_retires_idle(tmp_path):
    from tools import controller_source, molt_dev_storage as storage

    now = 10_000_000.0
    day = 24 * 3600.0
    entries = {}
    artifact = tmp_path / "data"
    artifact.mkdir()
    directory = storage_path(
        tmp_path,
        "controllers",
        {"MOLT_EXT_ROOT": str(artifact)},
        common_dir=tmp_path / ".git",
    )
    directory.mkdir(parents=True)

    def entry(name: str, age: float) -> Path:
        key = hashlib.sha256(name.encode()).hexdigest()[:32]
        root = directory / key
        entries[name] = root
        root.mkdir()
        record = root / controller_source.RECORD_NAME
        record.write_text(
            json.dumps(
                {
                    "schema": controller_source.SCHEMA,
                    "key": key,
                    "commit": "1" * 40,
                    "common_dir": str(tmp_path / ".git"),
                    "state": "ready",
                }
            ),
            encoding="utf-8",
        )
        os.utime(record, (now - age, now - age))
        return root

    current = entry("current", 5 * day)
    entry("recent-a", 10)
    entry("recent-b", 20)
    entry("old-a", 2 * day)
    entry("old-b", 3 * day)
    entry("old-c", 4 * day)
    storage.retire_idle_controllers(directory, current=current, now=now)
    # KEEP=4 counts the current controller; older entries go once idle a day.
    assert sorted(name for name, path in entries.items() if path.exists()) == [
        "current",
        "old-a",
        "recent-a",
        "recent-b",
    ]

    for index in range(4):
        entry(f"busy-{index}", 60.0 * (index + 1))
    storage.retire_idle_controllers(directory, current=current, now=now)
    # Entries beyond KEEP stay while used within the idle window.
    assert {name for name, path in entries.items() if path.exists()} >= {
        "busy-0",
        "busy-1",
        "busy-2",
        "busy-3",
        "recent-a",
        "recent-b",
    }
    assert not entries["old-a"].exists()


def _controller_source_fixture(tmp_path, key="a" * 32):
    from tools import controller_source

    artifact = tmp_path / "artifacts"
    artifact.mkdir(parents=True, exist_ok=True)
    root = (
        storage_path(
            tmp_path,
            "controllers",
            {"MOLT_EXT_ROOT": str(artifact)},
            common_dir=tmp_path / ".git",
        )
        / key
    )
    root.mkdir(parents=True)
    (root / controller_source.RECORD_NAME).write_text(
        json.dumps(
            {
                "schema": controller_source.SCHEMA,
                "key": key,
                "commit": "1" * 40,
                "common_dir": str(tmp_path / ".git"),
                "state": "ready",
            }
        ),
        encoding="utf-8",
    )
    return controller_source.Controller(key=key, root=root.resolve())


def test_controller_source_use_excludes_aged_retirement_and_staging(
    tmp_path, monkeypatch
):
    from tools import controller_source, molt_dev_storage as storage

    selected = _controller_source_fixture(tmp_path)
    staging = selected.root.with_name(
        controller_source.STAGING_PREFIX + selected.key + "-fixture"
    )
    staging.mkdir()
    (staging / "partial-source").write_bytes(b"not published")
    owned_staging = selected.root.with_name(
        controller_source.STAGING_PREFIX + selected.key + "-owned"
    )
    owned_staging.mkdir()
    marker = json.loads(
        (selected.root / controller_source.RECORD_NAME).read_text(encoding="utf-8")
    )
    marker["state"] = "preparing"
    (owned_staging / controller_source.RECORD_NAME).write_text(
        json.dumps(marker), encoding="utf-8"
    )
    monkeypatch.setattr(storage, "CONTROLLER_KEEP", 1)
    now = time.time()
    old = now - 2 * storage.CONTROLLER_IDLE_S
    with controller_source.controller_source_use(selected):
        os.utime(selected.root / controller_source.RECORD_NAME, (old, old))
        os.utime(staging, (old, old))
        os.utime(owned_staging / controller_source.RECORD_NAME, (old, old))
        storage.retire_idle_controllers(selected.root.parent, current=tmp_path, now=now)
        assert selected.driver.parent.parent.is_dir()
        assert (staging / "partial-source").read_bytes() == b"not published"
        assert owned_staging.exists()
    storage.retire_idle_controllers(selected.root.parent, current=tmp_path, now=now)
    assert not selected.root.exists()
    assert not owned_staging.exists()
    assert staging.exists(), "unpublished preimages require explicit reconciliation"


def test_controller_source_publishes_committed_policy_without_environment(
    origin_and_clone, monkeypatch
):
    from tools import controller_source, molt_dev_controller as controller
    from tools import molt_dev_storage as storage
    from molt.file_locks import _try_acquire_file_lock

    _, work = origin_and_clone
    for path in controller_source.CONTROLLER_PATHS:
        target = work / path
        if path in {"tools", "src/molt", "config", "tests/findings"}:
            target /= "source.txt"
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text("published source\n", encoding="utf-8")
    _git(work, "add", "--", *controller_source.CONTROLLER_PATHS)
    _git(work, "commit", "-q", "--no-verify", "-m", "published source fixture")
    commit = _git(work, "rev-parse", "HEAD").stdout.strip()
    (work / "tools/source.txt").write_text("dirty caller\n", encoding="utf-8")
    monkeypatch.setattr(
        controller,
        "_sync_environment",
        lambda *_: pytest.fail("source acquisition synced uv"),
    )
    monkeypatch.setattr(
        storage,
        "retire_idle_controllers",
        lambda *a, **kw: pytest.fail("source acquisition swept controllers"),
    )
    with controller_source.controller_source(work, work / ".git", commit) as selected:
        assert (selected.root / "tools/source.txt").read_text(
            encoding="utf-8"
        ) == "published source\n"
        assert not (selected.root / controller.ENVIRONMENT_NAME).exists()
        assert (
            _try_acquire_file_lock(controller_source.source_lock_path(selected.root))
            is None
        )
    assert (work / "tools/source.txt").read_text(encoding="utf-8") == "dirty caller\n"

    # A committed change to a controller input must have no authority over
    # either arm of its own comparison. Only the transport tip advances.
    from tools import trunk_loop

    tip = _commit_file(work, "tools/source.txt", "candidate policy\n", "change policy")
    with controller_source.controller_source(work, work / ".git", commit) as selected:
        monkeypatch.setattr(
            controller_source,
            "__file__",
            str(selected.root / "tools/controller_source.py"),
        )
        for subject in (tip, commit):
            transport, judge = trunk_loop._launch_sources(
                work, subject, integration=True
            )
            assert transport == tip
            assert judge == commit
            assert (
                _git(work, "show", f"{judge}:tools/source.txt").stdout
                == "published source\n"
            )
        assert trunk_loop._launch_sources(work, tip, integration=False) == (tip, tip)


def test_pinned_controller_tree_imports_the_landing_receipt_closure(
    tmp_path: Path,
) -> None:
    """The receipt step runs inside the extracted controller with ``python -I``.

    Extract this checkout's committed controller paths exactly as a landing
    does and import the modules ``land --fast`` loads after its gates pass.
    A driver module outside CONTROLLER_PATHS fails here instead of after a
    landing's gates (2026-11-09: tests.findings, imported through the
    crate-test gate's suite-honesty check).
    """
    from tools import controller_source

    archive = tmp_path / "controller.tar"
    extracted = _run_fast_captured_command(
        [
            "git",
            "archive",
            "--format=tar",
            "-o",
            str(archive),
            "HEAD",
            "--",
            *controller_source.CONTROLLER_PATHS,
        ],
        cwd=REPO_ROOT,
    )
    assert extracted.returncode == 0, extracted.stderr
    root = tmp_path / "controller"
    root.mkdir()
    with tarfile.open(archive) as tar:
        tar.extractall(root, filter="data")
    # No site processing: the checkout's editable binding must not supply
    # ``molt`` or ``tests``. Third-party packages come from this environment.
    probe = (
        "import sys; sys.path[:0] = [sys.argv[1] + '/src', sys.argv[1]]; "
        "sys.path.append(sys.argv[2]); "
        "import tools.molt_dev_land_fast, tools.check_changed_crate_tests"
    )
    purelib = sysconfig.get_paths()["purelib"]
    result = run_guarded_test_process(
        [sys.executable, "-I", "-S", "-c", probe, str(root), purelib],
        cwd=tmp_path,
        env=ProcessEnvironment(dict(os.environ)),
        timeout=60,
    )
    assert result.returncode == 0, result.stdout + result.stderr


@pytest.mark.host("posix", "POSIX controller uses process-preserving exec")
def test_controller_exec_retains_source_without_an_extra_process(tmp_path):
    from tools import controller_source
    from tests.process_guard_common import run_custody_subject_process

    selected = _controller_source_fixture(tmp_path)
    selected.driver.parent.mkdir()
    lock_path = controller_source.source_lock_path(selected.root)
    selected.driver.write_text(
        "import fcntl, os, sys\n"
        f"with open({str(lock_path)!r}, 'rb') as lock:\n"
        "    try: fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)\n"
        "    except BlockingIOError: pass\n"
        "    else: raise AssertionError('controller source lease lost across exec')\n"
        "assert os.getpid() == int(os.environ['EXPECTED_CONTROLLER_PID'])\n"
        "raise SystemExit(7)\n",
        encoding="utf-8",
    )
    code = (
        "import os, sys\nfrom pathlib import Path\n"
        "from tools import controller_source, molt_dev_controller as controller\n"
        "controller.venv_python = lambda _: Path(sys.executable)\n"
        "os.environ['EXPECTED_CONTROLLER_PID'] = str(os.getpid())\n"
        f"controller.run_controller(controller_source.Controller({selected.key!r}, Path({str(selected.root)!r})), [], repo=Path.cwd())\n"
    )
    result = run_custody_subject_process(
        [sys.executable, "-B", "-c", code],
        cwd=REPO_ROOT,
        env={
            **os.environ,
            "PYTHONPATH": os.pathsep.join((str(REPO_ROOT / "src"), str(REPO_ROOT))),
        },
        capture_output=True,
        text=True,
        timeout=30,
    )
    assert result.returncode == 7, result.stderr


def test_detached_controller_worker_retains_source_through_terminal_publication(
    tmp_path, monkeypatch
):
    from tools import controller_source
    from molt.file_locks import _try_acquire_file_lock

    selected = _controller_source_fixture(tmp_path)
    state = tmp_path / "worker"
    state.mkdir()
    payload = state / "worker.json"
    payload.write_text(
        json.dumps(
            {
                "argv": [sys.executable, "-B", "-c", "raise SystemExit(9)"],
                "cwd": str(Path.cwd()),
                "use_token": "c" * 32,
                "controller": {"key": selected.key, "root": str(selected.root)},
            }
        ),
        encoding="utf-8",
    )
    monkeypatch.setattr(detached_execution, "_REPO_ROOT", selected.root)
    real_write = detached_execution._atomic_write_text
    observed = []
    (state / "run.log").write_text("startup diagnostic retained\n", encoding="utf-8")

    def write(path, value):
        if path.name == "rc":
            assert (
                _try_acquire_file_lock(
                    controller_source.source_lock_path(selected.root)
                )
                is None
            )
            observed.append(value)
        return real_write(path, value)

    monkeypatch.setattr(detached_execution, "_atomic_write_text", write)
    assert (
        detached_execution._detached_worker_main(payload, controller_required=True) == 0
    )
    assert observed == ["9"]
    assert (state / "state-use-ready.json").is_file()
    assert (
        (state / "run.log")
        .read_text(encoding="utf-8")
        .startswith("startup diagnostic retained\n")
    )
    from molt.file_locks import _release_file_lock

    handle = _try_acquire_file_lock(controller_source.source_lock_path(selected.root))
    assert handle is not None
    _release_file_lock(handle)


def test_detached_controller_worker_rejects_source_substitution_before_ready(
    tmp_path, monkeypatch
):

    selected = _controller_source_fixture(tmp_path)
    state = tmp_path / "worker"
    state.mkdir()
    payload = state / "worker.json"
    payload.write_text(
        json.dumps(
            {
                "argv": ["must-not-run"],
                "cwd": str(Path.cwd()),
                "use_token": "c" * 32,
                "controller": {"key": "b" * 32, "root": str(selected.root)},
            }
        ),
        encoding="utf-8",
    )
    monkeypatch.setattr(detached_execution, "_REPO_ROOT", selected.root)
    monkeypatch.setattr(
        detached_execution,
        "_exec_wait_rc",
        lambda *a: pytest.fail("substituted source ran a child"),
    )
    assert (
        detached_execution._detached_worker_main(payload, controller_required=True) == 0
    )
    assert not (state / "state-use-ready.json").exists()
    assert (state / "rc").read_text(encoding="utf-8") == "126"


def test_detached_preentry_failure_keeps_startup_trace(tmp_path):

    selected = _controller_source_fixture(tmp_path)
    entry = selected.root / "tools" / "detached_execution.py"
    entry.parent.mkdir(parents=True, exist_ok=True)
    entry.write_text(
        "raise RuntimeError('independent failure before worker entry')\n",
        encoding="utf-8",
    )
    state = tmp_path / "failed-startup"
    with pytest.raises(DriverError, match="worker exited 1"):
        detached_execution.launch_detached(
            state,
            ["must-not-run"],
            cwd=selected.root,
            environment=dict(os.environ),
            controller=selected,
        )
    assert not (state / "state-use-ready.json").exists()
    if os.name == "posix":
        assert (state / "rc").read_text(encoding="utf-8") == "1"
    diagnostic = (state / "run.log").read_text(encoding="utf-8")
    assert "Traceback" in diagnostic
    assert "independent failure before worker entry" in diagnostic


def test_detached_published_source_survives_caller_removal_and_idle_retention(
    tmp_path, driver_seed, monkeypatch
):
    from tools import controller_source, molt_dev_storage as storage

    selected = _controller_source_fixture(tmp_path)
    copy_driver_trees(selected.root, seed=driver_seed)
    caller = tmp_path / "caller"
    caller.mkdir()
    poison = caller / "tools"
    poison.mkdir()
    (poison / "__init__.py").write_text(
        "raise AssertionError('caller PYTHONPATH entered immutable supervisor')\n",
        encoding="utf-8",
    )
    release, ready = tmp_path / "release", tmp_path / "child-ready"
    code = (
        "from pathlib import Path\nimport time\n"
        f"Path({str(ready)!r}).touch()\n"
        f"release=Path({str(release)!r})\n"
        f"deadline=time.monotonic()+{_HANG_BOUND_S}\n"
        "while not release.exists() and time.monotonic()<deadline: time.sleep(.02)\n"
        "assert release.exists(), 'test release deadline'\n"
    )
    state = tmp_path / "maintenance"
    with controller_source.controller_source_use(selected):
        detached_execution.launch_detached(
            state,
            [sys.executable, "-I", "-B", "-c", code],
            cwd=selected.root,
            environment={**os.environ, "PYTHONPATH": str(caller)},
            controller=selected,
        )
    try:
        shutil.rmtree(caller)
        deadline = time.monotonic() + _HANG_BOUND_S
        while not ready.exists() and time.monotonic() < deadline:
            time.sleep(0.02)
        assert ready.exists(), (state / "run.log").read_text(encoding="utf-8")
        # Every timestamp is deliberately stale: only real OS source use may
        # keep this controller while the detached command remains alive.
        now = time.time()
        old = now - 2 * storage.CONTROLLER_IDLE_S
        os.utime(selected.root / controller_source.RECORD_NAME, (old, old))
        monkeypatch.setattr(storage, "CONTROLLER_KEEP", 1)
        storage.retire_idle_controllers(selected.root.parent, current=tmp_path, now=now)
        assert selected.driver.exists()
    finally:
        release.touch()
        deadline = time.monotonic() + _HANG_BOUND_S
        while not (state / "rc").exists() and time.monotonic() < deadline:
            time.sleep(0.02)
    assert (state / "rc").read_text(encoding="utf-8") == "0"
    # Terminal publication precedes source-handle release by a few instructions.
    deadline = time.monotonic() + _HANG_BOUND_S
    while selected.root.exists() and time.monotonic() < deadline:
        storage.retire_idle_controllers(
            selected.root.parent, current=tmp_path, now=time.time()
        )
        time.sleep(0.02)
    assert not selected.root.exists()


# --------------------------------------------------------------------------
# Landing queue: batches, bisection, conflicts and races
# --------------------------------------------------------------------------


@pytest.mark.parametrize("separate_git_dir", [False, True])
def test_queue_sandbox_excludes_dirty_primary_cargo_configuration(
    tmp_path: Path,
    drv: ModuleType,
    separate_git_dir: bool,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from molt.rust_toolchain import cargo_configuration_paths
    from tools import molt_dev_queue as queue

    artifacts = tmp_path / "artifacts"
    artifacts.mkdir()
    monkeypatch.setenv("MOLT_EXT_ROOT", str(artifacts))
    primary = tmp_path / "molt-src"
    _init_repo(primary)
    candidate_config = '[env]\nQUEUE_CONFIGURATION = "candidate"\n'
    tip = _commit_file(
        primary, ".cargo/config.toml", candidate_config, "candidate config"
    )
    if separate_git_dir:
        _git(
            primary, "init", "-q", "--separate-git-dir", str(tmp_path / "git metadata")
        )
    common = drv._git_common_directory(primary)
    assert common is not None
    primary_config = primary / ".cargo" / "config.toml"
    primary_config.write_text(
        '[env]\nQUEUE_CONFIGURATION = "dirty-primary"\n', encoding="utf-8"
    )
    paths = queue.queue_paths(primary)
    assert paths.root == common / "molt" / "landing-queue"
    assert paths.runner_lock == paths.root / "runner.lock"
    assert paths.sandbox.is_relative_to(artifacts)
    assert not paths.sandbox.is_relative_to(primary)
    sandbox = queue._sandbox_git(paths.sandbox, drv.Git(primary), tip)
    assert sandbox.repo == paths.sandbox.resolve()
    assert queue._sandbox_git(paths.sandbox, drv.Git(primary), tip).repo == sandbox.repo
    local_config = sandbox.repo / ".cargo" / "config.toml"
    environment = {"CARGO_HOME": str(tmp_path / "cargo-home")}
    assert primary_config in cargo_configuration_paths(primary, environment)
    selected = cargo_configuration_paths(sandbox.repo, environment)
    assert local_config in selected
    assert primary_config not in selected, (
        "dirty primary Cargo config is not a candidate input"
    )
    assert local_config.read_text(encoding="utf-8") == candidate_config
    assert "dirty-primary" in primary_config.read_text(encoding="utf-8")
    linked = tmp_path / "linked source"
    _git(primary, "worktree", "add", "--detach", "-q", str(linked), tip)
    assert queue.queue_paths(linked) == paths
    assert queue.queue_paths(sandbox.repo) == paths


@pytest.mark.parametrize(
    "name",
    [
        "primary Ω with spaces",
        pytest.param(
            "primary Ω\nwith newline ",
            marks=pytest.mark.host("non_windows", "POSIX filename newline"),
        ),
        pytest.param(
            "primary\rwith\r\ncarriage return ",
            marks=pytest.mark.host("non_windows", "POSIX filename CR"),
        ),
        pytest.param(
            os.fsdecode(b"primary-\xff"),
            marks=pytest.mark.skipif(
                os.name == "nt" or sys.platform == "darwin",
                reason="host filesystem requires Unicode path components",
            ),
        ),
    ],
)
def test_main_worktree_preserves_opaque_git_path(
    tmp_path: Path, drv: ModuleType, name: str, monkeypatch: pytest.MonkeyPatch
) -> None:
    from tools import molt_dev_queue as queue

    artifacts = tmp_path / "artifacts"
    artifacts.mkdir()
    monkeypatch.setenv("MOLT_EXT_ROOT", str(artifacts))
    primary = tmp_path / name
    _init_repo(primary)
    tip = _commit_file(primary, "source.txt", "source\n", "base")
    linked = tmp_path / "linked"
    _git(primary, "worktree", "add", "--detach", "-q", str(linked), tip)
    assert drv._main_worktree(drv.Git(linked)) == primary.resolve()
    paths = queue.queue_paths(linked)
    assert paths == queue.queue_paths(primary)
    assert paths.sandbox.is_relative_to(artifacts)
    assert queue._sandbox_git(paths.sandbox, drv.Git(linked), tip).repo == paths.sandbox


def test_queue_refuses_an_unresolved_primary_checkout(tmp_path, drv, monkeypatch):
    from tools import molt_dev_queue as queue

    _init_repo(tmp_path)
    _commit_file(tmp_path, "source.txt", "source\n", "base")
    monkeypatch.setattr(drv, "_main_worktree", lambda git: None)
    with pytest.raises(DriverError, match="cannot resolve the primary checkout"):
        queue.queue_paths(tmp_path)


def _record_red_gate(work: Path, gate: SelectedGate) -> None:
    from tools import molt_dev_queue as queue

    evidence = queue.queue_paths(work).evidence
    evidence.mkdir(parents=True, exist_ok=True)
    commit = _remote_main(work)
    (evidence / f"{commit}.postsubmit-result.json").write_text(
        json.dumps(
            {
                "schema": queue.POSTSUBMIT_SCHEMA,
                "status": "red",
                "finished_at": "2026-12-19T01:00:00+00:00",
                "commit": commit,
                "failures": [failed_gate(gate).record()],
            }
        ),
        encoding="utf-8",
    )


def _counting_policy(work: Path, counter: Path, check: str = "true") -> None:
    """main's gate policy: each run appends one line, then runs `check`."""
    (work / "tools" / "proof_plan.toml").write_text(
        f"always = [{json.dumps(f'echo run >> {shlex.quote(str(counter))} && {check}')}]\n",
        encoding="utf-8",
    )
    _git(work, "add", "--", "tools/proof_plan.toml")
    _git(work, "commit", "-q", "--no-verify", "-m", "counting gate")
    _git(work, "push", "-q", "origin", "HEAD:main")


def _lane(work: Path, name: str, files: dict[str, str]) -> str:
    # An ordinary source checkout; managed lane custody is exercised by
    # test_molt_dev_lanes using lane start and its real coordination owner.
    lane = work.parent / f"lane-{name}"
    _git(work, "fetch", "-q", "origin")
    _git(work, "worktree", "add", "-q", "-b", f"codex/{name}", str(lane), "origin/main")
    for rel, content in files.items():
        tip = _commit_file(lane, rel, content, f"lane {name}: {rel}")
    return tip


def _enqueue(drv, work: Path, *heads: str):
    from tools import molt_dev_queue as queue

    paths = queue.queue_paths(work)
    return paths, [
        queue.enqueue(paths, head=head, worktree=work, branch=None) for head in heads
    ]


def _run_queue(drv, work: Path) -> int:
    from unittest.mock import patch
    from tools import molt_dev_queue as queue

    args = drv.build_parser().parse_args(
        ["queue", "run", "--repo", str(work), "--candidate-controller"]
    )
    # Tiny repositories model candidate/bisection behavior without a controller
    # distribution or postsubmit workload. Keep the real health/CAS transition,
    # and stub its executor boundary as the dedicated health controls do.
    with (
        patch.object(queue, "_run_postsubmit_gates", return_value=()),
        patch.object(
            queue,
            "run_from_pinned_controller",
            side_effect=lambda next_args, _argv: next_args.func(next_args),
        ),
    ):
        return args.func(args)


def _statuses(paths, requests) -> list[str]:
    from tools import molt_dev_queue as queue

    return [queue.read_result(paths, request.id)["status"] for request in requests]


def _origin_tree(work: Path) -> set[str]:
    _git(work, "fetch", "-q", "origin")
    return set(_git(work, "ls-tree", "-r", "--name-only", "origin/main").stdout.split())


def test_queue_lands_ready_lanes_in_one_batch_with_one_gate_run(
    drv: ModuleType, origin_and_clone: tuple[Path, Path], tmp_path: Path
) -> None:
    from tools import molt_dev_queue as queue

    _, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    _counting_policy(work, counter, check="test -f repair.txt")
    heads = [_lane(work, name, {f"{name}.py": f"{name} = 1\n"}) for name in "abc"]
    paths, requests = _enqueue(drv, work, *heads)

    # A failed batch left a singleton. A repair arrived before its turn.
    queue._write_plan(paths, [[requests[0].id]])
    repair = _commit_file(work.parent / "lane-a", "repair.txt", "ok\n", "repair")
    requests.append(queue.enqueue(paths, head=repair, worktree=work, branch=None))
    assert _run_queue(drv, work) == EXIT_OK

    assert _statuses(paths, requests) == ["landed"] * len(requests)
    assert counter.read_text(encoding="utf-8").splitlines() == ["run"]
    assert {"a.py", "b.py", "c.py"} <= _origin_tree(work)

    landed = {queue.read_result(paths, r.id)["landed"] for r in requests}
    assert landed == {_git(work, "rev-parse", "origin/main").stdout.strip()}
    assert queue.pending(paths) == [] and not paths.plan.exists()


@pytest.mark.host("non_windows", "POSIX Git hook")
def test_queue_reuses_exact_batch_after_publication_is_rejected(
    drv: ModuleType, origin_and_clone: tuple[Path, Path], tmp_path: Path
) -> None:
    from tools import landing_receipt, molt_dev_queue as queue

    origin, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    _publish_policy(
        work,
        _try_run_policy(counter, try_gate=f"echo try >> {shlex.quote(str(counter))}"),
    )
    base = _remote_main(work)
    head = _lane(work, "retry", {"feature.py": "value = 1\n"})
    tree = _git(work, "rev-parse", f"{head}^{{tree}}").stdout.strip()
    paths, requests = _enqueue(drv, work, head)
    hook = origin / "hooks" / "pre-receive"
    hook.write_text("#!/bin/sh\nexit 1\n", encoding="utf-8")
    hook.chmod(0o755)

    with pytest.raises(PublicationUnconfirmed, match="PUSH NOT CONFIRMED"):
        _run_queue(drv, work)

    assert _remote_main(work) == base
    assert queue.pending(paths) == requests
    assert queue.tested_receipt(paths, requests) == (tree, base)
    assert sorted(counter.read_text(encoding="utf-8").splitlines()) == [
        "batch",
        "static",
        "try",
    ]
    # The prior receipt exists but cannot be carried by a different tree on
    # the same base. Use the actual base commit as an independently known tree.
    args = argparse.Namespace(carry_tree=tree, carry_base=base)
    assert drv._carry_prior_gates(drv.Git(work), work, args, base, base) is None

    hook.unlink()
    assert _run_queue(drv, work) == EXIT_OK

    assert _statuses(paths, requests) == ["landed"]
    assert "feature.py" in _origin_tree(work)
    assert sorted(counter.read_text(encoding="utf-8").splitlines()) == [
        "batch",
        "static",
        "static",
        "try",
    ]
    receipt = landing_receipt.read_receipt(
        drv._git_common_directory(work), tree=tree, base=base
    )
    assert receipt is not None
    assert sum(gate.get("carried_from_base") == base for gate in receipt["gates"]) == 2


@pytest.mark.parametrize("red_main", [False, True])
def test_queue_lands_runnable_gates_with_absent_declared_toolchain(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    red_main: bool,
) -> None:
    from tools import landing_receipt

    _, work = origin_and_clone
    counter = tmp_path / "runnable.txt"
    forbidden = tmp_path / "deferred-must-not-run.txt"
    _counting_policy(work, counter)
    policy = (
        (work / "tools/proof_plan.toml").read_text(encoding="utf-8")
        + f"""
[[toolchain_policy]]
name = "absent-shell"
executable = "molt-hf629-no-such-shell"
version_pattern = ".*"
setup_value = "absent shell package"
setup_evidence = ["host::install absent shell"]
[[matrix_cell]]
id = "shell-cell"
[[command]]
id = "shell-command"
cell = "shell-cell"
toolchains = ["absent-shell"]
[[rule]]
name = "foreign-shell"
precheck = true
globs = ["**"]
gates = [{json.dumps("echo forbidden > " + shlex.quote(str(forbidden)))}]
toolchains = ["absent-shell"]
"""
    )
    _commit_file(work, "tools/proof_plan.toml", policy, "declared absent shell")
    _git(work, "push", "-q", "origin", "HEAD:main")
    if red_main:
        base = _remote_main(work)
        _lane(work, "red", {"value.py": "VALUE = 1\n"})
        lane = work.parent / "lane-red"
        _record_red_gate(
            work, SelectedGate(f"echo run >> {shlex.quote(str(counter))} && true", ())
        )
        # An unplaced gate cannot certify a repair, even if the other gates pass.
        tree = _git(lane, "rev-parse", "HEAD^{tree}").stdout.strip()
        common = drv._git_common_directory(lane)
        assert _land_fast(drv, lane, "--subject", "Land the red repair") == EXIT_FAIL
        assert _remote_main(work) == base
        assert landing_receipt.read_receipt(common, tree=tree, base=base) is None
        captured = capsys.readouterr()
        diagnostic = captured.out + captured.err
        assert "toolchain absent-shell" in diagnostic
        assert "proof cell shell-cell" in diagnostic
        assert counter.read_text(encoding="utf-8").splitlines() == ["run"]
        assert not forbidden.exists()
        return
    heads = [
        _lane(work, name, {name + ".py": "VALUE = 1\n"}) for name in ("one", "two")
    ]
    paths, requests = _enqueue(drv, work, *heads)
    assert _run_queue(drv, work) == EXIT_OK
    assert _statuses(paths, requests) == ["landed", "landed"]
    assert counter.read_text(encoding="utf-8").splitlines() == ["run"]
    assert not forbidden.exists()
    captured = capsys.readouterr()
    diagnostic = captured.out + captured.err
    assert "deferred (unproven here)" in diagnostic
    assert "toolchain absent-shell" in diagnostic
    assert "runs in:" in diagnostic
    receipts = list(paths.evidence.rglob("prerequisites.json"))
    assert receipts
    records = [json.loads(path.read_text(encoding="utf-8")) for path in receipts]
    assert any(
        record["deferred"][0]["missing"]
        == [{"kind": "toolchain", "name": "absent-shell"}]
        for record in records
        if record["deferred"]
    )


@pytest.mark.parametrize(
    "provider", ["absent", "present", "wrong-version", "probe-error"]
)
def test_gate_prerequisite_resolution_distinguishes_absence_from_invalid_provider(
    tmp_path, monkeypatch, provider
):
    from tools import proof_plan
    from tools.molt_dev_policy import Deferred, Prerequisite, PrerequisiteKind, Runnable

    executable = "molt-hf629-no-such-tool" if provider == "absent" else "git"
    pattern = "^never-a-git-version$" if provider == "wrong-version" else ".*"
    config = GateConfig.parse(
        f'''
always = ["git --version"]
always_toolchains = ["selected-tool"]
[[toolchain_policy]]
name = "selected-tool"
executable = "{executable}"
version_args = ["--version"]
version_pattern = "{pattern}"
setup_value = "git package"
setup_evidence = ["host::install git"]
[[toolchain_policy]]
name = "unselected-package"
node_package = "missing"
package_lock = "unselected/missing-lock"
[[matrix_cell]]
id = "tool-cell"
[[command]]
id = "tool-command"
cell = "tool-cell"
toolchains = ["selected-tool"]
''',
        "declared provider",
        root=tmp_path,
    )
    gates, _ = config.select(["source.py"])
    if provider == "probe-error":

        def fail_probe(*args, **kwargs):
            raise OSError("not found in an unrelated probe diagnostic")

        monkeypatch.setattr(proof_plan, "_version_fingerprint", fail_probe)

    def prepare():
        return config.prepare(
            gates,
            baseline=os.environ,
            prepare_python=lambda env, needed: GateEnvironment(
                ProcessEnvironment(env), None, False
            ),
        )

    if provider in {"wrong-version", "probe-error"}:
        with pytest.raises(
            DriverError, match="selected gate prerequisites failed; executed=0"
        ):
            prepare()
        return
    prepared = prepare()
    if provider == "present":
        assert prepared.resolutions == (Runnable(gates[0]),)
        assert prepared.runnable() == gates
        assert "selected-tool" in prepared.fingerprints
    else:
        from tools.proof_plan import CellId

        assert prepared.resolutions == (
            Deferred(
                gates[0],
                (
                    Prerequisite(
                        PrerequisiteKind.TOOLCHAIN,
                        "selected-tool",
                        "git package",
                        ("host::install git",),
                    ),
                ),
                CellId("tool-cell"),
            ),
        )
        assert prepared.runnable() == []
        assert "missing: toolchain selected-tool" in prepared.deferred[0].diagnostic()
        assert (
            "provide selected-tool: git package; setup: host::install git"
            in prepared.deferred[0].diagnostic()
        )


@pytest.mark.parametrize("command", ["exit 37", "molt-hf629-undeclared-tool"])
def test_gate_failure_and_undeclared_tool_remain_failures(
    drv, origin_and_clone, command
):
    _, work = origin_and_clone
    _commit_file(
        work,
        "tools/proof_plan.toml",
        "always = " + json.dumps([command]) + "\n",
        "failing runnable gate",
    )
    before = _git(work, "rev-parse", "origin/main").stdout
    with pytest.raises(GateFailure):
        drv.cmd_integrate(_integrate_ns(drv, repo=str(work)))
    assert _git(work, "rev-parse", "origin/main").stdout == before


@pytest.mark.parametrize("drift", ["hidden-content", "untracked", "ignored"])
@pytest.mark.parametrize("object_format", ["sha1", "sha256"])
def test_pinned_oracle_provisions_immutable_objects_and_rejects_destination_drift(
    tmp_path,
    monkeypatch,
    drift,
    object_format,
):
    from tools.proof_plan import provision_pinned_assets

    primary = tmp_path / "primary"
    _init_repo(primary)
    donor = primary / "oracle"
    monkeypatch.setenv("GIT_DEFAULT_HASH", object_format)
    _init_repo(donor)
    monkeypatch.setenv(
        "GIT_DEFAULT_HASH", "sha256" if object_format == "sha1" else "sha1"
    )
    _commit_file(donor, "authority.py", "VALUE = 629\n", "pinned upstream content")
    pin = _commit_file(donor, ".gitignore", "ignored.txt\n", "upstream ignores")
    _commit_file(primary, ".gitignore", "oracle/\n", "ignored upstream oracle")
    _commit_file(primary, "pin.md", f"| **pinned commit** | `{pin}` |\n", "content pin")
    lane = tmp_path / "lane"
    _git(primary, "worktree", "add", "--detach", "-q", str(lane), "HEAD")
    store_root = tmp_path / "state"
    store_root.mkdir()
    monkeypatch.setenv("MOLT_EXT_ROOT", str(store_root))
    assets = {"oracle": {"path": "oracle", "pin_document": "pin.md"}}
    # A mutable working tree is not the content provider: exact pinned objects
    # supply the new checkout even when the donor's working files change.
    (donor / "authority.py").write_text("VALUE = 'wrong'\n", encoding="utf-8")
    assert (
        provision_pinned_assets(assets, ("oracle",), root=lane, environment=os.environ)
        == ()
    )
    assert (lane / "oracle/authority.py").read_text(encoding="utf-8") == "VALUE = 629\n"
    assert _git(lane / "oracle", "rev-parse", "HEAD").stdout.strip() == pin
    assert (
        provision_pinned_assets(assets, ("oracle",), root=lane, environment=os.environ)
        == ()
    )
    if drift == "hidden-content":
        target = lane / "oracle/authority.py"
        prior = target.stat()
        _git(lane / "oracle", "update-index", "--assume-unchanged", "authority.py")
        target.write_text("VALUE = 628\n", encoding="utf-8")
        os.utime(target, ns=(prior.st_atime_ns, prior.st_mtime_ns))
        assert _git(lane / "oracle", "status", "--porcelain").stdout == ""
    else:
        target = (
            lane / "oracle" / ("ignored.txt" if drift == "ignored" else "untracked.txt")
        )
        target.write_text("VALUE = 628\n", encoding="utf-8")
    with pytest.raises(ValueError, match="content differs|unpinned entry"):
        provision_pinned_assets(assets, ("oracle",), root=lane, environment=os.environ)
    assert target.read_text(encoding="utf-8") == "VALUE = 628\n"


def test_absent_pinned_oracle_resolves_to_deferred_command(tmp_path, monkeypatch):
    from tools.molt_dev_policy import Prerequisite, PrerequisiteKind

    state = tmp_path.parent / (tmp_path.name + "-state")
    state.mkdir()
    monkeypatch.setenv("MOLT_EXT_ROOT", str(state))
    _init_repo(tmp_path)
    _commit_file(
        tmp_path,
        "pin.md",
        "| **pinned commit** | `" + "a" * 40 + "` |\n",
        "missing oracle pin",
    )
    config = GateConfig.parse(
        """
always = []
[[pinned_asset]]
name = "oracle"
path = "oracle"
pin_document = "pin.md"
owner = "oracle-cell"
[[matrix_cell]]
id = "oracle-cell"
[[command]]
id = "oracle-command"
cell = "oracle-cell"
[[rule]]
name = "oracle-consumer"
globs = ["source.py"]
gates = ["echo must-not-run"]
toolchains = []
pinned_assets = ["oracle"]
""",
        "absent oracle",
        root=tmp_path,
    )
    gates, _ = config.select(["source.py"])
    prepared = config.prepare(
        gates,
        baseline=os.environ,
        prepare_python=lambda env, needed: GateEnvironment(
            ProcessEnvironment(env), None, False
        ),
    )
    assert prepared.runnable() == []
    assert prepared.deferred[0].missing == (
        Prerequisite(PrerequisiteKind.PINNED_ASSET, "oracle"),
    )
    assert prepared.deferred[0].owner == "oracle-cell"


def test_pinned_asset_migration_preserves_a_linked_git_worktree(tmp_path, monkeypatch):
    from tools.proof_plan import provision_pinned_assets

    primary = tmp_path / "primary"
    _init_repo(primary)
    donor = primary / "oracle"
    _init_repo(donor)
    pin = _commit_file(donor, "value.py", "VALUE = 629\n", "oracle")
    _commit_file(primary, ".gitignore", "oracle/\n", "oracle path")
    _commit_file(primary, "pin.md", f"| **pinned commit** | `{pin}` |\n", "pin")
    lane = tmp_path / "lane"
    _git(primary, "worktree", "add", "--detach", "-q", str(lane), "HEAD")
    legacy = lane / "oracle"
    _git(donor, "worktree", "add", "--detach", "-q", str(legacy), pin)
    state = tmp_path / "state"
    state.mkdir()
    monkeypatch.setenv("MOLT_EXT_ROOT", str(state))
    assets = {"oracle": {"path": "oracle", "pin_document": "pin.md"}}
    before = (legacy / ".git").read_bytes()
    with pytest.raises(ValueError, match="independent Git custody"):
        provision_pinned_assets(assets, ("oracle",), root=lane, environment=os.environ)
    assert (legacy / ".git").read_bytes() == before
    assert (legacy / "value.py").read_text(encoding="utf-8") == "VALUE = 629\n"
    assert _git(legacy, "rev-parse", "HEAD").stdout.strip() == pin


@pytest.mark.parametrize(
    "owner, commands, message",
    [
        ("invented", [{"cell": "oracle-cell"}], "unknown prerequisite owner cell"),
        ("oracle-cell", [], "owner cell has no command"),
    ],
)
def test_pinned_asset_owner_must_be_a_produced_matrix_cell(owner, commands, message):
    from tools.proof_plan import load_pinned_assets

    with pytest.raises(ValueError, match=message):
        load_pinned_assets(
            {
                "pinned_asset": [
                    {
                        "name": "oracle",
                        "path": "oracle",
                        "pin_document": "pin.md",
                        "owner": owner,
                    }
                ],
                "matrix_cell": [{"id": "oracle-cell"}],
                "command": commands,
            }
        )


def test_foreign_execution_cell_uses_the_same_deferred_outcome(tmp_path):
    from tools.molt_dev_policy import Prerequisite, PrerequisiteKind, SelectedGate

    (tmp_path / ".python-version").write_text("3.12.16\n", encoding="utf-8")

    config = GateConfig.parse(
        """
always = []
[[matrix_cell]]
id = "other-os"
profile = "portability"
os = "unavailable-os"
[[command]]
id = "foreign-command"
cell = "other-os"
""",
        "foreign cell",
        root=tmp_path,
    )
    gate = SelectedGate("echo foreign", (), cells=("other-os",))
    prepared = config.prepare(
        [gate],
        baseline=os.environ,
        prepare_python=lambda env, needed: GateEnvironment(
            ProcessEnvironment(env), None, False
        ),
    )
    assert prepared.runnable() == []
    assert prepared.deferred[0].missing == (
        Prerequisite(PrerequisiteKind.EXECUTION_CELL, "other-os"),
    )
    assert prepared.deferred[0].owner == "other-os"


def test_deferral_is_per_share_a_farm_executor_takes_a_cell_this_host_lacks(
    tmp_path: Path,
) -> None:
    """2026-12-18: the Mac deferred an x86_64 Linux portability gate before
    the farm split, so no farm host ever ran it. A gate is deferred for its
    cells only when neither this host nor any farm executor admits one."""
    from tools.cross_run import ExecutionIdentity, HostOS
    from tools.molt_dev_policy import SelectedGate

    (tmp_path / ".python-version").write_text("3.12.16\n", encoding="utf-8")
    config = GateConfig.parse(
        """
always = []
[[matrix_cell]]
id = "farm-only"
profile = "portability"
os = "linux"
arch = "x86_64"
python = "3.99"
[[command]]
id = "farm-command"
cell = "farm-only"
""",
        "per-share cell",
        root=tmp_path,
    )
    gate = SelectedGate("echo farm", ("no-such-toolchain",), cells=("farm-only",))
    static = SelectedGate("echo static", ("git",), cells=("farm-only",))
    assert static.static
    arm = ExecutionIdentity(HostOS.LINUX, "aarch64", "3.99")
    x86 = ExecutionIdentity(HostOS.LINUX, "x86_64", "3.99")
    # The farm executor that admits the cell takes the gate before any
    # admission here, so this host never judges its cell or its toolchain.
    assert config.farm_share((arm, x86), [gate, static]) == ((gate,), ())
    # No farm executor admits it: it stays here, where admission defers it.
    assert config.farm_share((arm,), [gate]) == ((), ())
    prepared = config.prepare(
        [gate],
        baseline=os.environ,
        prepare_python=lambda env, needed: GateEnvironment(
            ProcessEnvironment(env), None, False
        ),
    )
    assert prepared.runnable() == []
    assert [item.owner for item in prepared.deferred] == ["farm-only"]


def test_queue_retry_preserves_unchanged_inputs_and_ignored_products(
    drv, origin_and_clone
):
    from tools import molt_dev_queue as queue

    _, work = origin_and_clone
    upstream = _git(work, "rev-parse", "origin/main").stdout.strip()
    first = _lane(work, "incremental", {"runtime.rs": "pub fn runtime() {}\n"})
    paths, requests = _enqueue(drv, work, first)
    git = drv.Git(work)

    def run(arguments):
        result = git._run(list(arguments), check=False)
        return queue.GitResult(result.returncode, result.stdout, result.stderr)

    assert queue.build_candidate(run, upstream, requests).included == tuple(requests)
    prior_candidate = git.head_sha()
    source = work / "runtime.rs"
    before = source.stat()
    (work / ".git/info/exclude").write_text("target/\n", encoding="utf-8")
    product = work / "target/retained"
    product.parent.mkdir()
    product.write_bytes(b"unchanged build output")
    second = _commit_file(
        work.parent / "lane-incremental",
        "fixture.py",
        "assert True\n",
        "repair only a test fixture",
    )
    _, retry = _enqueue(drv, work, second)

    assert queue.build_candidate(run, upstream, retry).included == tuple(retry)

    after = source.stat()
    assert (after.st_dev, after.st_ino, after.st_mtime_ns, after.st_size) == (
        before.st_dev,
        before.st_ino,
        before.st_mtime_ns,
        before.st_size,
    )
    assert source.read_text(encoding="utf-8") == "pub fn runtime() {}\n"
    assert product.read_bytes() == b"unchanged build output"
    assert git.head_sha() != second
    assert run(["merge-base", "--is-ancestor", second, "HEAD"]).returncode == 0
    assert run(["merge-base", "--is-ancestor", upstream, "HEAD"]).returncode == 0
    assert run(["merge-base", "--is-ancestor", prior_candidate, "HEAD"]).returncode == 1
    assert not run(["status", "--porcelain"]).stdout.strip()


@pytest.mark.parametrize(
    "hook", ["reject", "stage-unrequested", "ancestry-error", "extra-parent"]
)
def test_queue_direct_materialization_keeps_hooks_and_enrolled_tree(
    drv, origin_and_clone, hook
):
    from tools import molt_dev_queue as queue

    _, work = origin_and_clone
    upstream = _git(work, "rev-parse", "origin/main").stdout.strip()
    source = _lane(work, "hooked", {"feature.py": "value = 1\n"})
    _, requests = _enqueue(drv, work, source)
    foreign = None
    if hook == "extra-parent":
        foreign = _lane(work, "foreign", {"foreign.py": "unrequested = True\n"})
        commit_hook = work / ".git/hooks/post-commit"
        body = (
            "set -eu\n"
            "original=$(git rev-parse HEAD)\n"
            "parent=$(git rev-parse HEAD^)\n"
            "tree=$(git rev-parse 'HEAD^{tree}')\n"
            f'rewritten=$(printf \'unrequested parent\\n\' | git commit-tree "$tree" -p "$parent" -p {foreign})\n'
            'git update-ref HEAD "$rewritten" "$original"\n'
        )
    else:
        commit_hook = work / ".git/hooks/pre-commit"
        body = (
            "exit 31\n"
            if hook == "reject"
            else "printf 'unexpected\\n' > unrequested.py\ngit add -- unrequested.py\n"
        )
    commit_hook.write_text("#!/bin/sh\n" + body, encoding="utf-8")
    commit_hook.chmod(0o755)
    git = drv.Git(work)

    def run(arguments):
        if hook == "ancestry-error" and list(arguments[:2]) == [
            "merge-base",
            "--is-ancestor",
        ]:
            return queue.GitResult(2, "", "cannot read commit graph")
        result = git._run(list(arguments), check=False)
        return queue.GitResult(result.returncode, result.stdout, result.stderr)

    diagnostic = {
        "reject": "git commit .*failed",
        "stage-unrequested": "enrolled source tree",
        "ancestry-error": "cannot establish enrolled lane's upstream ancestry",
        "extra-parent": "enrolled source tree",
    }[hook]
    with pytest.raises(DriverError, match=diagnostic):
        queue.build_candidate(run, upstream, requests)
    if hook == "extra-parent":
        assert _git(work, "rev-list", "--parents", "-n", "1", "HEAD").stdout.split()[
            1:
        ] == [source, foreign]
        assert (
            _git(work, "rev-parse", "HEAD^{tree}").stdout
            == _git(work, "rev-parse", f"{source}^{{tree}}").stdout
        )


@pytest.mark.parametrize("advance_before_integrate", [False, True])
def test_queue_preserves_source_merges_and_resolves_their_citations(
    drv, origin_and_clone, tmp_path, monkeypatch, advance_before_integrate
):
    _, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    _counting_policy(work, counter)
    ordinary = _lane(work, "merged", {"feature.py": "value = 1\n"})
    lane = work.parent / "lane-merged"
    _commit_file(work, "incoming.txt", "main advanced\n", "advance main")
    _git(work, "push", "-q", "origin", "HEAD:main")
    _git(lane, "fetch", "-q", "origin")
    upstream = _git(lane, "rev-parse", "origin/main").stdout.strip()
    _git(lane, "merge", "--no-ff", "--no-commit", upstream)
    change = "I" + "72" * 20
    note = lane / "docs" / "merge.md"
    note.parent.mkdir()
    note.write_text(f"The source merge: change:{change}\n", encoding="utf-8")
    _git(lane, "add", "docs/merge.md")
    merged = _commit_file(
        lane,
        "resolution-only.txt",
        "manual resolution absent from both parents\n",
        f"resolve the source merge\n\nChange-Id: {change}",
    )
    for parent in (ordinary, upstream):
        assert (
            _git(
                work, "cat-file", "-e", f"{parent}:resolution-only.txt", check=False
            ).returncode
            != 0
        )
    paths, requests = _enqueue(drv, work, merged)
    if advance_before_integrate:
        integrate = drv.cmd_integrate
        moved = False

        def advance_before_integration(args):
            nonlocal moved
            if not moved:
                moved = True
                _commit_file(
                    work,
                    "late-main.txt",
                    "published after batch selection\n",
                    "late main",
                )
                _git(work, "push", "-q", "origin", "HEAD:main")
            return integrate(args)

        monkeypatch.setattr(drv, "cmd_integrate", advance_before_integration)
    commands = _record_driver_git_commands(drv, monkeypatch)

    assert _run_queue(drv, work) == EXIT_OK

    assert _statuses(paths, requests) == ["landed"]
    _git(work, "fetch", "-q", "origin")
    assert (
        _git(work, "merge-base", "--is-ancestor", merged, "origin/main").returncode == 0
    )
    assert _git(work, "show", "origin/main:resolution-only.txt").stdout == (
        "manual resolution absent from both parents\n"
    )
    assert _git(work, "show", "origin/main:docs/merge.md").stdout == (
        f"The source merge: {merged[:9]}\n"
    )
    assert counter.read_text(encoding="utf-8").splitlines() == ["run"]
    if advance_before_integrate:
        assert moved
        assert _git(work, "show", "origin/main:late-main.txt").stdout == (
            "published after batch selection\n"
        )
    assert not any(args[0] in {"cherry-pick", "rebase"} for args in commands)
    _assert_no_patch_diff_work(commands)


@pytest.mark.slow
def test_queue_bisects_a_failed_batch_and_lands_the_rest(
    drv, origin_and_clone, tmp_path, capsys, monkeypatch
):
    _, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    _counting_policy(work, counter, check="test ! -e broken.txt")
    heads = [
        _lane(work, "a", {"a.py": "a = 1\n"}),
        _lane(work, "b", {"b.py": "b = 1\n"}),
        _lane(work, "c", {"c.py": "c = 1\n"}),
        _lane(work, "d", {"d.py": "d = 1\n"}),
    ]
    # The failing payload exists only in a real source merge, so flattening
    # ordinary commits would incorrectly admit this lane instead of bisecting.
    lane = work.parent / "lane-c"
    _git(lane, "checkout", "-qb", "source-side", "origin/main")
    side = _commit_file(lane, "side.txt", "side\n", "source side")
    _git(lane, "checkout", "-q", "codex/c")
    _git(lane, "merge", "--no-ff", "--no-commit", side)
    heads[2] = _commit_file(
        lane, "broken.txt", "breaks the gate\n", "manual resolution"
    )
    paths, requests = _enqueue(drv, work, *heads)

    assert _run_queue(drv, work) == EXIT_OK

    assert _statuses(paths, requests) == ["landed", "landed", "failed", "landed"]
    # The runner's own output names the failed request and why, not only its
    # result file.
    assert f"FAIL: {requests[2].id} failed: " in capsys.readouterr().err
    # [a b c d] fails, [a b] lands, [c d] fails, [c] fails alone, [d] lands.
    assert len(counter.read_text(encoding="utf-8").splitlines()) == 5
    tree = _origin_tree(work)
    assert {"a.py", "b.py", "d.py"} <= tree and "broken.txt" not in tree
    from tools import molt_dev_queue as queue

    assert "gate failed" in queue.read_result(paths, requests[2].id)["detail"]


def test_queue_leaves_a_conflicting_lane_out_of_its_batch(
    drv, origin_and_clone, tmp_path
):
    _, work = origin_and_clone
    _counting_policy(work, tmp_path / "gate-runs.txt")
    first = _lane(work, "first", {"shared.txt": "first\n"})
    second = _lane(work, "second", {"shared.txt": "second\n"})
    third = _lane(work, "third", {"third.txt": "third\n"})
    paths, requests = _enqueue(drv, work, first, second, third)

    assert _run_queue(drv, work) == EXIT_OK

    assert _statuses(paths, requests) == ["landed", "conflict", "landed"]
    _git(work, "fetch", "-q", "origin")
    assert _git(work, "show", "origin/main:shared.txt").stdout == "first\n"
    assert _git(work, "show", "origin/main:third.txt").stdout == "third\n"
    from tools import molt_dev_queue as queue

    detail = queue.read_result(paths, requests[1].id)["detail"]
    assert "does not apply" in detail
    # The first line names the commit ahead of the lane that changed the
    # conflicted file, and the file.
    import re

    named = re.match(
        r"conflicts with ([0-9a-f]+) lane first: shared\.txt \(shared\.txt\);",
        detail.splitlines()[0],
    )
    assert named is not None and first.startswith(named[1])


def test_queue_rebuilds_a_batch_when_main_moves_under_it(
    drv, origin_and_clone, tmp_path
):
    origin, work = origin_and_clone
    other = tmp_path / "other"
    _git(tmp_path, "clone", "-q", str(origin), str(other))
    _git(other, "config", "user.email", "o@molt.test")
    _git(other, "config", "user.name", "Other")
    once = tmp_path / "moved-once"
    # The first gate run publishes an unrelated commit before the push.
    move = (
        f"if [ ! -e {shlex.quote(str(once))} ]; then touch {shlex.quote(str(once))}"
        f" && git -C {shlex.quote(str(other))} pull -q --rebase"
        f" && echo x > {shlex.quote(str(other / 'moved.txt'))}"
        f" && git -C {shlex.quote(str(other))} add moved.txt"
        f" && git -C {shlex.quote(str(other))} commit -qm moved"
        f" && git -C {shlex.quote(str(other))} push -q origin HEAD:main; fi"
    )
    _counting_policy(work, tmp_path / "gate-runs.txt", check=move)
    head = _lane(work, "a", {"a.py": "a = 1\n"})
    paths, requests = _enqueue(drv, work, head)

    assert _run_queue(drv, work) == EXIT_OK

    assert _statuses(paths, requests) == ["landed"]
    assert {"a.py", "moved.txt"} <= _origin_tree(work)
    runs = (tmp_path / "gate-runs.txt").read_text(encoding="utf-8")
    assert len(runs.splitlines()) == 2


def _queue_replay_runs(
    drv: ModuleType, origin_and_clone: tuple[Path, Path], tmp_path: Path, path: str
) -> list[str]:
    """Queue one lane whose Cargo gate publishes a commit touching ``path`` to
    main during the batch's first run; return the gate runs it took to land."""
    from tools import landing_receipt

    origin, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    move = _moving_try_gate(origin, tmp_path, counter, path=path, label="cargo-gate")
    _commit_file(work, "Cargo.toml", "[workspace]\nmembers = []\n", "workspace")
    _git(work, "push", "-q", "origin", "HEAD:main")
    _publish_policy(work, _try_run_policy(counter, try_gate=move, cargo=True))
    first_base = _remote_main(work)
    head = _lane(work, "replay", {"a.py": "a = 1\n"})
    paths, requests = _enqueue(drv, work, head)

    assert _run_queue(drv, work) == EXIT_OK

    assert _statuses(paths, requests) == ["landed"]
    assert {"a.py", path} <= _origin_tree(work)
    assert not paths.tested.exists()
    landed = _remote_main(work)
    receipt = landing_receipt.read_receipt(
        drv._git_common_directory(work),
        tree=_git(work, "rev-parse", f"{landed}^{{tree}}").stdout.strip(),
        base=_git(work, "rev-parse", f"{landed}^1").stdout.strip(),
    )
    assert receipt is not None
    carried = {
        gate["command"]: gate["carried_from_base"]
        for gate in receipt["gates"]
        if "carried_from_base" in gate
    }
    assert set(carried.values()) <= {first_base}
    return counter.read_text(encoding="utf-8").split()


def test_replay_reruns_a_pytest_cohort_that_shares_a_file_with_the_move(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    """Cohorts merge files by worker envelope, so the lane's cohort and the
    move's cohort can be different commands that share one test file; that
    file's verdict can change, so its cohort reruns."""
    from tools import molt_dev_land_fast as land_fast
    from tools import molt_dev_policy, molt_dev_queue

    def cohort(*files: str) -> SelectedGate:
        return SelectedGate(
            command=("python", "-m", "pytest", "-q", *files),
            toolchains=("python",),
            pytest=True,
        )

    monkeypatch.setattr(land_fast, "_changed", lambda git, old, new: ["src/b.py"])
    monkeypatch.setattr(
        molt_dev_policy,
        "select_landing_gates",
        lambda *args, **kwargs: (
            "",
            None,
            [],
            [cohort("tests/b.py", "tests/c.py")],
            [],
        ),
    )
    monkeypatch.setattr(molt_dev_queue, "queue_paths", lambda repo: None)
    monkeypatch.setattr(molt_dev_queue, "recent_postsubmit_failures", lambda paths: ())
    rerun = land_fast._interaction_rerun(
        None,
        tmp_path,
        head="candidate",
        lane_paths=["src/a.py"],
        tested_base="b0",
        base="b1",
    )

    assert rerun(cohort("tests/a.py", "tests/b.py::test_one"))
    assert not rerun(cohort("tests/a.py"))


def test_split_carried_carries_only_gates_the_prior_receipt_passed() -> None:
    from tools.molt_dev_land_fast import split_carried
    from tools.landing_receipt import LandingBackendCargoProfile

    static = SelectedGate(command="python tools/check.py", toolchains=("python",))
    cargo = SelectedGate(
        command="python tools/check_changed_crate_tests.py --base NEW",
        toolchains=("python", "cargo"),
    )
    new = SelectedGate(
        command=("python", "-m", "pytest", "tests/n.py"),
        toolchains=("python",),
        pytest=True,
    )
    prior = {
        "base": "OLD",
        "gates": [
            {"phase": "static", "command": "python tools/check.py"},
            {
                "phase": "batch",
                "command": "python tools/check_changed_crate_tests.py --base OLD",
                "carried_from_base": "OLDER",
            },
            {"phase": "batch", "command": "python -m pytest tests/n.py"},
        ],
    }

    release = new.bind_backend_profile(LandingBackendCargoProfile.RELEASE)
    run, carried = split_carried([static, cargo, release], prior, lambda gate: False)

    # The release obligation needs fresh proof despite an identical command.
    assert run == [static, release]
    assert [record["carried_from_base"] for record in carried] == ["OLDER"]

    record = prior["gates"][-1]
    record["backend_profile"] = LandingBackendCargoProfile.RELEASE.value
    fast = new.bind_backend_profile(LandingBackendCargoProfile.RELEASE_FAST)
    run, carried = split_carried([fast, release], prior, lambda gate: False)
    assert run == [fast]
    assert carried == [{"carried_from_base": "OLD", **record}]

    record["backend_profile"] = LandingBackendCargoProfile.RELEASE_FAST.value
    run, carried = split_carried([fast, release], prior, lambda gate: False)
    assert run == [release]
    assert carried == [{"carried_from_base": "OLD", **record}]


def test_queue_replay_carries_a_cargo_gate_main_moving_cannot_affect(
    drv: ModuleType, origin_and_clone: tuple[Path, Path], tmp_path: Path
) -> None:
    """A batch whose push lost the race to a docs commit passed its gates on
    the old base. The replay reruns the static gate and the gates without a
    typed reach; it carries the Cargo gate, since no package sees both changes."""
    runs = _queue_replay_runs(drv, origin_and_clone, tmp_path, "docs/note.md")

    assert runs.count("cargo-gate") == 1
    assert runs.count("static") == 2
    assert runs.count("batch") == 2


def test_queue_replay_reruns_a_cargo_gate_main_moving_reaches(
    drv: ModuleType, origin_and_clone: tuple[Path, Path], tmp_path: Path
) -> None:
    """A Rust source outside every package reaches the whole workspace, so the
    replay runs the Cargo gate again on the new base."""
    runs = _queue_replay_runs(drv, origin_and_clone, tmp_path, "shared/support.rs")

    assert runs.count("cargo-gate") == 2


def _land_without_runner(drv, monkeypatch, lane: Path, *extra: str) -> int:
    """`land` in process; the detached runner it would start is not needed."""
    from tools import molt_dev_queue as queue

    started: list[Path] = []
    monkeypatch.setattr(
        queue, "_start_queue_runner", lambda paths, repo, args: started.append(repo)
    )
    args = drv.build_parser().parse_args(
        ["land", "--repo", str(lane), "--candidate-controller", *extra]
    )
    return args.func(args)


def test_land_runs_static_gates_in_the_lane_before_queueing(
    drv, origin_and_clone, tmp_path, monkeypatch
):
    from tools import molt_dev_queue as queue

    _, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    _counting_policy(work, counter)
    head = _lane(work, "pre", {"a.py": "a = 1\n"})
    lane = work.parent / "lane-pre"
    # The precheck admits under the gates' baseline, which alone sets this key.
    monkeypatch.delenv("PYTHONPYCACHEPREFIX", raising=False)
    admitted = []
    prepare = GateConfig.prepare

    def recorded_admission(
        self: GateConfig,
        gates: list[SelectedGate],
        *,
        baseline: Mapping[str, str],
        prepare_python: Callable[[ProcessEnvironment, bool], GateEnvironment],
    ) -> PreparedGates:
        admitted.append(baseline)
        return prepare(self, gates, baseline=baseline, prepare_python=prepare_python)

    monkeypatch.setattr(GateConfig, "prepare", recorded_admission)

    assert _land_without_runner(drv, monkeypatch, lane) == EXIT_OK
    assert admitted and all("PYTHONPYCACHEPREFIX" in env for env in admitted)

    assert counter.read_text(encoding="utf-8").splitlines() == ["run"]
    assert [item.head for item in queue.pending(queue.queue_paths(lane))] == [head]


def test_land_queues_nothing_when_a_static_gate_fails_in_the_lane(
    drv, origin_and_clone, tmp_path, monkeypatch
):
    from tools import molt_dev_queue as queue

    _, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    _counting_policy(work, counter, check="test ! -e broken.txt")
    _lane(work, "broken", {"broken.txt": "the gate refuses this file\n"})
    lane = work.parent / "lane-broken"

    with pytest.raises(CandidateFailure):
        _land_without_runner(drv, monkeypatch, lane)

    assert counter.read_text(encoding="utf-8").splitlines() == ["run"]
    assert queue.pending(queue.queue_paths(lane)) == []


@pytest.mark.parametrize("exact", [False, True])
def test_land_precheck_only_carries_only_exact_statics_and_queues_nothing(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    exact: bool,
) -> None:
    from tools import consumer_gate, molt_dev_queue as queue

    _, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    _counting_policy(work, counter)
    _lane(work, "handoff", {"c.py": "c = 3\n"})
    lane = work.parent / "lane-handoff"
    tree = _git(lane, "rev-parse", "HEAD^{tree}").stdout.strip()
    policy = GateConfig.load(lane / "tools/proof_plan.toml")
    gates, _ = policy.select(["c.py"])
    consumer_gate._write_receipt(
        lane,
        tree,
        {
            "schema": consumer_gate.SCHEMA,
            "tree": tree,
            "status": "success",
            "exact": exact,
            "static_gates": [molt_dev_gates.display(gate.command) for gate in gates],
            "importers": [],
        },
    )
    started: list[Path] = []
    monkeypatch.setattr(
        queue, "_start_queue_runner", lambda paths, repo, args: started.append(repo)
    )
    args = drv.build_parser().parse_args(
        ["land", "--repo", str(lane), "--candidate-controller", "--precheck-only"]
    )

    assert args.func(args) == EXIT_OK

    if exact:
        assert not counter.exists()
    else:
        assert counter.read_text(encoding="utf-8").splitlines() == ["run"]
    assert queue.pending(queue.queue_paths(lane)) == []
    assert started == []
    with pytest.raises(SystemExit):
        drv.build_parser().parse_args(
            ["land", "--repo", str(lane), "--precheck-only", "--no-precheck"]
        )


def test_land_no_precheck_queues_without_running_gates(
    drv, origin_and_clone, tmp_path, monkeypatch
):
    from tools import molt_dev_queue as queue

    _, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    _counting_policy(work, counter, check="false")
    head = _lane(work, "skip", {"b.py": "b = 2\n"})
    lane = work.parent / "lane-skip"

    assert _land_without_runner(drv, monkeypatch, lane, "--no-precheck") == (EXIT_OK)

    assert not counter.exists()
    assert [item.head for item in queue.pending(queue.queue_paths(lane))] == [head]


# Ledger lanes run first, one ledger writer in flight (HF-711).
_LEDGER = "docs/agent/V1_HANDOFF_FINDINGS.md"


def _ledger_text(open_ids: Sequence[str], fixed_ids: Sequence[str] = ()) -> str:
    def table(ids: Sequence[str]) -> str:
        return "| ID | Finding | Evidence |\n| --- | --- | --- |\n" + "".join(
            f"| {key} | finding {key} | evidence |\n" for key in ids
        )

    return (
        f"# Findings\n\n## Open\n\n{table(open_ids)}\n"
        f"## Fixed findings\n\n{table(fixed_ids)}"
    )


def _publish_ledger_main(work: Path, counter: Path) -> None:
    """main: the counting gate policy and a ledger whose row HF-1 is open."""
    _counting_policy(work, counter)
    _commit_file(work, _LEDGER, _ledger_text(["HF-1"]), "ledger")
    _git(work, "push", "-q", "origin", "HEAD:main")


def _ledger_deleting_lane(work: Path, name: str) -> tuple[Path, str]:
    lane = work.parent / f"lane-{name}"
    _git(work, "fetch", "-q", "origin")
    _git(work, "worktree", "add", "-q", "-b", f"codex/{name}", str(lane), "origin/main")
    _git(lane, "rm", "-q", "--", _LEDGER)
    _git(lane, "commit", "-q", "--no-verify", "-m", f"lane {name}: drop the ledger")
    return lane, _git(lane, "rev-parse", "HEAD").stdout.strip()


def _assert_batch_order(work: Path, earlier: str, later: str) -> None:
    """Read the published merge parents independently of the queue receipts."""
    _git(work, "fetch", "-q", "origin")
    assert _git(work, "rev-parse", "origin/main^2").stdout.strip() == later
    _git(work, "merge-base", "--is-ancestor", earlier, "origin/main^1")


def test_ledger_paths_name_the_ledger_and_its_generated_ids():
    from tools import finding_status, gen_finding_ids
    from tools.molt_dev_policy import LEDGER_PATHS

    assert LEDGER_PATHS == {
        finding_status.LEDGER_PATH.as_posix(),
        gen_finding_ids.OUTPUT.as_posix(),
    }


def test_head_class_is_ledger_only_when_every_change_since_the_merge_base_is(
    tmp_path,
):
    from tools import molt_dev_queue as queue
    from tools.molt_dev_policy import LandingClass

    repo = tmp_path / "repo"
    _init_repo(repo)
    base = _commit_file(repo, _LEDGER, _ledger_text(["HF-1"]), "base")
    git = molt_dev.Git(repo)

    def lane(name: str, files: dict[str, str]) -> str:
        _git(repo, "checkout", "-q", "-b", name, base)
        for rel, content in files.items():
            tip = _commit_file(repo, rel, content, f"{name}: {rel}")
        return tip

    ledger = lane(
        "ledger",
        {
            _LEDGER: _ledger_text(["HF-1", "HF-2"]),
            "tests/findings/finding_ids.py": "OPEN = ('HF-1', 'HF-2')\n",
        },
    )
    mixed = lane(
        "mixed", {_LEDGER: _ledger_text(["HF-1", "HF-3"]), "code.py": "c = 1\n"}
    )
    _git(repo, "checkout", "-q", "main")
    main = _commit_file(repo, "main.py", "m = 1\n", "main moves on with code")

    assert queue.head_class(git, base, ledger) is LandingClass.LEDGER
    # A code change on main after the merge base is not the lane's change.
    assert queue.head_class(git, main, ledger) is LandingClass.LEDGER
    assert queue.head_class(git, main, mixed) is LandingClass.CODE
    # A lane with no change has no ledger path, so it is not a ledger lane.
    assert queue.head_class(git, main, base) is LandingClass.CODE


@pytest.mark.parametrize("missing_at", ["head", "base"])
def test_head_closes_rows_refuses_a_revision_without_the_ledger(tmp_path, missing_at):
    from tools import molt_dev_queue as queue

    repo = tmp_path / "repo"
    _init_repo(repo)
    if missing_at == "base":
        base = _commit_file(repo, "README.md", "seed\n", "base")
        head = _commit_file(repo, _LEDGER, _ledger_text(["HF-1"]), "add the ledger")
    else:
        base = _commit_file(repo, _LEDGER, _ledger_text(["HF-1"]), "base")
        _git(repo, "rm", "-q", "--", _LEDGER)
        _git(repo, "commit", "-q", "--no-verify", "-m", "drop the ledger")
        head = _git(repo, "rev-parse", "HEAD").stdout.strip()

    with pytest.raises(DriverError, match=_LEDGER):
        queue.head_closes_rows(molt_dev.Git(repo), base, head)


def test_queue_runs_a_non_closing_ledger_lane_before_an_earlier_code_lane(
    drv, origin_and_clone, tmp_path
):
    _, work = origin_and_clone
    _publish_ledger_main(work, tmp_path / "gate-runs.txt")
    code = _lane(work, "code", {"code.py": "code = 1\n"})
    ledger = _lane(work, "ledger", {_LEDGER: _ledger_text(["HF-1", "HF-2"])})
    paths, requests = _enqueue(drv, work, code, ledger)

    assert _run_queue(drv, work) == EXIT_OK

    assert _statuses(paths, requests) == ["landed", "landed"]
    _assert_batch_order(work, ledger, code)


def test_queue_keeps_the_place_of_a_ledger_lane_that_closes_a_row(
    drv, origin_and_clone, tmp_path
):
    _, work = origin_and_clone
    _publish_ledger_main(work, tmp_path / "gate-runs.txt")
    code = _lane(work, "code", {"code.py": "code = 1\n"})
    # Closing HF-1 must not overtake a code lane that may still cite it.
    closing = _lane(work, "close", {_LEDGER: _ledger_text([], ["HF-1"])})
    paths, requests = _enqueue(drv, work, code, closing)

    assert _run_queue(drv, work) == EXIT_OK

    assert _statuses(paths, requests) == ["landed", "landed"]
    _assert_batch_order(work, code, closing)


def test_queue_records_an_unclassifiable_request_failed_and_lands_the_next(
    drv, origin_and_clone, tmp_path
):
    from tools import molt_dev_queue as queue

    _, work = origin_and_clone
    _publish_ledger_main(work, tmp_path / "gate-runs.txt")
    # No shared history with main: `merge-base` fails while it is classified.
    tree = _git(work, "mktree", input_text="").stdout.strip()
    orphan = _git(work, "commit-tree", tree, "-m", "no shared history").stdout.strip()
    code = _lane(work, "code", {"code.py": "code = 1\n"})
    paths, requests = _enqueue(drv, work, orphan, code)

    assert _run_queue(drv, work) == EXIT_OK

    assert _statuses(paths, requests) == ["failed", "landed"]
    assert "merge-base" in queue.read_result(paths, requests[0].id)["detail"]
    assert "code.py" in _origin_tree(work)


@pytest.mark.parametrize("precheck", [(), ("--no-precheck",)], ids=["precheck", "none"])
def test_land_refuses_a_second_ledger_lane_while_one_is_pending(
    drv, origin_and_clone, tmp_path, monkeypatch, precheck
):
    from tools import molt_dev_queue as queue

    _, work = origin_and_clone
    _publish_ledger_main(work, tmp_path / "gate-runs.txt")
    first = _lane(work, "first", {_LEDGER: _ledger_text(["HF-1", "HF-2"])})
    _lane(work, "second", {_LEDGER: _ledger_text(["HF-1", "HF-3"])})
    code = _lane(work, "code", {"code.py": "code = 1\n"})
    lanes = work.parent
    assert _land_without_runner(drv, monkeypatch, lanes / "lane-first", *precheck) == (
        EXIT_OK
    )
    paths = queue.queue_paths(work)
    (pending_ledger,) = queue.pending(paths)

    with pytest.raises(DriverError) as refused:
        _land_without_runner(drv, monkeypatch, lanes / "lane-second", *precheck)

    assert isinstance(refused.value, queue.LandingRefusal)
    assert refused.value.reason == queue.LandingRefusalReason.LEDGER_PENDING
    assert refused.value.code == EXIT_FAIL
    assert pending_ledger.id in str(refused.value)
    assert [item.head for item in queue.pending(paths)] == [first]
    # A pending ledger lane never refuses a code lane.
    assert _land_without_runner(drv, monkeypatch, lanes / "lane-code", *precheck) == (
        EXIT_OK
    )
    assert [item.head for item in queue.pending(paths)] == [first, code]


@pytest.mark.parametrize("ledger_pending", [False, True], ids=["alone", "behind"])
def test_land_refuses_a_ledger_lane_without_the_ledger(
    drv, origin_and_clone, tmp_path, monkeypatch, ledger_pending
):
    from tools import molt_dev_queue as queue

    _, work = origin_and_clone
    _publish_ledger_main(work, tmp_path / "gate-runs.txt")
    queued: list[str] = []
    if ledger_pending:
        queued.append(_lane(work, "first", {_LEDGER: _ledger_text(["HF-1", "HF-2"])}))
        lane = work.parent / "lane-first"
        assert _land_without_runner(drv, monkeypatch, lane, "--no-precheck") == EXIT_OK
    lane, head = _ledger_deleting_lane(work, "drop")

    with pytest.raises(DriverError) as refused:
        _land_without_runner(drv, monkeypatch, lane)

    assert isinstance(refused.value, queue.LandingRefusal)
    # The missing ledger is named first, even behind a pending ledger lane.
    assert refused.value.reason == queue.LandingRefusalReason.LEDGER_MISSING
    assert refused.value.code == EXIT_FAIL
    assert head in str(refused.value)
    assert [item.head for item in queue.pending(queue.queue_paths(work))] == queued


def _publish_policy(work: Path, policy: str) -> None:
    (work / "tools" / "proof_plan.toml").write_text(policy, encoding="utf-8")
    _git(work, "add", "--", "tools/proof_plan.toml")
    _git(work, "commit", "-q", "--no-verify", "-m", "landing policy")
    _git(work, "push", "-q", "origin", "HEAD:main")


def test_land_commits_its_declared_repairs_before_the_precheck(
    drv, origin_and_clone, tmp_path, monkeypatch, capsys
):
    from tools import molt_dev_queue as queue
    from tools.molt_dev_precheck import REPAIR_SUBJECT

    _, work = origin_and_clone
    seen = tmp_path / "gate-saw.txt"
    # The repair records what changed since the bound base; the gate sees
    # only what the repaired commit contains.
    _publish_policy(
        work,
        "repair_toolchains = []\n"
        # Idempotent, as every declared repair is: its own output is excluded.
        'repair = ["git diff --name-only {integration_upstream_commit} HEAD'
        " -- . ':(exclude)repaired.txt' > repaired.txt\"]\n"
        f"always = [{json.dumps(f'git show HEAD:repaired.txt HEAD:late.txt > {shlex.quote(str(seen))}')}]\n",
    )
    lane = work.parent / "lane-repair"
    _lane(work, "repair", {"a.py": "a = 1\n", "repaired.txt": "\n"})
    # Main moves after branching. The gate must see both the repair and main's file.
    _commit_file(work, "late.txt", "late\n", "main moves")
    _git(work, "push", "-q", "origin", "HEAD:main")
    before = _git(lane, "rev-parse", "HEAD").stdout.strip()

    assert _land_without_runner(drv, monkeypatch, lane, "--precheck-only") == (EXIT_OK)

    repaired = _git(lane, "rev-parse", "HEAD").stdout.strip()
    upstream = _git(work, "rev-parse", "HEAD").stdout.strip()
    assert _git(lane, "log", "-1", "--format=%P", f"{repaired}^").stdout.split() == [
        before,
        upstream,
    ]
    assert _git(lane, "log", "-1", "--format=%s", repaired).stdout.strip() == (
        REPAIR_SUBJECT
    )
    assert _git(
        lane, "diff-tree", "--no-commit-id", "--name-only", "-r", repaired
    ).stdout.split() == ["repaired.txt"]
    assert seen.read_text(encoding="utf-8").split() == ["a.py", "late"]
    assert _git(lane, "status", "--porcelain").stdout == ""
    assert queue.pending(queue.queue_paths(lane)) == []
    # The landing finds nothing more to repair and queues the repaired tip.
    assert _land_without_runner(drv, monkeypatch, lane) == EXIT_OK
    assert _git(lane, "rev-parse", "HEAD").stdout.strip() == repaired
    assert [item.head for item in queue.pending(queue.queue_paths(lane))] == [repaired]


def test_land_repair_commit_runs_the_installed_hooks(
    drv, origin_and_clone, tmp_path, monkeypatch
):
    from tools import molt_dev_queue as queue

    _, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    _publish_policy(
        work,
        'repair_toolchains = []\nrepair = ["printf repaired > repaired.txt"]\n'
        f"always = [{json.dumps(f'echo run >> {shlex.quote(str(counter))}')}]\n",
    )
    lane = work.parent / "lane-hooked"
    head = _lane(work, "hooked", {"a.py": "a = 1\n", "repaired.txt": "\n"})
    # The lane shares its clone's hooks; this commit-msg hook refuses every
    # message and records that Git ran it.
    ran = tmp_path / "hook-ran.txt"
    hooks = Path(_git(lane, "rev-parse", "--git-common-dir").stdout.strip())
    hooks = (hooks if hooks.is_absolute() else lane / hooks) / "hooks"
    hooks.mkdir(exist_ok=True)
    hook = hooks / "commit-msg"
    hook.write_text(
        f'#!/bin/sh\ncat "$1" > {shlex.quote(str(ran))}\n'
        "echo 'commit-msg: refused by policy' >&2\nexit 1\n",
        encoding="utf-8",
    )
    hook.chmod(0o755)

    with pytest.raises(CandidateFailure, match="refused by policy"):
        _land_without_runner(drv, monkeypatch, lane)

    from tools.molt_dev_precheck import REPAIR_SUBJECT

    assert ran.read_text(encoding="utf-8").strip() == REPAIR_SUBJECT
    assert _git(lane, "rev-parse", "HEAD").stdout.strip() == head
    assert not counter.exists()
    assert queue.pending(queue.queue_paths(lane)) == []


def test_land_queues_nothing_when_a_declared_repair_fails(
    drv, origin_and_clone, monkeypatch
):
    from tools import molt_dev_queue as queue

    _, work = origin_and_clone
    _publish_policy(
        work,
        'repair_toolchains = []\nrepair = ["false"]\nalways = ["true"]\n',
    )
    lane = work.parent / "lane-unrepairable"
    head = _lane(work, "unrepairable", {"a.py": "a = 1\n"})

    with pytest.raises(CandidateFailure, match="repair failed: false"):
        _land_without_runner(drv, monkeypatch, lane)

    assert _git(lane, "rev-parse", "HEAD").stdout.strip() == head
    assert queue.pending(queue.queue_paths(lane)) == []


_LANE_TOOL_POLICY = """
[[toolchain_policy]]
name = "lane-tool"
executable = "git"
version_args = ["--version"]
version_pattern = ".*"
setup_value = "git package"
setup_evidence = ["host::install git"]
[[matrix_cell]]
id = "lane-cell"
[[command]]
id = "lane-command"
cell = "lane-cell"
toolchains = ["lane-tool"]
"""


_CARGO_TOOL_POLICY = """
[[toolchain_policy]]
name = "cargo"
executable = "git"
version_args = ["--version"]
version_pattern = ".*"
setup_value = "git package"
setup_evidence = ["host::install git"]
"""


def _try_run_policy(counter: Path, *, try_gate: str, cargo: bool = False) -> str:
    # Both rules use a toolchain outside PRECHECK_TOOLCHAINS; only the rule
    # that declares `precheck` runs in the lane. A `cargo` try gate is a Cargo
    # gate by its typed target access, as the landing tool reads it.
    lint_tools = (
        '["lane-tool", "cargo"]\ncargo_target_access = "isolated"'
        if cargo
        else '["lane-tool"]'
    )
    return (
        f"""
always = [{json.dumps(f"echo static >> {shlex.quote(str(counter))}")}]
[[rule]]
name = "lane-lint"
toolchains = {lint_tools}
precheck = true
globs = ["**"]
gates = [{json.dumps(try_gate)}]
[[rule]]
name = "batch-build"
toolchains = ["lane-tool"]
globs = ["**"]
gates = [{json.dumps(f"echo batch >> {shlex.quote(str(counter))}")}]
"""
        + _LANE_TOOL_POLICY
        + (_CARGO_TOOL_POLICY if cargo else "")
    )


def test_land_precheck_runs_precheck_rules_in_the_lane_and_leaves_builds(
    drv, origin_and_clone, tmp_path, monkeypatch
):
    _, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    _publish_policy(
        work,
        _try_run_policy(counter, try_gate=f"echo try >> {shlex.quote(str(counter))}"),
    )
    lane = work.parent / "lane-try"
    _lane(work, "try", {"a.py": "a = 1\n"})

    assert _land_without_runner(drv, monkeypatch, lane, "--precheck-only") == (EXIT_OK)

    assert sorted(counter.read_text(encoding="utf-8").split()) == ["static", "try"]


def test_land_static_only_runs_static_gates_and_skips_the_try_run(
    drv, origin_and_clone, tmp_path, monkeypatch
):
    """The fast path's mandatory tier: static gates only, nothing queued."""
    from tools import molt_dev_queue as queue

    _, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    _publish_policy(
        work,
        _try_run_policy(counter, try_gate=f"echo try >> {shlex.quote(str(counter))}"),
    )
    lane = work.parent / "lane-static"
    _lane(work, "static", {"a.py": "a = 1\n"})

    assert _land_without_runner(drv, monkeypatch, lane, "--static-only") == EXIT_OK

    assert counter.read_text(encoding="utf-8").split() == ["static"]
    assert queue.pending(queue.queue_paths(lane)) == []
    with pytest.raises(SystemExit):
        drv.build_parser().parse_args(
            ["land", "--repo", str(lane), "--static-only", "--precheck-only"]
        )


@pytest.fixture(autouse=True)
def _postsubmit_starts(monkeypatch: pytest.MonkeyPatch) -> list[Path]:
    """Every landing starts the postsubmit runner (HF-937); a test records it
    instead of spawning a runner against its scratch remote."""
    started: list[Path] = []
    detach = molt_dev.cmd_detached_run

    def launch(args: argparse.Namespace) -> int:
        if args.name.startswith("postsubmit-"):
            started.append(Path(args.cwd))
            return EXIT_OK
        return detach(args)

    monkeypatch.setattr(molt_dev, "cmd_detached_run", launch)
    return started


@pytest.fixture(autouse=True)
def _no_first_launch_probe(monkeypatch: pytest.MonkeyPatch) -> None:
    """A fast landing probes the host's first-launch check once; a test of
    the landing itself does not depend on this host's assessment queue."""
    from tools import molt_dev_land_fast

    monkeypatch.setattr(
        molt_dev_land_fast,
        "host_first_launch_check",
        lambda host_os=None: molt_dev_land_fast.FirstLaunchCheck.NONE,
    )


def test_land_fast_refuses_to_start_while_first_launches_stall(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    """One probe, before any gate: a stalled first launch refuses the landing
    with the cause and the measured time; a host without the check probes
    nothing."""
    from tools import molt_dev_land_fast as land_fast

    probed: list[Path] = []

    def stalled(interpreter: Path) -> tuple[int, float, str]:
        probed.append(interpreter)
        return 0, 82.4, ""

    monkeypatch.setattr(land_fast, "_launch_fresh_copy", stalled)
    interpreter = tmp_path / "python3.12"
    with pytest.raises(DriverError) as refused:
        land_fast.refuse_first_launch_stall(
            land_fast.FirstLaunchCheck.SYSPOLICY, interpreter
        )
    message = str(refused.value)
    assert "82.4 s measured" in message
    assert "macOS syspolicyd assessment" in message
    assert "HF-1059" in message
    assert probed == [interpreter]
    land_fast.refuse_first_launch_stall(land_fast.FirstLaunchCheck.NONE, interpreter)
    assert probed == [interpreter]
    # The gate host's OS decides: a Linux farm host has no check to probe.
    assert (
        land_fast.host_first_launch_check(land_fast.HostOS.LINUX)
        is land_fast.FirstLaunchCheck.NONE
    )


# The farm executor of a test whose farm is x86_64 Linux on the pinned minor.
_X86_LINUX_FARM = (ExecutionIdentity(HostOS.LINUX, "x86_64", "3.12"),)


def _land_fast(drv, lane: Path, *extra: str) -> int:
    args = drv.build_parser().parse_args(
        ["land", "--repo", str(lane), "--candidate-controller", "--fast", *extra]
    )
    return args.func(args)


def test_land_fast_requires_subject_before_waiting_for_main(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    monkeypatch: pytest.MonkeyPatch,
) -> None:

    def unexpected_lease(repo: Path, *, wait: bool) -> None:
        pytest.fail("invalid fast landing requested the main writer lease")

    monkeypatch.setattr(drv, "integration_lease", unexpected_lease)
    _, work = origin_and_clone
    with pytest.raises(DriverError, match="needs --subject"):
        _land_fast(drv, work, "--subject", "  ")


def _remote_main(work: Path) -> str:
    return _git(work, "ls-remote", "origin", "refs/heads/main").stdout.split()[0]


def test_differential_replay_requires_a_pass_for_each_new_program(
    drv: ModuleType, origin_and_clone: tuple[Path, Path], tmp_path: Path
) -> None:
    from tools import landing_verdicts as admission
    from tools.molt_dev_policy import LandingMode, changed_differential_gate
    from tools.molt_dev_try_run import TryRunClock

    _, work = origin_and_clone
    git = drv.Git(work)
    base = git.head_sha()
    name = "tests/differential/basic/new.py"
    (work / name).parent.mkdir(parents=True, exist_ok=True)
    (work / name).write_text("print(1)\n", encoding="utf-8")
    _git(work, "add", "--", name)
    _git(work, "commit", "-qm", "add a program")
    head = git.head_sha()
    mode = LandingMode.PRESUBMIT
    gate = changed_differential_gate((name,), mode)
    changes = admission.DifferentialChanges.between(git, base, head)
    old = "tests/differential/basic/old.py"
    mixed = changed_differential_gate((name, old), mode)
    assert changes.base_gate(mixed) == changed_differential_gate((old,), mode)

    def verdict(status: str) -> admission.Outcome:
        deleted = status == "deleted"
        before, after = (head, base) if deleted else (base, head)
        directory = tmp_path / status
        directory.mkdir()
        passed = status not in {"fail", "timeout"}
        if not deleted:
            row = {"record_type": "test", "file": name, "resolved_status": status}
            if status == "timeout":
                row.update(resolved_status="fail", reason_tag="timeout")
            (directory / "gate-001.stdout.jsonl").write_text(
                json.dumps(row) + "\n", encoding="utf-8"
            )
            admission.record_unit(
                gate,
                1,
                directory,
                repo=work,
                output=directory,
                commit=after,
                passed=passed,
                returncode=0 if passed else 1,
                pytest=False,
                mode=mode,
            )
        return admission.compare_selection(
            git,
            base=before,
            head=after,
            programs=admission.DifferentialChanges.between(git, before, after),
            session_id="programs",
            toolchain_root=tmp_path,
            gates=[] if deleted else [gate],
            failed=[] if passed else [gate],
            outputs=[(directory, None)],
            incomplete=False,
            advanced=lambda: False,
            clock=TryRunClock("comparison", 60),
        ).outcome

    assert verdict("pass") is admission.Outcome.LANDED
    assert verdict("fail") is admission.Outcome.REFUSED
    assert verdict("skip") is admission.Outcome.REFUSED
    assert verdict("deleted") is admission.Outcome.REFUSED
    assert verdict("timeout") is admission.Outcome.UNDECIDED


def test_base_replay_refuses_toolchain_drift_before_running(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from tools.landing_verdicts import DifferentialChanges, Outcome, compare_selection
    from tools.molt_dev_try_run import TryRunClock

    _, work = origin_and_clone
    counter = tmp_path / "runs"
    command = f"echo try >> {shlex.quote(str(counter))}"
    _publish_policy(work, _try_run_policy(counter, try_gate=command))
    head = _remote_main(work)
    candidate = tmp_path / "candidate-tools"
    other = tmp_path / "other-tools"
    canonical = drv.gate_environment

    def drift(
        repo: Path, *, session_id: str, toolchain_root: Path, create_dirs: bool
    ) -> ProcessEnvironmentBuilder:
        env = canonical(
            repo,
            session_id=session_id,
            toolchain_root=toolchain_root,
            create_dirs=create_dirs,
        )
        assert Path(env["MOLT_TARGET_ROOT"]) == candidate
        env["MOLT_TARGET_ROOT"] = str(other)
        return env

    monkeypatch.setattr(drv, "gate_environment", drift)
    result = compare_selection(
        drv.Git(work),
        base=head,
        head=head,
        programs=DifferentialChanges.between(drv.Git(work), head, head),
        session_id="drift",
        toolchain_root=candidate,
        gates=[SelectedGate(command, ("lane-tool",))],
        failed=[],
        outputs=[],
        incomplete=False,
        advanced=lambda: False,
        clock=TryRunClock("comparison", 60),
    )
    assert result.outcome is Outcome.UNDECIDED
    assert "toolchain root mismatch" in result.detail
    assert str(candidate) in result.detail and str(other) in result.detail
    assert not counter.exists()


@pytest.mark.parametrize("red_main", [False, True, "unchanged"])
def test_land_fast_merges_main_tests_the_merge_and_pushes_its_receipted_commit(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    tmp_path: Path,
    _postsubmit_starts: list[Path],
    red_main: bool | Literal["unchanged"],
) -> None:
    """The not-rocket-science rule: main advances to exactly the tested tree."""
    from tools import landing_receipt, molt_dev_queue

    _, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    required = "absent.py" if red_main == "unchanged" else "a.py"
    _publish_policy(
        work,
        _try_run_policy(
            counter,
            try_gate=f"echo try >> {shlex.quote(str(counter))} && (test -f {required} || (echo missing && exit 1))",
        ),
    )
    lane = work.parent / "lane-fast"
    _lane(work, "fast", {"a.py": "a = 1\n"})
    late = _commit_file(work, "late.txt", "late\n", "main moves")
    _git(work, "push", "-q", "origin", "HEAD:main")

    if red_main:
        _record_red_gate(
            work,
            SelectedGate(f"echo repair >> {shlex.quote(str(counter))}", ("lane-tool",)),
        )
    assert _land_fast(drv, lane, "--subject", "Land the fast lane") == EXIT_OK

    landed = _remote_main(work)
    assert not lane.exists()  # the landing retired its own checkout
    tested = _git(work, "rev-parse", f"{landed}^").stdout.strip()
    # The tested commit merges main into the lane; the landing commit is empty.
    assert _git(work, "rev-parse", f"{tested}^2").stdout.strip() == late
    assert (
        _git(work, "rev-parse", f"{landed}^{{tree}}").stdout
        == _git(work, "rev-parse", f"{tested}^{{tree}}").stdout
    )
    assert sorted(counter.read_text(encoding="utf-8").split()) == (
        ["static", "try", "try"] if red_main else ["static", "try"]
    )
    receipt = landing_receipt.read_receipt(
        drv._git_common_directory(work),
        tree=_git(work, "rev-parse", f"{landed}^{{tree}}").stdout.strip(),
        base=late,
    )
    assert receipt is not None
    assert receipt["commits"] == [tested, landed]
    if red_main:
        assert receipt["red"]["verdict_commit"] == late
        assert len(receipt["red"]["base_failures"]) == 1
        red = receipt["red"]
        if red_main == "unchanged":
            assert red["change"] == "unchanged"
            assert red["candidate_failures"] == red["base_failures"]
        else:
            assert red["change"] == "reduced"
            assert red["candidate_failures"] == []
    # Only passes are reusable. A retained failure belongs solely in red.
    phases = [gate["phase"] for gate in receipt["gates"]]
    assert phases == (["static"] if red_main == "unchanged" else ["static", "try-run"])
    assert receipt["deferred_to_postsubmit"] == (
        [f"echo batch >> {shlex.quote(str(counter))}"]
    )
    message = _git(work, "log", "-1", "--format=%B", landed).stdout
    assert message.startswith("Land the fast lane\n\nLanded by molt_dev.py land --fast")
    if red_main:
        assert "passed on base" not in message
        assert f"failures {receipt['red']['change']}" in message
    assert "Deferred to postsubmit: echo batch >>" in message
    assert (
        molt_dev_queue.main_red_verdict(molt_dev_queue.queue_paths(work)) is not None
    ) is bool(red_main)
    assert message.rstrip().endswith(
        f"Receipt: landing-receipts/{receipt['tree']}.{late}.json"
    )
    # The landing started postsubmit once, from the main checkout.
    assert _postsubmit_starts == [work]


@pytest.mark.parametrize("exact", [True, False])
def test_land_fast_carries_only_exact_consumer_statics(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    tmp_path: Path,
    exact: bool,
) -> None:
    from tools import consumer_gate, landing_receipt

    _, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    static = f"echo static >> {shlex.quote(str(counter))}"
    _publish_policy(
        work,
        _try_run_policy(counter, try_gate=f"echo try >> {shlex.quote(str(counter))}"),
    )
    lane = work.parent / "lane-fast-consumer"
    _lane(work, "fast-consumer", {"a.py": "a = 1\n"})
    base = _remote_main(work)
    tree = _git(lane, "rev-parse", "HEAD^{tree}").stdout.strip()
    path = consumer_gate.receipt_path(lane, tree)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        json.dumps(
            {
                "schema": consumer_gate.SCHEMA,
                "tree": tree,
                "status": "success",
                "exact": exact,
                "static_gates": [static],
                "importers": [],
            }
        ),
        encoding="utf-8",
    )

    assert (
        _land_fast(drv, lane, "--subject", "Land with exact consumer statics")
        == EXIT_OK
    )

    assert sorted(counter.read_text(encoding="utf-8").split()) == (
        ["try"] if exact else ["static", "try"]
    )
    receipt = landing_receipt.read_receipt(
        drv._git_common_directory(work), tree=tree, base=base
    )
    assert receipt is not None
    assert {gate["phase"] for gate in receipt["gates"]} == (
        {"consumer", "try-run"} if exact else {"static", "try-run"}
    )


def test_land_fast_runs_its_try_run_on_the_farm_host_when_set(
    drv, origin_and_clone, tmp_path, monkeypatch
):
    """The scheduler sends the try run to the farm; the static gates,
    the merge, the receipt and the push stay on the Mac."""
    from tools import landing_receipt, trunk_landing
    from tools.molt_dev_try_run import TryPhase
    from tools.molt_dev_gates import display

    _, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    try_gate = f"echo try >> {shlex.quote(str(counter))}"
    _publish_policy(work, _try_run_policy(counter, try_gate=try_gate))
    lane = work.parent / "lane-farm"
    _lane(work, "farm", {"a.py": "a = 1\n"})
    monkeypatch.setattr(trunk_landing, "farm_platform", lambda *_: _X86_LINUX_FARM)
    # The fake farm admits at once (molt_dev_precheck._farm_wait).
    monkeypatch.setattr(
        trunk_landing, "place_run", lambda *_, **__: ("f", {"candidates": {"f": {}}})
    )
    logs = tmp_path / "farm-logs"
    logs.mkdir()
    sent: list[tuple[str, ...]] = []

    def remote(
        repo: Path,
        commit: str,
        gates: Sequence[SelectedGate],
        *,
        config: GateConfig,
        purpose: trunk_landing.FarmPurpose,
        limit: trunk_landing.RunLimit,
    ) -> trunk_landing.RemoteRun:
        assert not limit.stopped()
        limit.report(TryPhase.WAITING, "exec pid 42")
        limit.report(TryPhase.RUNNING)
        assert commit == _git(lane, "rev-parse", "HEAD").stdout.strip()
        sent.extend(display(gate.command) for gate in gates)
        (logs / "gate-001.stdout.log").write_text("ok\n", encoding="utf-8")
        return trunk_landing.RemoteRun(
            [(2.5, display(gate.command)) for gate in gates], logs, None
        )

    monkeypatch.setattr(trunk_landing, "run_remote", remote)
    base = _git(work, "rev-parse", "HEAD").stdout.strip()
    assert _land_fast(drv, lane, "--subject", "Land the farm lane") == EXIT_OK

    # Only the static gate ran here; the farm ran the try run.
    assert counter.read_text(encoding="utf-8").split() == ["static"]
    assert sent == [try_gate]
    landed = _remote_main(work)
    receipt = landing_receipt.read_receipt(
        drv._git_common_directory(work),
        tree=_git(work, "rev-parse", f"{landed}^{{tree}}").stdout.strip(),
        base=base,
    )
    assert receipt is not None
    assert [gate["phase"] for gate in receipt["gates"]] == ["static", "try-run"]
    assert receipt["admission"]["phase"] == "running"


def test_land_fast_runs_gates_bound_to_this_hosts_cells_here_not_on_the_farm(
    drv, origin_and_clone, tmp_path, monkeypatch
):
    """A gate the farm's OS cannot admit (a Mac portability cell) runs on the
    Mac after the farm's share; one refused gate no longer refuses the whole
    remote run (2026-11-07, landing 43)."""
    from tools import landing_receipt, trunk_landing
    from tools.molt_dev_policy import GateConfig

    _, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    try_gate = f"echo try >> {shlex.quote(str(counter))}"
    _publish_policy(work, _try_run_policy(counter, try_gate=try_gate))
    lane = work.parent / "lane-farm-split"
    _lane(work, "farm-split", {"a.py": "a = 1\n"})
    monkeypatch.setattr(trunk_landing, "farm_platform", lambda *_: _X86_LINUX_FARM)
    # The fake farm admits at once (molt_dev_precheck._farm_wait).
    monkeypatch.setattr(
        trunk_landing, "place_run", lambda *_, **__: ("f", {"candidates": {"f": {}}})
    )
    sent: list[object] = []

    def remote(
        repo: Path,
        commit: str,
        gates: Sequence[SelectedGate],
        *,
        config: GateConfig,
        purpose: trunk_landing.FarmPurpose,
    ) -> trunk_landing.RemoteRun:
        sent.extend(gates)
        raise AssertionError("no gate here is admissible on the farm")

    monkeypatch.setattr(trunk_landing, "run_remote", remote)
    # The farm's OS finds every try gate foreign (as for a Mac-cell gate); this
    # host's own admission keeps the real rule.
    farm_foreign = frozenset({"farm-foreign"})
    real_foreign, real_runs_on = GateConfig.foreign_cells, GateConfig.runs_on
    farm = (ExecutionIdentity(HostOS.LINUX, "farm-arch", "3.12"),)
    monkeypatch.setattr(trunk_landing, "farm_platform", lambda *_: farm)
    # The fake farm admits at once (molt_dev_precheck._farm_wait).
    monkeypatch.setattr(
        trunk_landing,
        "place_run",
        lambda *_args, **_options: ("f", {"candidates": {"f": {}}}),
    )
    monkeypatch.setattr(
        GateConfig,
        "foreign_cells",
        lambda self, *executors: (
            farm_foreign if executors == farm else real_foreign(self, *executors)
        ),
    )
    monkeypatch.setattr(
        GateConfig,
        "runs_on",
        staticmethod(
            lambda gate, foreign: (
                False if foreign == farm_foreign else real_runs_on(gate, foreign)
            )
        ),
    )
    base = _git(work, "rev-parse", "HEAD").stdout.strip()
    assert _land_fast(drv, lane, "--subject", "Land the split lane") == EXIT_OK

    assert sent == []
    assert counter.read_text(encoding="utf-8").split() == ["static", "try"]
    landed = _remote_main(work)
    receipt = landing_receipt.read_receipt(
        drv._git_common_directory(work),
        tree=_git(work, "rev-parse", f"{landed}^{{tree}}").stdout.strip(),
        base=base,
    )
    assert receipt is not None
    assert [gate["phase"] for gate in receipt["gates"]] == ["static", "try-run"]


def test_gate_routing_follows_the_executing_hosts_os(tmp_path: Path) -> None:
    """A portability cell admits only an executor equal in OS, architecture
    and interpreter minor; a gate bound only to foreign cells runs on
    another executor, an unbound gate anywhere."""
    from tools.cross_run import ExecutionIdentity, HostOS
    from tools.molt_dev_policy import SelectedGate

    config = GateConfig.parse(
        """
always = ["true"]
[[matrix_cell]]
id = "mac-queue"
os = "macos"
arch = "aarch64"
python = "3.12"
profile = "portability"
[[matrix_cell]]
id = "linux-queue"
os = "linux"
arch = "x86_64"
python = "3.12"
profile = "portability"
[[matrix_cell]]
id = "any-host"
""",
        "routing cells",
        root=tmp_path,
    )
    mac = ExecutionIdentity(HostOS.MACOS, "aarch64", "3.12")
    gate_host = ExecutionIdentity(HostOS.LINUX, "x86_64", "3.12")
    arm_guest = ExecutionIdentity(HostOS.LINUX, "aarch64", "3.12")
    assert config.foreign_cells(gate_host) == frozenset({"mac-queue"})
    assert config.foreign_cells(mac) == frozenset({"linux-queue"})
    # 2026-12-18: the OS alone admitted the x86_64 cell on the aarch64 guest.
    assert config.foreign_cells(arm_guest) == frozenset({"mac-queue", "linux-queue"})
    assert config.foreign_cells(
        ExecutionIdentity(HostOS.LINUX, "x86_64", "3.15")
    ) == frozenset({"mac-queue", "linux-queue"})
    assert config.foreign_cells(arm_guest, gate_host) == frozenset({"mac-queue"})
    farm = config.foreign_cells(gate_host)
    mac_gate = SelectedGate("pytest tests/q.py", ("python",), cells=("mac-queue",))
    both = SelectedGate(
        "pytest tests/b.py", ("python",), cells=("mac-queue", "any-host")
    )
    unbound = SelectedGate("pytest tests/u.py", ("python",))
    assert not config.runs_on(mac_gate, farm)
    assert config.runs_on(both, farm)
    assert config.runs_on(unbound, farm)
    assert config.runs_on(mac_gate, config.foreign_cells(mac))
    assert config.refused(arm_guest, [mac_gate, both, unbound]) == (mac_gate,)


@pytest.mark.parametrize("collection_failed", [False, True])
def test_land_fast_receipt_reads_counts_from_each_gate_log(
    tmp_path: Path, collection_failed: bool
) -> None:
    """Counts come from each gate's log."""
    from tools.molt_dev_land_fast import _receipt_for
    from tools.molt_dev_policy import PRECHECK_BUDGET, SelectedGate
    from tools.molt_dev_precheck import GateRun, PrecheckResult
    from tools.molt_dev_try_run import TryRunClock

    static = SelectedGate("python -m ruff check .", ("python",))
    crates = SelectedGate(
        "python tools/check_changed_crate_tests.py --base x", ("python",)
    )
    readers = SelectedGate(
        ("python", "-m", "pytest", "tests/a.py"), ("python",), pytest=True
    )
    batch = SelectedGate("cargo test -p a", ("cargo",))
    (tmp_path / "s").mkdir()
    (tmp_path / "t").mkdir()
    (tmp_path / "s" / "gate-001.stdout.log").write_text(
        "All checks passed!\n", encoding="utf-8"
    )
    (tmp_path / "t" / "gate-001.stdout.log").write_text(
        "test result: ok. 4 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; "
        "finished in 0.01s\n",
        encoding="utf-8",
    )
    if not collection_failed:
        (tmp_path / "t" / "gate-002.stdout.log").write_text(
            "3 passed in 0.10s\n", encoding="utf-8"
        )
    precheck = PrecheckResult(
        (static, crates) if collection_failed else (static, crates, readers),
        None,
        PRECHECK_BUDGET,
        clock=TryRunClock("try", PRECHECK_BUDGET.seconds),
        runs=(
            GateRun("static", tmp_path / "s", (static,)),
            GateRun("try-run", tmp_path / "t", (crates, readers)),
        ),
        seconds=(("python -m ruff check .", 1.5),),
        outside_precheck=(batch,),
        toolchain_root=tmp_path,
    )
    receipt = _receipt_for(
        precheck,
        base="b" * 40,
        tree="a" * 40,
        head="c" * 40,
        controller=None,
        started_at="t",
        failures=("pytest collection failed",) if collection_failed else (),
    )
    expected = [
        ("static", None),
        ("try-run", {"passed": 4, "failed": 0, "skipped": 1}),
    ]
    if not collection_failed:
        expected.append(("try-run", {"passed": 3, "failed": 0, "skipped": 0}))
    assert [(g["phase"], g["counts"]) for g in receipt["gates"]] == expected
    assert receipt["status"] == ("failed" if collection_failed else "passed")
    assert receipt["gates"][0]["seconds"] == 1.5
    assert receipt["deferred_to_postsubmit"] == ["cargo test -p a"]


@pytest.mark.parametrize("red_main", [False, True])
def test_land_fast_failing_try_run_pushes_nothing_and_writes_no_receipt(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    tmp_path: Path,
    _postsubmit_starts: list[Path],
    red_main: bool,
) -> None:

    _, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    _publish_policy(work, _try_run_policy(counter, try_gate="test ! -e broken.txt"))
    base = _remote_main(work)
    lane = work.parent / "lane-fast-broken"
    _lane(work, "fast-broken", {"broken.txt": "the try run refuses this\n"})

    receipts = drv._git_common_directory(lane) / "molt" / "landing-receipts"
    if red_main:
        # A red main keeps going and writes a failed receipt; the stop is
        # still one queue row.
        _record_red_gate(work, SelectedGate("test ! -e broken.txt", ("lane-tool",)))
        assert _land_fast(drv, lane, "--subject", "Land a broken lane") == EXIT_FAIL
        assert [path.name.endswith(".failed.json") for path in receipts.iterdir()] == [
            True
        ]
    else:
        with pytest.raises(DriverError):
            _land_fast(drv, lane, "--subject", "Land a broken lane")
        assert not receipts.exists() or not any(receipts.iterdir())

    assert _remote_main(work) == base
    assert _postsubmit_starts == []
    # The stop is one queue result: its stage and reason class.
    from tools.molt_dev_queue import queue_activity, queue_paths

    [stop] = queue_activity(queue_paths(lane)).recent
    assert (stop["status"], stop["stop"]) == (
        "stopped",
        {"stage": "precheck", "reason": "candidate"},
    )
    assert stop["request"]["branch"] == "codex/fast-broken"


def test_comparison_cache_requires_the_closed_pass_on_its_own_commit(
    tmp_path: Path,
) -> None:
    from dataclasses import replace
    from tools import landing_verdicts, molt_dev_gates as gates
    from tools.molt_dev_policy import LandingMode, red_test_gates

    node = "tests/test_example.py::test_value"
    (gate,) = red_test_gates(
        [node], GateConfig.load(REPO_ROOT / "tools/proof_plan.toml")
    )
    runtime = replace(
        _heavy_runtime(gates, tmp_path, [gate], None),
        result_cache=tmp_path / "cache",
        observation_commit="0" * 40,
    )
    command = gates._local_command(1, gate, "cell", repo=tmp_path)
    source = tmp_path / "source"
    source.mkdir()
    stdout = source / "gate-001.stdout.log"
    stdout.write_text("ok", encoding="utf-8")
    _junit_report(gates.junit_path(source, 1), {node: "passed"})
    key = "f" * 64
    record = {"stdout_path": str(stdout)}
    target = tmp_path / "target"
    gates._record_gate_pass(key, command, runtime, 1.0, record)
    assert not gates._reuse_result(2, gate, key, runtime, [], target)
    landing_verdicts.record_unit(
        gate,
        1,
        source,
        repo=tmp_path,
        output=source,
        commit="0" * 40,
        passed=True,
        returncode=0,
        pytest=True,
        mode=LandingMode.PRESUBMIT,
    )
    gates._record_gate_pass(key, command, runtime, 1.0, record)
    moved = replace(runtime, observation_commit="1" * 40)
    assert not gates._reuse_result(2, gate, key, moved, [], target)
    assert not target.exists() and not runtime.passed
    assert gates._reuse_result(2, gate, key, runtime, [], target)
    (unit,) = landing_verdicts.recorded_units(target, "0" * 40)
    assert unit.gate == gate and unit.passed_tests == {node} and not unit.failures
    assert (
        gates.junit_path(target, 2).read_bytes()
        == gates.junit_path(source, 1).read_bytes()
    )


@pytest.mark.parametrize("status", ["passed", "failed"])
def test_exact_base_cache_replays_only_closed_observations(
    tmp_path: Path, status: Literal["passed", "failed"]
) -> None:
    from dataclasses import replace
    from tools import landing_verdicts, molt_dev_gates as gates
    from tools.molt_dev_policy import PytestGrant, red_test_gates

    grant = PytestGrant(2, 2 << 30)
    node = "tests/test_example.py::test_value"
    (gate,) = landing_verdicts._base_parts(
        *red_test_gates([node], GateConfig.load(REPO_ROOT / "tools/proof_plan.toml")),
        tmp_path,
        1,
        grant=grant,
    )
    assert gate.collection_command
    from tools import trunk_landing

    # The pinned judge can be the base itself. A candidate with a different
    # commit still cannot publish or consume a base observation.
    def controller_for(subject: str, *, replay: bool) -> str | None:
        request = trunk_landing.landing_request(
            subject,
            "b" * 40,
            [gate],
            config=_gate_config(),
            keep_going=True,
            purpose=trunk_landing.FarmPurpose.PRECHECK,
            base_replay=replay,
        )
        return trunk_landing._replay_controller(
            {"landing": request, "controller_commit": "0" * 40}
        )

    assert controller_for("1" * 40, replay=False) is None
    runtime = replace(
        _heavy_runtime(gates, tmp_path, [gate], None),
        result_cache=tmp_path / "cache",
        observation_commit="0" * 40,
        base_controller=controller_for("0" * 40, replay=True),
        inventories={gate.collection_command: "a" * 64},
    )
    source = tmp_path / "source"
    source.mkdir()
    target = tmp_path / "target"
    (source / "gate-001.stdout.log").write_text("closed", encoding="utf-8")
    report = gates.junit_path(source, 1)
    _junit_report(report, {node: status})
    failed = status == "failed"
    classified = (
        {"status": "failure", "failure_scope": "partition"}
        if failed
        else {"status": "success", "failure_scope": "none"}
    )

    def observe(closed: bool) -> None:
        gates._observe_attempt(
            runtime,
            gate,
            1,
            source,
            _gate_outcome(int(failed), "", "", descendants_closed=closed),
            classified,
            pytest_workers=grant.workers,
            memory_bytes=grant.memory_bytes,
        )

    observe(False)
    assert not gates._reuse_result(2, gate, None, runtime, [], target)
    complete = report.read_bytes()
    report.write_bytes(complete[:-20])
    observe(True)
    assert not gates._reuse_result(2, gate, None, runtime, [], target)
    report.write_bytes(complete)
    observe(True)
    for changed in (
        replace(runtime, observation_commit="2" * 40),
        replace(runtime, base_controller="3" * 40),
        replace(runtime, toolchains={"python": {"version": "different"}}),
        replace(runtime, inventories={gate.collection_command: "b" * 64}),
    ):
        assert not gates._reuse_result(2, gate, None, changed, [], target)
    assert not gates._reuse_result(
        2, replace(gate, cells=("other",)), None, runtime, [], target
    )
    assert not target.exists() and not runtime.failed and not runtime.passed
    assert gates._reuse_result(2, gate, None, runtime, [], target)
    assert bool(runtime.failed) == failed and bool(runtime.passed) != failed
    assert tuple(landing_verdicts.recorded_units(target, "0" * 40)) == tuple(
        landing_verdicts.recorded_units(source, "0" * 40)
    )
    slot = gates._base_observation(gate, 1, runtime)
    assert slot is not None
    # A part never answers for the whole gate, for another part, or the
    # reverse: a whole record here, and a part's record after it.
    other = node + "_other"
    lists = ((other,), tuple(sorted((node, other))))
    carried = replace(gate, settled=lists[0], known=lists[1])
    ran = gates.OpenNodes((node,), (other,))

    def partial(selection: gates.OpenNodes) -> gates.GateRuntime:
        return replace(
            runtime, open_nodes={(gate.collection_command, *lists): selection}
        )

    # A session of one worker has a fixed order, and an open test can need an
    # earlier one: it runs whole.
    serial = replace(carried, pytest_grant=PytestGrant(1, 1 << 30))
    assert gates._open_nodes(serial, partial(ran)) is None
    assert not gates._reuse_result(2, carried, None, partial(ran), [], target)
    runtime, whole = partial(ran), runtime
    gate, whole_gate = carried, gate
    observe(True)
    assert not gates._reuse_result(2, whole_gate, None, whole, [], target)
    for selection in (
        gates.OpenNodes((other,), (node,)),
        gates.OpenNodes((node, other), ()),
        # The same run, but it would not report ``other``: a pass of it could
        # then read as a gain.
        gates.OpenNodes((node,), ()),
    ):
        changed = replace(
            whole,
            open_nodes={(gate.collection_command, *lists): selection},
        )
        assert not gates._reuse_result(2, gate, None, changed, [], target)
    part = tmp_path / "part"
    assert gates._reuse_result(2, gate, None, runtime, [], part)
    # It reports what it did not run, so a candidate pass of it is no gain.
    (unit,) = landing_verdicts.recorded_units(part, "0" * 40)
    assert unit.skipped_tests == {other}
    runtime, gate = whole, whole_gate
    observe(True)
    slot.path.with_suffix(".junit.xml").write_bytes(complete[:-20])
    assert not gates._reuse_result(3, gate, None, runtime, [], target)
    # Only a base whose collection left no open node closes without a run. It
    # records no failure and no pass, and stores nothing.
    closed = tmp_path / "closed"
    skipped = node + "_skipped"
    carried = replace(gate, settled=(node,), known=(node, skipped))
    answered = replace(
        runtime,
        open_nodes={
            (gate.collection_command, (node,), (node, skipped)): gates.OpenNodes(
                (), (node, skipped)
            )
        },
        passed=[],
        failed=[],
    )
    # The collection answered for one settled list and one report: no
    # list, or another list of either kind, has no answer and runs.
    assert not gates._settled_base(4, carried, runtime, [], closed)
    assert not gates._settled_base(4, gate, answered, [], closed)
    assert not gates._settled_base(
        4, replace(carried, settled=("other",)), answered, [], closed
    )
    assert not gates._settled_base(
        4, replace(carried, known=(node,)), answered, [], closed
    )
    assert not closed.exists() and not answered.passed
    assert gates._settled_base(4, carried, answered, [], closed)
    (unit,) = landing_verdicts.recorded_units(closed, "0" * 40)
    assert unit.gate == gate and not unit.failures and not unit.passed_tests
    # It reports what it collected as not run, so none of it is a gain.
    assert unit.skipped_tests == {node, skipped}
    assert answered.passed == [carried] and not answered.failed


def test_equal_failure_sets_require_the_same_observation_and_passing_statics() -> None:
    from tools import landing_verdicts as admission, molt_dev_queue as queue
    from tools.molt_dev_policy import FailureKind, MainFailure

    def compare(gate: SelectedGate, output: str) -> admission.Decision:
        failure = MainFailure(FailureKind.GATE, "check", gate)
        key = admission.gate_key(gate)
        before = admission.FailureId(FailureKind.GATE, key, "cell", "original")
        after = admission.FailureId(FailureKind.GATE, key, "cell", output)
        return admission.decide(
            base="base",
            verdict=queue.RedVerdict("base", (failure,), (before,)),
            failed=(gate,),
            uncovered=(),
            absent={},
            observations=(
                admission.Unit(gate, "cell", frozenset({after}), frozenset()),
            ),
        )

    trial = SelectedGate("check", ("lane-tool",))
    equal = compare(trial, "original")
    assert equal.outcome is admission.Outcome.LANDED
    assert equal.red is not None and equal.red["change"] == "unchanged"
    assert equal.red["candidate_failures"] == equal.red["base_failures"]
    assert compare(trial, "different").outcome is admission.Outcome.REFUSED
    assert (
        compare(SelectedGate("check", ("python",)), "original").outcome
        is admission.Outcome.REFUSED
    )


def test_strict_repair_requires_a_pass_and_the_same_remaining_call(
    tmp_path: Path,
) -> None:
    """A smaller failure count alone also fits a skip, a crash or a new bug."""
    from dataclasses import replace

    from tools import landing_verdicts as admission, molt_dev_queue as queue
    from tools.molt_dev_policy import LandingMode, main_failures, red_test_gates

    one, two = "tests/test_x.py::test_one", "tests/test_x.py::test_two"
    (gate,) = red_test_gates(
        [one, two], GateConfig.load(REPO_ROOT / "tools/proof_plan.toml")
    )
    failures = main_failures((one, two), (), runs_pytest=lambda g: g.pytest)

    def observe(
        commit: str,
        first: str,
        change: str = "",
        *,
        replay: bool = False,
        phases: tuple[str, ...] = (),
        traceback: str = "",
    ) -> tuple[admission.Unit, ...]:
        directory = tmp_path / commit
        directory.mkdir()
        report = molt_dev_gates.junit_path(directory, 1)
        _junit_report(report, {one: first, two: "failed"})
        if first in {"setup", "teardown"} or phases:
            from molt.pytest_junit import ERROR_PHASE_PROPERTY

            properties = "".join(
                f"<property name='{ERROR_PHASE_PROPERTY}' value='{phase}'/>"
                for phase in phases
            )
            xml = report.read_text(encoding="utf-8").replace(
                "</properties></testcase>", f"{properties}</properties></testcase>", 1
            )
            if first in {"setup", "teardown"}:
                xml = xml.replace(
                    "</testcase>", "<error message='ImportError'/></testcase>", 1
                )
            report.write_text(xml, encoding="utf-8")
        if change:
            report.write_text(
                report.read_text(encoding="utf-8").replace(*change.split("/")),
                encoding="utf-8",
            )
        if traceback:
            report.write_text(
                report.read_text(encoding="utf-8").replace(
                    "<failure message='boom'/>",
                    f"<failure message='boom'>{traceback}</failure>",
                ),
                encoding="utf-8",
            )
        admission.record_unit(
            gate,
            1,
            directory,
            repo=tmp_path,
            output=directory,
            commit=commit,
            passed=False,
            returncode=1,
            pytest=True,
            base_replay=replay,
            mode=LandingMode.POSTSUBMIT if commit == "base" else LandingMode.PRESUBMIT,
        )
        return tuple(admission.recorded_units(directory, commit))

    (original,) = observe("base", "failed")
    verdict = queue.RedVerdict("base", failures, tuple(original.failures))

    def check(
        units: tuple[admission.Unit, ...],
        base: str = "base",
        *,
        absent: dict[str, admission.Retirement | None] | None = None,
    ) -> admission.Outcome:
        return admission.decide(
            base=base,
            verdict=verdict,
            failed=(gate,),
            uncovered=failures,
            absent=absent or {},
            observations=units,
        ).outcome

    remaining = (
        replace(
            original,
            failures=frozenset(f for f in original.failures if f.subject == two),
        ),
    )
    assert check(remaining, absent={one: None}) is admission.Outcome.UNDECIDED
    ruling = admission.Retirement("HF-1", "src/molt/retired.py", "a" * 40)
    assert check(remaining, absent={one: ruling}) is admission.Outcome.LANDED
    fixed = observe("fixed", "passed")
    assert check(fixed) is admission.Outcome.LANDED
    assert check(fixed, "moved") is admission.Outcome.UNDECIDED
    assert check(observe("skipped", "skipped")) is admission.Outcome.UNDECIDED
    changed = observe("changed", "passed", "boom/other")
    decision = admission.decide(
        base="base",
        verdict=verdict,
        failed=(gate,),
        uncovered=failures,
        absent={},
        observations=changed,
    )
    assert decision.outcome is admission.Outcome.LANDED
    assert decision.red is not None
    assert decision.red["change"] == "reduced"
    after = decision.red["candidate_failures"]
    before = decision.red["base_failures"]
    changes = decision.red["diagnostic_changes"]
    assert isinstance(after, list) and isinstance(before, list)
    assert set(after) < set(before)
    assert isinstance(changes, list)
    (notice,) = changes
    assert two in notice and "red on both, diagnostic changed" in notice
    equal = admission.decide(
        base="base",
        verdict=verdict,
        failed=(gate,),
        uncovered=failures,
        absent={},
        observations=observe("still_red", "failed", "boom/other"),
    )
    # Only identities decide. A changed message is a note in the receipt.
    assert equal.outcome is admission.Outcome.LANDED
    assert equal.red is not None and equal.red["change"] == "unchanged"
    notes = equal.red["diagnostic_changes"]
    assert isinstance(notes, list) and notice in notes and len(notes) == 2
    # A traceback prints values of one run. The same message is the same failure.
    rerun = admission.decide(
        base="base",
        verdict=verdict,
        failed=(gate,),
        uncovered=failures,
        absent={},
        observations=observe("rerun", "failed", traceback="tmp_path = 1"),
    )
    assert rerun.outcome is admission.Outcome.LANDED
    assert rerun.red is not None and "diagnostic_changes" not in rerun.red
    # Reverse the repair. A passing call has now failed on its original cell.
    from tools.molt_dev import Git

    added = admission._compare_observations(
        Git(tmp_path), "fixed", "base", {gate: gate}, fixed, (original,), (gate,)
    )
    assert added.outcome is admission.Outcome.REFUSED
    assert (
        check(observe("truncated", "passed", "value='2'/value='3'"))
        is admission.Outcome.UNDECIDED
    )
    assert check((replace(fixed[0], cell="another"),)) is admission.Outcome.UNDECIDED

    # A named setup error is an obligation only. Teardown can hide a pass.
    (setup,) = observe("setup_base", "setup", replay=True, phases=("setup",))
    assert one not in setup.passed_tests
    assert {f.subject for f in setup.failures if f.observation is None} == {one}
    assert not observe("setup_candidate", "setup", phases=("setup",))
    assert not observe("missing_phase", "setup", replay=True)
    assert not observe("missing_error", "passed", replay=True, phases=("setup",))
    for phases in (
        ("teardown",),
        ("setup", "teardown"),
        ("setup", "setup"),
        ("unknown",),
    ):
        assert not observe("_".join(phases), "teardown", replay=True, phases=phases)
    verdict = queue.RedVerdict("base", failures, tuple(setup.failures))
    assert check((setup,)) is admission.Outcome.UNDECIDED
    assert check((original,)) is admission.Outcome.UNDECIDED
    assert check(remaining) is admission.Outcome.UNDECIDED
    assert check(remaining, absent={one: ruling}) is admission.Outcome.LANDED
    assert check(fixed) is admission.Outcome.LANDED


def test_cargo_comparison_requires_the_recorded_test_paths(
    tmp_path: Path, origin_and_clone: tuple[Path, Path]
) -> None:
    from tools import landing_verdicts as admission
    from tools.finding_status import LEDGER_PATH
    from tools.molt_dev import Git
    from tools.molt_dev_policy import LandingMode

    gate = SelectedGate(("cargo", "test", "--lib"), ("cargo",))

    def suite(name: str, status: str, seconds: str = "0.12") -> str:
        result = "FAILED" if status == "FAILED" else "ok"
        return (
            f"running 1 test\ntest {name} ... {status}\n"
            f"test result: {result}. {int(status == 'ok')} passed; "
            f"{int(status == 'FAILED')} failed; {int(status == 'ignored')} ignored; "
            f"0 measured; 0 filtered out; finished in {seconds}s\n"
        )

    def observe(commit: str, stdout: str, code: int) -> tuple[admission.Unit, ...]:
        directory = tmp_path / commit
        directory.mkdir()
        (directory / "gate-001.stdout.log").write_text(stdout, encoding="utf-8")
        admission.record_unit(
            gate,
            1,
            directory,
            repo=tmp_path,
            output=directory,
            commit=commit,
            passed=code == 0,
            returncode=code,
            pytest=False,
            mode=LandingMode.PRESUBMIT,
        )
        return tuple(admission.recorded_units(directory, commit))

    def compare(
        before: tuple[admission.Unit, ...], after: tuple[admission.Unit, ...]
    ) -> admission.Outcome:
        return admission._compare_observations(
            Git(tmp_path),
            "base",
            "candidate",
            {gate: gate},
            before,
            after,
            (gate,) if any(unit.failures for unit in after) else (),
        ).outcome

    good = suite("a::stable", "ok")
    failed = suite("b::broken", "FAILED")
    fixed = suite("b::broken", "ok")
    green = observe("green", good + fixed, 0)
    base = observe("base", good + failed, 101)
    assert green[0].passed_tests == {"a::stable", "b::broken"}
    assert compare(green, observe("removed", fixed, 0)) is admission.Outcome.REFUSED
    assert (
        compare(green, observe("ignored", suite("a::stable", "ignored") + fixed, 0))
        is admission.Outcome.REFUSED
    )
    assert (
        compare(
            base, observe("slower", good + suite("b::broken", "FAILED", "8.91"), 101)
        )
        is admission.Outcome.LANDED
    )
    assert compare(base, green) is admission.Outcome.LANDED
    assert compare(base, observe("missing", good, 0)) is admission.Outcome.UNDECIDED
    assert compare(green, base) is admission.Outcome.REFUSED
    empty = "running 0 tests\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 2 filtered out; finished in 0.00s\n"
    assert compare(green, observe("empty", empty, 0)) is admission.Outcome.REFUSED
    assert not observe("absent", "", 0)
    assert not observe("partial", good + "running 1 test\n", 0)
    assert not observe("duplicate", good + good, 0)
    assert not observe("build", "compilation failed\n", 101)

    # A deleted Rust test leaves by the retired-test row, as a pytest node
    # does. The row names the file; the source and the paired run prove absence.
    _, work = origin_and_clone
    lib, other = "crates/a/src/lib.rs", "crates/b/src/lib.rs"
    gone, old, kept = (
        f"    #[test]\n    fn {name}() {{}}\n" for name in ("gone", "old", "kept")
    )
    body = "mod m {\n    #[test]\n    fn stable() {}\n" + gone + old + kept + "}\n"
    module = "crates/shared/m.inc"
    files = {
        str(LEDGER_PATH): (
            f"## Open\n\n| HF-1 | feature | retired-test `{lib}::m::gone` "
            f"deleted with `{lib}`; retired-test `{lib}::m::old` renamed to "
            f"`{other}::m::stable` with the same assertions; retired-test "
            f"`{lib}::m::kept` renamed to `{lib}::n::kept` with the same assertions. |\n"
        ),
        module: "",
        "crates/a/Cargo.toml": '[package]\nname = "a"\n',
        "crates/b/Cargo.toml": '[package]\nname = "b"\n',
        lib: body,
        other: "mod m {\n    #[test]\n    fn stable() {}\n}\n",
    }
    for path, text in files.items():
        (work / path).parent.mkdir(parents=True, exist_ok=True)
        (work / path).write_text(text, encoding="utf-8")
    _git(work, "add", "--", *files)
    _git(work, "commit", "-q", "-m", "base")
    git = Git(work)
    start = git.head_sha()

    def head(text: str, *later: str, moved: str | bytes = "") -> str:
        _git(work, "checkout", "-q", "--detach", start)
        (work / module).write_bytes(
            moved.encode("utf-8") if isinstance(moved, str) else moved
        )
        for content, message in ((text, "delete\n\nRetires: HF-1"), *zip(later, later)):
            (work / lib).write_text(content, encoding="utf-8")
            _git(work, "commit", "-q", "-am", message)
        return git.head_sha()

    def retire(
        commit: str,
        after: str,
        select: tuple[str, ...] = ("-p", "a"),
        lost: str = "m::gone",
    ) -> admission.Outcome:
        selected = SelectedGate(("cargo", "test", *select, "--lib"), ("cargo",))
        run = len(list(tmp_path.iterdir()))
        units = []
        for label, stdout in (
            (f"before-{run}", stable + suite(lost, "ok")),
            (f"after-{run}", after),
        ):
            directory = tmp_path / label
            directory.mkdir()
            (directory / "gate-001.stdout.log").write_text(stdout, encoding="utf-8")
            admission.record_unit(
                selected,
                1,
                directory,
                repo=tmp_path,
                output=directory,
                commit=label,
                passed=True,
                returncode=0,
                pytest=False,
                mode=LandingMode.PRESUBMIT,
            )
            units.append(tuple(admission.recorded_units(directory, label)))
        return admission._compare_observations(
            git, start, commit, {selected: selected}, units[0], units[1], ()
        ).outcome

    stable = suite("m::stable", "ok")
    deleted = head(body.replace(gone, "").replace(old, ""))
    assert retire(deleted, stable) is admission.Outcome.LANDED
    # Reported under another status, the test is not absent.
    assert (
        retire(deleted, stable + suite("m::gone", "ignored"))
        is admission.Outcome.REFUSED
    )
    # No row names this test; a new pass beside it answers nothing.
    assert (
        retire(deleted, stable + suite("m::new", "ok"), lost="m::other")
        is admission.Outcome.REFUSED
    )
    # The same path in another crate is another test.
    assert retire(deleted, stable, ("-p", "b")) is admission.Outcome.REFUSED
    # A gate that names no package cannot bind the row's file to its run.
    assert retire(deleted, stable, ("--workspace",)) is admission.Outcome.REFUSED
    # A replacement in a crate the gate does not run answers nothing.
    assert retire(deleted, stable, lost="m::old") is admission.Outcome.REFUSED
    # A test that a cfg turned off is still in its file.
    gated = head(body.replace("fn gone", "#[cfg(any())]\n    fn gone"))
    assert retire(gated, stable) is admission.Outcome.REFUSED
    # Text that moved out of the crate into an included file still holds it.
    away = head(
        'include!("../../shared/m.inc");\n',
        moved=body.replace("fn gone", "#[cfg(any())]\n    fn gone"),
    )
    assert retire(away, stable) is admission.Outcome.REFUSED
    # So does a comment inside the definition, and a macro call with the name.
    split = head(body.replace("fn gone", "#[cfg(any())]\n    fn /* x */ gone"))
    assert retire(split, stable) is admission.Outcome.REFUSED
    called = head(body.replace(gone, "    #[cfg(any())]\n    t!(gone);\n"))
    assert retire(called, stable) is admission.Outcome.REFUSED
    # Block comments nest, also in an included file that is not Rust.
    nested = head(
        'include!("../../shared/m.inc");\n',
        moved=body.replace("fn gone", "#[cfg(any())]\n    fn /* a /* b */ c */ gone"),
    )
    assert retire(nested, stable) is admission.Outcome.REFUSED
    # A comment opener inside a string hides nothing after it.
    quoted = head(
        'include!("../../shared/m.inc");\n',
        moved='const GLOB: &str = "src/*";\n'
        + body.replace("fn gone", "#[cfg(any())]\n    fn gone"),
    )
    assert retire(quoted, stable) is admission.Outcome.REFUSED
    # A file that names the test and is not text cannot be searched.
    blob = head(body.replace(gone, "").replace(old, ""), moved=b"\xff fn gone")
    assert retire(blob, stable) is admission.Outcome.REFUSED
    # A rename keeps one definition; the old test left beside it is a loss.
    there = stable + suite("n::kept", "ok")
    renamed = head(body.replace(kept, "") + "mod n {\n" + kept + "}\n")
    assert retire(renamed, there, lost="m::kept") is admission.Outcome.LANDED
    doubled = head(
        body.replace("fn kept", "#[cfg(any())]\n    fn kept")
        + "mod n {\n"
        + kept
        + "}\n"
    )
    assert retire(doubled, there, lost="m::kept") is admission.Outcome.REFUSED
    # The citing commit must be the only change to the file.
    again = head(body.replace(gone, ""), body.replace(gone, "    // later\n"))
    assert retire(again, stable) is admission.Outcome.REFUSED


def test_a_differential_timeout_needs_a_pass_on_its_own_cell(tmp_path: Path) -> None:
    """A mixed timeout and mismatch cannot disappear by matching or skipping."""
    from dataclasses import replace

    from tools.landing_receipt import LandingBackendCargoProfile
    from tools import landing_verdicts as admission, molt_dev_queue as queue
    from tools.molt_dev_policy import LandingMode, SelectedGate, failed_gate

    gate = SelectedGate(
        "python tests/molt_diff.py a.py b.py",
        ("python", "rustc", "cargo"),
        backend=True,
    ).bind_backend_profile(LandingBackendCargoProfile.RELEASE)
    paths = queue.QueuePaths.of(tmp_path, primary_checkout=tmp_path)
    paths.evidence.mkdir(parents=True, exist_ok=True)
    receipt = paths.evidence / "base.postsubmit-result.json"
    receipt.write_text(
        json.dumps(
            {
                "schema": queue.POSTSUBMIT_SCHEMA,
                "status": "red",
                "finished_at": "2026-12-20T00:00:00+00:00",
                "commit": "base",
                "gate_output": str(tmp_path / "base"),
                "failures": [failed_gate(gate).record()],
                "failures_complete": True,
            }
        ),
        encoding="utf-8",
    )

    def attempt(commit: str, first: str, second: str) -> tuple[admission.Unit, ...]:
        directory = tmp_path / commit
        directory.mkdir()
        passed = "fail" not in (first, second)
        rows = [
            {
                "record_type": "test",
                "file": "a.py",
                "resolved_status": first,
                "reason_tag": "timeout" if first == "fail" else None,
            },
            {"record_type": "test", "file": "b.py", "resolved_status": second},
        ]
        (directory / "gate-001.stdout.jsonl").write_text(
            "".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8"
        )
        admission.record_unit(
            gate,
            1,
            directory,
            repo=tmp_path,
            output=directory,
            commit=commit,
            passed=passed,
            returncode=0 if passed else 1,
            pytest=False,
            mode=LandingMode.POSTSUBMIT if commit == "base" else LandingMode.PRESUBMIT,
        )
        return tuple(admission.recorded_units(directory, commit))

    (base,) = attempt("base", "fail", "fail")
    verdict = queue.main_red_verdict(paths)
    assert verdict is not None
    data = json.loads(receipt.read_text(encoding="utf-8"))
    data["failures_complete"] = False
    receipt.write_text(json.dumps(data), encoding="utf-8")
    incomplete = queue.main_red_verdict(paths)
    assert incomplete is not None and not incomplete.observations
    (failure,) = verdict.observations
    assert failure.observation == admission.GateTimeout(("a.py",), ("b.py",))
    assert not base.covers(failure)
    (again,) = attempt("again", "fail", "fail")
    (skipped,) = attempt("skip", "pass", "skip")
    (ok,) = attempt("ok", "pass", "pass")
    for unit in (skipped, replace(ok, cell="another cell"), base, again, ok):
        result = admission.decide(
            base="base",
            verdict=verdict,
            failed=(gate,) if unit.failures else (),
            uncovered=(),
            absent={},
            observations=(unit,),
        )
        assert result.outcome is (
            admission.Outcome.LANDED if unit is ok else admission.Outcome.UNDECIDED
        )


def test_a_base_differential_mismatch_is_a_complete_observation(
    tmp_path: Path,
) -> None:
    """Land92 passed 31 gates and was undecided.

    Its base failed one differential program by mismatch and recorded
    nothing, so the comparison could not tell a repair from a hole. A closed
    base run names each red program, and the candidate must pass it. A
    candidate mismatch still records nothing: its program is changed source,
    which can be red for a new reason. A base program that passes against an
    expected failure is no observation.
    """
    from dataclasses import replace

    from tools.landing_receipt import LandingBackendCargoProfile
    from tools import landing_verdicts as admission
    from tools.molt_dev_policy import LandingMode, SelectedGate
    from tools.molt_dev_queue import RedVerdict

    gate = SelectedGate(
        "python tests/molt_diff.py a.py b.py",
        ("python", "rustc", "cargo"),
        backend=True,
    ).bind_backend_profile(LandingBackendCargoProfile.RELEASE)

    def attempt(
        commit: str,
        first: str,
        second: str,
        reason: str | None = None,
        **oracle: object,
    ) -> admission.Unit | None:
        directory = tmp_path / commit
        directory.mkdir()
        passed = (first, second) == ("pass", "pass")
        rows = [
            {
                "record_type": "test",
                "file": "a.py",
                "resolved_status": first,
                "reason_tag": reason,
                **oracle,
            },
            {"record_type": "test", "file": "b.py", "resolved_status": second},
        ]
        (directory / "gate-001.stdout.jsonl").write_text(
            "".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8"
        )
        admission.record_unit(
            gate,
            1,
            directory,
            repo=tmp_path,
            output=directory,
            commit=commit,
            passed=passed,
            returncode=0 if passed else 1,
            pytest=False,
            mode=LandingMode.PRESUBMIT,
            base_replay=commit.startswith("base"),
        )
        return next(iter(admission.recorded_units(directory, commit)), None)

    assert attempt("base-xpass", "fail", "pass", "xpass") is None
    # Land107: CPython exits 1 on a base program. The finished oracle run is a
    # red program on the base and no observation on the candidate. A CPython
    # timeout carries the same tag and no output hash, and decides nothing.
    finished = {"cpython_returncode": 1, "cpython_stdout_sha256": "0" * 64}
    assert (
        attempt(
            "base-timeout", "uncalibrated", "pass", "no_oracle", cpython_returncode=1
        )
        is None
    )
    assert attempt("same-exit", "uncalibrated", "pass", "no_oracle", **finished) is None
    rejected = attempt("base-exit", "uncalibrated", "pass", "no_oracle", **finished)
    assert rejected is not None
    assert [f.observation for f in rejected.failures] == [
        admission.ProgramFailure("a.py")
    ]
    assert rejected.passed_tests == {"b.py"}
    assert attempt("same", "fail", "pass") is None
    base = attempt("base", "fail", "pass")
    assert base is not None
    (failure,) = base.failures
    assert failure.observation == admission.ProgramFailure("a.py")
    assert base.passed_tests == {"b.py"}
    verdict = RedVerdict(
        "base",
        (MainFailure(failure.kind, failure.subject, gate),),
        (failure,),
    )
    repaired = attempt("repaired", "pass", "pass")
    assert repaired is not None
    # A candidate that did not run the red program on its cell proves no repair.
    for unit, outcome in (
        (repaired, admission.Outcome.LANDED),
        (replace(repaired, cell="another cell"), admission.Outcome.UNDECIDED),
    ):
        result = admission.decide(
            base="base",
            verdict=verdict,
            failed=(),
            uncovered=(),
            absent={},
            observations=(unit,),
        )
        assert result.outcome is outcome, result.detail


def test_a_red_main_stop_names_the_controller_bootstrap_only_for_controller_sources(
    origin_and_clone: tuple[Path, Path],
) -> None:
    """Main's pinned controller cannot run a repair of itself; its red-main
    stop names the approved bootstrap, and only for controller sources."""
    from tools import molt_dev
    from tools.molt_dev_land_fast import controller_repair_hint

    _, work = origin_and_clone
    base = _git(work, "rev-parse", "HEAD").stdout.strip()
    _commit_file(work, "docs/note.md", "note\n", "docs only")
    docs = _git(work, "rev-parse", "HEAD").stdout.strip()
    _commit_file(work, "tools/new_driver_part.py", "X = 1\n", "controller source")
    tools = _git(work, "rev-parse", "HEAD").stdout.strip()
    git = molt_dev.Git(work)
    assert controller_repair_hint(git, base, docs, "pinned:k") == ""
    assert controller_repair_hint(git, base, tools, "candidate") == ""
    hint = controller_repair_hint(git, base, tools, "pinned:k")
    assert "tools/new_driver_part.py" in hint and "--candidate-controller" in hint


def test_land_fast_retests_when_main_moves_before_publication(
    drv, origin_and_clone, tmp_path
):
    """Replay uses the merged sources and policy after a lane retires a test."""
    origin, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    mover = work.parent / "mover"
    _git(work.parent, "clone", "-q", str(origin), str(mover))
    _git(mover, "config", "user.email", "mover@example.test")
    _git(mover, "config", "user.name", "Mover")
    marker = tmp_path / "moved-once"
    # The first try run publishes another change to main, as a queue landing would.
    move = (
        f"if [ ! -e {shlex.quote(str(marker))} ]; then touch {shlex.quote(str(marker))}"
        f" && git -C {shlex.quote(str(mover))} pull -q --no-rebase origin main"
        f" && echo moved > {shlex.quote(str(mover / 'moved.txt'))}"
        f" && git -C {shlex.quote(str(mover))} add moved.txt"
        f" && git -C {shlex.quote(str(mover))} commit -q --no-verify -m moved"
        f" && git -C {shlex.quote(str(mover))} push -q origin HEAD:main; fi"
        f" && echo try >> {shlex.quote(str(counter))}"
    )
    policy = _try_run_policy(counter, try_gate=move)
    retired_test = "tests/test_retired.py"
    _commit_file(work, retired_test, "def test_unused(): pass\n", "add test")
    _publish_policy(
        work,
        policy
        + f'\n[[command]]\npytest = ["{retired_test}"]\npytest_worker_memory_gb = 1.0\n',
    )
    lane = work.parent / "lane-fast-moved"
    _lane(work, "fast-moved", {"a.py": "a = 1\n"})
    _git(lane, "rm", "--", retired_test)
    _commit_file(lane, "tools/proof_plan.toml", policy, "retire the test")

    assert _land_fast(drv, lane, "--subject", "Land after main moved") == EXIT_OK
    assert retired_test not in _origin_tree(work)

    assert counter.read_text(encoding="utf-8").split().count("try") == 2
    landed = _remote_main(work)
    moved = _git(mover, "rev-parse", "HEAD").stdout.strip()
    assert _git(work, "merge-base", "--is-ancestor", moved, landed).returncode == 0


@pytest.mark.host("non_windows", "POSIX shell quoting for the gate")
def test_land_fast_stops_its_gates_when_main_moves_and_tests_the_new_merge(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Main's move stops the running try run at once, not at the push; the
    next attempt merges the new main and lands it."""
    origin, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    mover = work.parent / "mover"
    _git(work.parent, "clone", "-q", str(origin), str(mover))
    _git(mover, "config", "user.email", "mover@example.test")
    _git(mover, "config", "user.name", "Mover")
    marker = tmp_path / "moved-once"
    # The first run publishes to main, then would run for 60 s.
    move = (
        f"if [ ! -e {shlex.quote(str(marker))} ]; then touch {shlex.quote(str(marker))}"
        f" && git -C {shlex.quote(str(mover))} pull -q --no-rebase origin main"
        f" && git -C {shlex.quote(str(mover))} commit -q --allow-empty --no-verify -m moved"
        f" && git -C {shlex.quote(str(mover))} push -q origin HEAD:main && sleep 60; fi"
        f" && echo try >> {shlex.quote(str(counter))}"
    )
    _publish_policy(work, _try_run_policy(counter, try_gate=move))
    lane = work.parent / "lane-fast-stopped"
    _lane(work, "fast-stopped", {"a.py": "a = 1\n"})
    watched = drv._watch_landing_base
    monkeypatch.setattr(
        drv,
        "_watch_landing_base",
        lambda probe, expected: watched(probe, expected, interval=0.05),
    )

    started = time.monotonic()
    assert _land_fast(drv, lane, "--subject", "Land after a stop") == EXIT_OK

    assert time.monotonic() - started < 60
    # Only the second attempt's try run finished.
    assert counter.read_text(encoding="utf-8").split().count("try") == 1
    moved = _git(mover, "rev-parse", "HEAD").stdout.strip()
    landed = _remote_main(work)
    assert _git(work, "merge-base", "--is-ancestor", moved, landed).returncode == 0


def _publish_empty_landing(origin: Path) -> str:
    """Publish an empty commit to main, as another landing would."""
    base = _git(origin, "rev-parse", "refs/heads/main").stdout.strip()
    moved = _git(
        origin,
        "-c",
        "user.name=Mover",
        "-c",
        "user.email=mover@example.test",
        "commit-tree",
        f"{base}^{{tree}}",
        "-p",
        base,
        "-m",
        f"concurrent landing after {base}",
    ).stdout.strip()
    _git(origin, "update-ref", "refs/heads/main", moved, base)
    return moved


def _integration_lock_free(drv: ModuleType, work: Path) -> bool:
    handle = drv._try_acquire_file_lock(drv._integration_lock_path(work))
    if handle is None:
        return False
    drv._release_file_lock(handle)
    return True


def _landed_receipt(drv: ModuleType, work: Path) -> dict:
    """The receipt of main's tip, for the tree it holds and the main it left."""
    from tools import landing_receipt

    landed = _remote_main(work)
    receipt = landing_receipt.read_receipt(
        drv._git_common_directory(work),
        tree=_git(work, "rev-parse", f"{landed}^{{tree}}").stdout.strip(),
        base=_git(work, "rev-parse", f"{landed}^^2").stdout.strip(),
    )
    assert receipt is not None and landed in receipt["commits"]
    return receipt


def test_two_landing_tries_read_a_moved_main_at_once(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Git refuses the second of two fetches that move one tracking ref. Two
    tries start their fetch together while a third holds that ref; both go on."""
    import threading
    from concurrent.futures import ThreadPoolExecutor

    origin, work = origin_and_clone
    tracking = _git(work, "rev-parse", "refs/remotes/origin/main").stdout.strip()
    checkouts = [work.parent / name for name in ("try-a", "try-b")]
    for checkout in checkouts:
        _git(work, "worktree", "add", "-q", "--detach", str(checkout))
    moved = _publish_empty_landing(origin)
    ref = drv._git_common_directory(work) / "refs" / "remotes" / "origin" / "main"
    ref.parent.mkdir(parents=True, exist_ok=True)
    held = ref.with_name("main.lock")
    held.touch()
    together = threading.Barrier(2, timeout=60)
    run = drv.Git._run

    def start_together(
        self: molt_dev.Git,
        args: list[str],
        *,
        check: bool = True,
        input_text: str | None = None,
        timeout: float | None = None,
    ) -> subprocess.CompletedProcess[str]:
        if args[0] == "fetch":
            together.wait()
        return run(self, args, check=check, input_text=input_text, timeout=timeout)

    monkeypatch.setattr(drv.Git, "_run", start_together)

    def read_main(checkout: Path) -> str:
        return drv.Git(checkout).fetch_commit("origin", "main")

    with ThreadPoolExecutor(max_workers=2) as pool:
        assert list(pool.map(read_main, checkouts)) == [moved, moved]
    held.unlink()
    for checkout in checkouts:
        _git(checkout, "cat-file", "-e", f"{moved}^{{commit}}")
    assert (
        _git(work, "rev-parse", "refs/remotes/origin/main").stdout.strip() == tracking
    )


def test_land_fast_lands_during_another_landings_try_which_records_the_lost_race(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Two tries run at once. The first to publish wins; the other merges the
    main it lost to, tries again and lands on it."""
    from tools import molt_dev_land_fast as land_fast

    _, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    _publish_policy(
        work,
        _try_run_policy(counter, try_gate=f"echo try >> {shlex.quote(str(counter))}"),
    )
    base = _remote_main(work)
    slow, quick = work.parent / "lane-slow", work.parent / "lane-quick"
    _lane(work, "slow", {"slow.py": "slow = 1\n"})
    _lane(work, "quick", {"quick.py": "quick = 1\n"})
    receipt_for = cast(Callable[..., dict], land_fast._receipt_for)
    winners: list[str] = []

    def land_the_other_lane_first(*args: object, **kwargs: object) -> dict:
        if not winners:
            winners.append("")  # The nested landing writes a receipt too.
            assert _integration_lock_free(drv, work)
            with pytest.raises(DriverError, match="another landing works in"):
                _land_fast(drv, slow, "--subject", "Land the same checkout twice")
            assert _land_fast(drv, quick, "--subject", "Land quick") == EXIT_OK
            winners[0] = _remote_main(work)
        return receipt_for(*args, **kwargs)

    monkeypatch.setattr(land_fast, "_receipt_for", land_the_other_lane_first)
    assert _land_fast(drv, slow, "--subject", "Land slow") == EXIT_OK

    assert {"slow.py", "quick.py"} <= _origin_tree(work)
    receipt = _landed_receipt(drv, work)
    assert receipt["base"] == winners[0] != base
    assert receipt["attempt"] == {
        "number": 2,
        "lease": "publication",
        "lost": [{"base": base, "main": winners[0], "stage": "publish"}],
    }


def test_land_fast_tries_again_when_its_push_loses_after_the_check(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Another repository can move main between the publication check and the
    push. Git's lease refuses the push, and the landing records a lost race."""
    origin, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    _publish_policy(
        work,
        _try_run_policy(counter, try_gate=f"echo try >> {shlex.quote(str(counter))}"),
    )
    base = _remote_main(work)
    lane = work.parent / "lane-late"
    _lane(work, "late", {"a.py": "a = 1\n"})
    run = drv.Git._run
    moved: list[str] = []

    def move_before_the_first_push(
        self: molt_dev.Git,
        args: list[str],
        *,
        check: bool = True,
        input_text: str | None = None,
        timeout: float | None = None,
    ) -> subprocess.CompletedProcess[str]:
        if args[0] == "push" and not moved:
            moved.append(_publish_empty_landing(origin))
        return run(self, args, check=check, input_text=input_text, timeout=timeout)

    monkeypatch.setattr(drv.Git, "_run", move_before_the_first_push)
    assert _land_fast(drv, lane, "--subject", "Land late") == EXIT_OK

    receipt = _landed_receipt(drv, work)
    assert receipt["base"] == moved[0]
    assert receipt["attempt"] == {
        "number": 2,
        "lease": "publication",
        "lost": [{"base": base, "main": moved[0], "stage": "publish"}],
    }


def test_land_fast_ends_its_wait_for_the_integration_lock(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """The lock's queue is not fair, so a landing could wait without end. The
    stop is typed and recorded, and the finished try publishes later."""
    from tools import molt_dev_land_fast as land_fast
    from tools.driver_errors import StopReason
    from tools.molt_dev_queue import queue_activity, queue_paths

    _, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    _publish_policy(
        work,
        _try_run_policy(counter, try_gate=f"echo try >> {shlex.quote(str(counter))}"),
    )
    base = _remote_main(work)
    lane = work.parent / "lane-patient"
    _lane(work, "patient", {"a.py": "a = 1\n"})
    monkeypatch.setattr(land_fast, "INTEGRATION_LOCK_WAIT_S", 0)
    handle = drv._try_acquire_file_lock(drv._integration_lock_path(work))
    assert handle is not None
    try:
        with pytest.raises(GateStopped, match="wait bound reached") as stopped:
            _land_fast(drv, lane, "--subject", "Land patiently")
    finally:
        drv._release_file_lock(handle)
    assert stopped.value.reason is StopReason.LOCK_HELD
    assert _remote_main(work) == base
    [stop] = queue_activity(queue_paths(lane)).recent
    assert stop["stop"] == {"stage": "publish", "reason": "lock_held"}

    ran = counter.read_text(encoding="utf-8")
    assert _land_fast(drv, lane, "--subject", "Land patiently") == EXIT_OK
    assert counter.read_text(encoding="utf-8") == ran


def test_land_fast_holds_the_integration_lock_through_its_third_try(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from tools import molt_dev_land_fast as land_fast, molt_dev_queue as queue

    origin, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    _publish_policy(
        work,
        _try_run_policy(counter, try_gate=f"echo try >> {shlex.quote(str(counter))}"),
    )
    mains = [_remote_main(work)]
    lane = work.parent / "lane-loser"
    _lane(work, "loser", {"a.py": "a = 1\n"})
    receipt_for = cast(Callable[..., dict], land_fast._receipt_for)
    free: list[bool] = []

    def lose_while_the_lock_is_free(*args: object, **kwargs: object) -> dict:
        free.append(_integration_lock_free(drv, work))
        if free[-1]:
            mains.append(_publish_empty_landing(origin))
        return receipt_for(*args, **kwargs)

    follow = cast(Callable[..., None], queue.follow_main)

    def follow_after_the_lock(*args: object, **kwargs: object) -> None:
        followed.append(_integration_lock_free(drv, work))
        follow(*args, **kwargs)

    followed: list[bool] = []
    monkeypatch.setattr(queue, "follow_main", follow_after_the_lock)
    monkeypatch.setattr(land_fast, "_receipt_for", lose_while_the_lock_is_free)
    assert _land_fast(drv, lane, "--subject", "Land the loser") == EXIT_OK

    assert free == [True, True, False]
    # The lock covers the try and its push, not what follows them.
    assert followed == [True]
    receipt = _landed_receipt(drv, work)
    assert receipt["base"] == mains[2]
    assert receipt["attempt"] == {
        "number": 3,
        "lease": "whole-try",
        "lost": [
            {"base": mains[0], "main": mains[1], "stage": "publish"},
            {"base": mains[1], "main": mains[2], "stage": "publish"},
        ],
    }


def test_land_fast_compares_again_when_main_moves_during_the_base_replay(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """On a red main a comparison cut short by a move is a lost race, not a
    refusal; the landing compares against the base it lands on."""
    from tools import landing_verdicts

    origin, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    _publish_policy(
        work,
        _try_run_policy(counter, try_gate="test -f a.py || (echo missing && exit 1)"),
    )
    base = _remote_main(work)
    lane = work.parent / "lane-red-race"
    _lane(work, "red-race", {"a.py": "a = 1\n"})
    _record_red_gate(work, SelectedGate("echo repair", ("lane-tool",)))
    watched = drv._watch_landing_base
    monkeypatch.setattr(
        drv,
        "_watch_landing_base",
        lambda probe, expected: watched(probe, expected, interval=0.05),
    )
    compare = cast(
        Callable[..., landing_verdicts.Decision], landing_verdicts.compare_selection
    )
    moved: list[str] = []

    def move_during_the_first(
        git: molt_dev.Git, *, advanced: Callable[[], bool], **kwargs: object
    ) -> landing_verdicts.Decision:
        if moved:
            return compare(git, advanced=advanced, **kwargs)
        moved.append(_publish_empty_landing(origin))
        deadline = time.monotonic() + 30
        while not advanced():
            assert time.monotonic() < deadline, "the watch missed main's move"
            time.sleep(0.01)
        return landing_verdicts.Decision(
            landing_verdicts.Outcome.UNDECIDED, "base changed during comparison"
        )

    monkeypatch.setattr(landing_verdicts, "compare_selection", move_during_the_first)
    assert _land_fast(drv, lane, "--subject", "Land on a red main") == EXIT_OK

    receipt = _landed_receipt(drv, work)
    assert receipt["status"] == "passed-on-red"
    assert receipt["base"] == receipt["red"]["verdict_commit"] == moved[0]
    assert receipt["attempt"]["lost"] == [
        {"base": base, "main": moved[0], "stage": "precheck"}
    ]


def test_a_red_queue_batch_spends_no_run_budget_while_its_base_waits(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """The candidate's arm stayed open, so the base replay's farm queue ran
    the batch's budget down (review of 2026-12-30: 5,301 s of wait as run).
    The batch holds the integration lock, so its own wait bound ends it."""
    from tools import landing_verdicts
    from tools.molt_dev_try_run import LOCK_HOLDER_WAIT_S, TryPhase, TryRunClock

    _, work = origin_and_clone
    head = _lane(work, "red-wait", {"value.py": "VALUE = 1\n"})
    _record_red_gate(work, SelectedGate("echo repair", ("lane-tool",)))
    waits = (LOCK_HOLDER_WAIT_S - 60, 6000)
    seen: list[tuple[TryPhase | None, float]] = []

    def queue_for_the_farm(
        *_args: object, clock: TryRunClock, **_options: object
    ) -> landing_verdicts.Decision:
        opened = time.monotonic()
        now = [opened]
        clock.clock = lambda: now[0]
        with clock.arm("base farm run", "postsubmit"):
            ran = clock.ran
            for wait in waits:
                now[0] += wait
                seen.append((clock.ended(), clock.ran - ran))
        return landing_verdicts.Decision(
            landing_verdicts.Outcome.UNDECIDED, "the base did not run"
        )

    monkeypatch.setattr(landing_verdicts, "compare_selection", queue_for_the_farm)
    paths, requests = _enqueue(drv, work, head)
    _run_queue(drv, work)
    assert seen == [(None, 0), (TryPhase.WAITING, 0)]
    assert _statuses(paths, requests) == ["stopped"]
    [record] = (
        json.loads(path.read_text(encoding="utf-8"))
        for path in (drv._git_common_directory(work) / "molt/landing-receipts").glob(
            "*.failed.json"
        )
    )
    assert record["admission"]["waits"] == [
        {
            "run": "base farm run",
            "holder": "postsubmit",
            "seconds": pytest.approx(sum(waits), abs=1),
        }
    ]


def _moving_try_gate(
    origin: Path, tmp_path: Path, counter: Path, *, path: str | None, label: str
) -> str:
    """A try gate whose first run publishes a commit to main touching ``path``
    (none: an empty commit), as a concurrent landing would."""
    mover = tmp_path / "mover"
    _git(tmp_path, "clone", "-q", str(origin), str(mover))
    _git(mover, "config", "user.email", "mover@example.test")
    _git(mover, "config", "user.name", "Mover")
    marker = tmp_path / "moved-once"
    change = (
        f" && mkdir -p {shlex.quote(str((mover / path).parent))}"
        f" && echo moved > {shlex.quote(str(mover / path))}"
        f" && git -C {shlex.quote(str(mover))} add {shlex.quote(path)}"
        f" && git -C {shlex.quote(str(mover))} commit -q --no-verify -m moved"
        if path is not None
        else f" && git -C {shlex.quote(str(mover))} commit -q --allow-empty --no-verify -m moved"
    )
    return (
        f"if [ ! -e {shlex.quote(str(marker))} ]; then touch {shlex.quote(str(marker))}"
        f" && git -C {shlex.quote(str(mover))} pull -q --no-rebase origin main"
        + change
        + f" && git -C {shlex.quote(str(mover))} push -q origin HEAD:main; fi"
        f" && echo {label} >> {shlex.quote(str(counter))}"
    )


def test_land_fast_carries_try_gates_a_pathless_main_move_cannot_affect(
    drv: ModuleType, origin_and_clone: tuple[Path, Path], tmp_path: Path
) -> None:
    """A main move that changes no path cannot change a verdict: the second
    attempt reruns the static gates only and the receipt carries the try run
    with the base it passed on."""
    from tools import landing_receipt

    origin, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    move = _moving_try_gate(origin, tmp_path, counter, path=None, label="try")
    _publish_policy(work, _try_run_policy(counter, try_gate=move))
    first_base = _remote_main(work)
    lane = work.parent / "lane-fast-carried"
    _lane(work, "fast-carried", {"a.py": "a = 1\n"})

    assert _land_fast(drv, lane, "--subject", "Land across an empty move") == EXIT_OK

    runs = counter.read_text(encoding="utf-8").split()
    assert runs.count("try") == 1
    assert runs.count("static") == 2
    landed = _remote_main(work)
    message = _git(work, "log", "-1", "--format=%B", landed).stdout
    assert f"Carried from base {first_base[:12]}" in message
    tested = _git(work, "rev-parse", f"{landed}^").stdout.strip()
    receipt = landing_receipt.read_receipt(
        drv._git_common_directory(work),
        tree=_git(work, "rev-parse", f"{landed}^{{tree}}").stdout.strip(),
        base=_git(work, "rev-parse", f"{tested}^2").stdout.strip(),
    )
    assert receipt is not None
    carried = [gate for gate in receipt["gates"] if "carried_from_base" in gate]
    assert [gate["carried_from_base"] for gate in carried] == [first_base]


def test_land_fast_carries_a_cargo_gate_when_no_package_sees_both_changes(
    drv: ModuleType, origin_and_clone: tuple[Path, Path], tmp_path: Path
) -> None:
    """A move whose paths reach no Cargo package the lane reaches cannot
    change a Cargo gate's verdict on the lane's packages."""
    origin, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    move = _moving_try_gate(
        origin,
        tmp_path,
        counter,
        path="docs/note.md",
        label="cargo-gate",
    )
    _commit_file(work, "Cargo.toml", "[workspace]\nmembers = []\n", "workspace")
    _git(work, "push", "-q", "origin", "HEAD:main")
    _publish_policy(work, _try_run_policy(counter, try_gate=move, cargo=True))
    lane = work.parent / "lane-fast-cargo-disjoint"
    _lane(work, "fast-cargo-disjoint", {"a.py": "a = 1\n"})

    assert _land_fast(drv, lane, "--subject", "Land across a docs move") == EXIT_OK

    assert counter.read_text(encoding="utf-8").split().count("cargo-gate") == 1


def test_land_fast_reruns_a_cargo_gate_when_the_move_reaches_the_whole_workspace(
    drv: ModuleType, origin_and_clone: tuple[Path, Path], tmp_path: Path
) -> None:
    """A Cargo gate is carried only when no package compiles both changes; a
    Rust source outside every package reaches the whole workspace."""
    origin, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    move = _moving_try_gate(
        origin,
        tmp_path,
        counter,
        path="shared/support.rs",
        label="cargo-gate",
    )
    _commit_file(work, "Cargo.toml", "[workspace]\nmembers = []\n", "workspace")
    _git(work, "push", "-q", "origin", "HEAD:main")
    _publish_policy(work, _try_run_policy(counter, try_gate=move, cargo=True))
    lane = work.parent / "lane-fast-cargo"
    _lane(work, "fast-cargo", {"a.py": "a = 1\n"})

    assert _land_fast(drv, lane, "--subject", "Land across a Rust move") == EXIT_OK

    assert counter.read_text(encoding="utf-8").split().count("cargo-gate") == 2


@pytest.mark.parametrize("new_red_verdict", [False, True])
def test_land_fast_no_push_then_push_reuses_the_receipt_for_the_same_tree_and_base(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    tmp_path: Path,
    new_red_verdict: bool,
    capfd: pytest.CaptureFixture[str],
) -> None:
    from datetime import UTC, datetime

    from tools import molt_dev_queue as queue

    _, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    marker = tmp_path / "new-red-gate"
    trial = (
        f"echo try >> {shlex.quote(str(counter))} && "
        # The marker invalidates the earlier pass. Only the lane contains
        # a.py, so the replay must catch a new failure on the candidate.
        f"(test ! -f {shlex.quote(str(marker))} || test ! -f a.py || "
        "(echo new-red-gate >&2 && exit 1))"
    )
    _publish_policy(work, _try_run_policy(counter, try_gate=trial))
    base = _remote_main(work)
    lane = work.parent / "lane-fast-two-step"
    _lane(work, "fast-two-step", {"a.py": "a = 1\n"})

    assert _land_fast(drv, lane, "--no-push") == EXIT_OK
    assert _remote_main(work) == base
    if new_red_verdict:
        marker.touch()
        paths = queue.queue_paths(lane)
        queue.write_exact(
            paths.evidence / f"{base}.postsubmit-result.json",
            {
                "schema": queue.POSTSUBMIT_SCHEMA,
                "status": "red",
                "commit": base,
                "finished_at": datetime.now(UTC).isoformat(),
                "failures": [failed_gate(SelectedGate(trial, ("lane-tool",))).record()],
            },
        )
        assert _land_fast(drv, lane, "--subject", "Land in two steps") == EXIT_FAIL
        assert "new-red-gate" in capfd.readouterr().err
        assert counter.read_text(encoding="utf-8").split().count("try") == 3
        assert _remote_main(work) == base
        return
    assert _land_fast(drv, lane, "--subject", "Land in two steps") == EXIT_OK

    assert sorted(counter.read_text(encoding="utf-8").split()) == ["static", "try"]
    assert _remote_main(work) != base and not lane.exists()
    # --no-push and --subject belong to land --fast alone.
    args = drv.build_parser().parse_args(
        ["land", "--repo", str(lane), "--candidate-controller", "--no-push"]
    )
    with pytest.raises(DriverError, match="belong to land --fast"):
        args.func(args)


def test_try_failure_blocks_handoff_and_fails_queued_batch(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from tools import molt_dev_queue as queue

    _, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    _publish_policy(work, _try_run_policy(counter, try_gate="test ! -e broken.txt"))
    lane = work.parent / "lane-try-broken"
    _lane(work, "try-broken", {"broken.txt": "the try run refuses this\n"})

    with pytest.raises(CandidateFailure, match="test ! -e broken.txt"):
        _land_without_runner(drv, monkeypatch, lane, "--precheck-only")

    paths = queue.queue_paths(lane)
    assert queue.pending(paths) == []
    assert _land_without_runner(drv, monkeypatch, lane) == EXIT_OK
    requests = queue.pending(paths)
    assert len(requests) == 1
    _run_queue(drv, work)
    assert _statuses(paths, requests) == ["failed"]
    assert "broken.txt" not in _origin_tree(work)


def test_handoff_budget_cancellation_names_unfinished_gates(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    from tools import molt_dev_policy
    from tools import molt_dev_queue as queue

    # A shell with a child: real try-run gates (pytest with xdist, cargo
    # under clippy) are process trees, and a single process is one.
    slow = "sleep 0.2 && sleep 120"
    _, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    _publish_policy(work, _try_run_policy(counter, try_gate=slow))
    lane = work.parent / "lane-slow"
    _lane(work, "slow", {"a.py": "a = 1\n"})
    monkeypatch.setattr(
        molt_dev_policy, "PRECHECK_BUDGET", molt_dev_policy.PrecheckBudget(1.0)
    )
    started = time.monotonic()

    # A handoff check cannot claim a precheck the budget cut short.
    assert _land_without_runner(drv, monkeypatch, lane, "--precheck-only") == (
        EXIT_FAIL
    )
    assert time.monotonic() - started < 90
    refusal = capsys.readouterr()
    shown = refusal.err + refusal.out
    assert "precheck try run cancelled: 1 s ran out" in shown
    assert f"      {slow}" in shown
    # The budget names itself; it is no postsubmit preemption.
    assert "pending landing request" not in shown
    assert queue.pending(queue.queue_paths(lane)) == []

    assert counter.read_text(encoding="utf-8").split() == ["static"]


def test_land_budget_refusal_writes_a_record_the_landing_executor_reruns(
    drv, origin_and_clone, tmp_path, monkeypatch, capsys
):
    from tools import molt_dev_policy, trunk_landing

    _, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    try_gate = f"sleep 3 && echo try >> {shlex.quote(str(counter))}"
    _publish_policy(work, _try_run_policy(counter, try_gate=try_gate))
    lane = work.parent / "lane-refused"
    head = _lane(work, "refused", {"a.py": "a = 1\n"})
    monkeypatch.setattr(
        molt_dev_policy, "PRECHECK_BUDGET", molt_dev_policy.PrecheckBudget(1.0)
    )

    assert _land_without_runner(drv, monkeypatch, lane, "--precheck-only") == (
        EXIT_FAIL
    )
    shown = "".join(capsys.readouterr())
    assert "rerun them on this commit with the landing executor:" in shown
    record = Path(shown.split("--record ", 1)[1].split()[0])
    payload = json.loads(record.read_text(encoding="utf-8"))
    assert payload["checkout"] == str(lane)
    assert payload["landing"]["commit"] == head
    (refused,) = trunk_landing.decode_gates(payload["landing"]["gates"])
    assert refused.command == try_gate
    assert "try" not in counter.read_text(encoding="utf-8").split()

    # The record reruns the refused gate through the landing executor, which
    # prepares its toolchains as the landing does; no interpreter is named.
    output = tmp_path / "rerun"
    monkeypatch.setattr(
        sys, "argv", ["trunk_landing", "--record", str(record), "--output", str(output)]
    )
    assert trunk_landing.main() == 0
    receipt = json.loads((output / "receipt.json").read_text(encoding="utf-8"))
    assert receipt["status"] == "success"
    assert receipt["source_commit"] == head
    assert counter.read_text(encoding="utf-8").split().count("try") == 1


def test_land_static_gates_run_outside_the_try_run_budget(
    drv, origin_and_clone, tmp_path, monkeypatch, capsys
):
    from tools import molt_dev_policy

    _, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    # The static gate alone outlasts the budget: it must still run to its
    # verdict, and the budget clock starts only with the try run.
    policy = _try_run_policy(counter, try_gate="sleep 120").replace(
        f"always = [{json.dumps(f'echo static >> {shlex.quote(str(counter))}')}]",
        f"always = [{json.dumps(f'sleep 1.5 && echo static >> {shlex.quote(str(counter))}')}]",
    )
    _publish_policy(work, policy)
    lane = work.parent / "lane-static-slow"
    _lane(work, "static-slow", {"a.py": "a = 1\n"})
    monkeypatch.setattr(
        molt_dev_policy, "PRECHECK_BUDGET", molt_dev_policy.PrecheckBudget(1.0)
    )

    assert _land_without_runner(drv, monkeypatch, lane, "--precheck-only") == (
        EXIT_FAIL
    )

    assert counter.read_text(encoding="utf-8").split() == ["static"]
    shown = "".join(capsys.readouterr())
    assert "1 gate(s) passed; it refused 1 gate(s)" in shown
    assert "      sleep 120" in shown


def test_land_complete_try_run_is_not_refused_when_the_deadline_passes_after_it(
    drv, origin_and_clone, tmp_path, monkeypatch, capsys
):
    from tools import molt_dev_precheck
    from tools.molt_dev_gates import CancelReason, GateCancellation

    _, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    _publish_policy(
        work,
        _try_run_policy(counter, try_gate=f"echo try >> {shlex.quote(str(counter))}"),
    )
    lane = work.parent / "lane-just-in-time"
    _lane(work, "just-in-time", {"a.py": "a = 1\n"})
    run = molt_dev_precheck.run_selected_gates

    def deadline_after_the_last_gate(gates, runtime, *args, **kwargs):
        run(gates, runtime, *args, **kwargs)
        # Every gate passed; the runner's final check then sees the deadline.
        if runtime.cancel_reason is CancelReason.PRECHECK_BUDGET:
            raise GateCancellation(CancelReason.PRECHECK_BUDGET)

    monkeypatch.setattr(
        molt_dev_precheck, "run_selected_gates", deadline_after_the_last_gate
    )

    assert _land_without_runner(drv, monkeypatch, lane, "--precheck-only") == (EXIT_OK)
    assert sorted(counter.read_text(encoding="utf-8").split()) == ["static", "try"]
    assert "refused" not in "".join(capsys.readouterr())


def test_land_static_failure_stops_land_even_past_the_budget(
    drv, origin_and_clone, tmp_path, monkeypatch
):
    from tools import molt_dev_policy
    from tools import molt_dev_queue as queue

    _, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    policy = _try_run_policy(counter, try_gate="true").replace(
        f"always = [{json.dumps(f'echo static >> {shlex.quote(str(counter))}')}]",
        'always = ["sleep 3 && false"]',
    )
    _publish_policy(work, policy)
    lane = work.parent / "lane-static-red"
    _lane(work, "static-red", {"a.py": "a = 1\n"})
    monkeypatch.setattr(
        molt_dev_policy, "PRECHECK_BUDGET", molt_dev_policy.PrecheckBudget(1.0)
    )

    with pytest.raises(CandidateFailure, match="sleep 3 && false"):
        _land_without_runner(drv, monkeypatch, lane)
    assert queue.pending(queue.queue_paths(lane)) == []


@pytest.mark.parametrize("failure", ["capacity", "launch", "fault"])
def test_land_stops_on_disk_capacity_refusal(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    failure: str,
) -> None:
    from molt.disk_capacity import DiskCapacityError
    from tools import molt_dev_precheck
    from tools import molt_dev_queue as queue

    _, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    policy = _try_run_policy(
        counter, try_gate=f"echo try >> {shlex.quote(str(counter))}"
    )
    _publish_policy(work, policy)
    lane = work.parent / "lane-full-disk"
    _lane(work, "full-disk", {"a.py": "a = 1\n"})

    def full(*_args: object, **_kwargs: object) -> None:
        if failure != "fault":
            raise DiskCapacityError(
                "target volume below its build headroom", {"status": "insufficient"}
            )
        raise OSError("statfs failed: a controller fault, not a capacity verdict")

    if failure == "launch":
        from tools import molt_dev_gates

        run = molt_dev_precheck.run_selected_gates

        def exhaust_at_launch(
            gates: Sequence[SelectedGate],
            runtime: molt_dev_gates.GateRuntime,
            gate_seconds: list[tuple[float, str]],
            *,
            host_limit: Callable[[], int] = molt_dev_gates.concurrent_gate_limit,
            keep_going: bool = False,
        ) -> None:
            if runtime.cancel_reason is molt_dev_gates.CancelReason.PRECHECK_BUDGET:
                full()
            run(
                gates,
                runtime,
                gate_seconds,
                host_limit=host_limit,
                keep_going=keep_going,
            )

        monkeypatch.setattr(molt_dev_precheck, "run_selected_gates", exhaust_at_launch)
    else:
        monkeypatch.setattr(molt_dev_precheck, "admit_selected_output_capacity", full)

    if failure == "fault":
        # Only the capacity verdict is a refusal; another fault stays a fault.
        with pytest.raises(OSError, match="controller fault"):
            _land_without_runner(drv, monkeypatch, lane, "--precheck-only")
        assert queue.pending(queue.queue_paths(lane)) == []
        return
    assert _land_without_runner(drv, monkeypatch, lane, "--precheck-only") == EXIT_FAIL

    shown = "".join(capsys.readouterr())
    assert "precheck try run refused" in shown
    assert "below its build headroom" in shown
    assert counter.read_text(encoding="utf-8").split() == ["static"]
    assert queue.pending(queue.queue_paths(lane)) == []


def test_land_repair_refuses_paths_outside_the_lane(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from tools import molt_dev_queue as queue
    from tools.molt_dev_precheck import RepairScopeRefusal

    _, work = origin_and_clone
    # The repair writes a lane path, and a concurrent writer drops its
    # work-in-progress beside it while the repair runs.
    _publish_policy(
        work,
        "repair_toolchains = []\n"
        'repair = ["mkdir -p out && printf rendered > out/table.txt'
        ' && printf wip > agent-wip.py"]\n'
        'always = ["true"]\n',
    )
    lane = work.parent / "lane-concurrent"
    head = _lane(work, "concurrent", {"a.py": "a = 1\n", "out/table.txt": "\n"})

    with pytest.raises(RepairScopeRefusal) as refused:
        _land_without_runner(drv, monkeypatch, lane)

    assert refused.value.paths == ("agent-wip.py",)
    assert _git(lane, "rev-parse", "HEAD").stdout.strip() == head
    assert queue.pending(queue.queue_paths(lane)) == []


def test_land_repair_writes_lane_paths_only(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _, work = origin_and_clone
    _publish_policy(
        work,
        "repair_toolchains = []\n"
        'repair = ["mkdir -p out && printf rendered > out/table.txt'
        ' && printf changed >> a.py"]\n'
        'always = ["true"]\n',
    )
    lane = work.parent / "lane-in-scope"
    head = _lane(work, "in-scope", {"a.py": "a = 1\n", "out/table.txt": "\n"})

    assert _land_without_runner(drv, monkeypatch, lane, "--precheck-only") == (EXIT_OK)

    repaired = _git(lane, "rev-parse", "HEAD").stdout.strip()
    assert repaired != head
    assert sorted(
        _git(
            lane, "diff-tree", "--no-commit-id", "--name-only", "-r", repaired
        ).stdout.split()
    ) == ["a.py", "out/table.txt"]


def test_land_repair_refuses_an_enrolled_branch(
    drv, origin_and_clone, tmp_path, monkeypatch
):
    from tools import molt_dev_queue as queue
    from tools.molt_dev_precheck import EnrolledLaneRefusal

    _, work = origin_and_clone
    _publish_policy(
        work,
        'repair_toolchains = []\nrepair = ["printf repaired > repaired.txt"]\n'
        'always = ["true"]\n',
    )
    lane = work.parent / "lane-enrolled"
    head = _lane(work, "enrolled", {"a.py": "a = 1\n"})
    paths = queue.queue_paths(lane)
    request = queue.enqueue(paths, head=head, worktree=lane, branch="codex/enrolled")

    with pytest.raises(EnrolledLaneRefusal) as refused:
        _land_without_runner(drv, monkeypatch, lane, "--precheck-only")

    assert refused.value.request_id == request.id
    assert _git(lane, "rev-parse", "HEAD").stdout.strip() == head
    assert not (lane / "repaired.txt").exists()


def test_land_refuses_an_invalid_repair_declaration_as_the_candidate(
    drv, origin_and_clone, monkeypatch
):
    from tools import molt_dev_queue as queue

    _, work = origin_and_clone
    _publish_policy(
        work,
        'repair_toolchains = ["no-such-toolchain"]\nrepair = ["true"]\n'
        'always = ["true"]\n',
    )
    lane = work.parent / "lane-bad-repair"
    head = _lane(work, "bad-repair", {"a.py": "a = 1\n"})

    with pytest.raises(CandidateFailure, match="no-such-toolchain"):
        _land_without_runner(drv, monkeypatch, lane)

    assert _git(lane, "rev-parse", "HEAD").stdout.strip() == head
    assert queue.pending(queue.queue_paths(lane)) == []


def test_fix_refuses_a_plan_without_repairs(drv, tmp_path, monkeypatch):
    repo = tmp_path / "repo"
    (repo / "tools").mkdir(parents=True)
    (repo / "tools" / "proof_plan.toml").write_text(
        'always = ["true"]\n', encoding="utf-8"
    )
    monkeypatch.setattr(
        drv,
        "prepare_gate_environment",
        lambda *_a, **_k: GateEnvironment(ProcessEnvironment(os.environ), None, False),
    )
    monkeypatch.setattr(
        drv, "run_gate", lambda *_a, **_k: pytest.fail("no repair may run")
    )
    monkeypatch.setattr(drv, "_collect_driver_maintenance", lambda *_a: None)

    assert drv.cmd_fix(_ns(drv, repo=str(repo))) == 1


def test_precheck_budget_must_be_positive():
    from tools.molt_dev_policy import PrecheckBudget

    with pytest.raises(ValueError, match="positive"):
        PrecheckBudget(0)


# 190 s on an 18-core host (2026-11-13): postsubmit runs it; the presubmit
# real-driver cell is test_real_driver_lands_and_retires_a_worktree_as_pinned_controller.
@pytest.mark.slow
def test_land_waits_for_a_real_runner_through_the_pinned_controller(
    driver_origin_and_clone, tmp_path
):
    # The production path: `land` spawns a detached runner, which hands off
    # to main's pinned driver and lands the request from the queue sandbox.
    _, work = driver_origin_and_clone
    (work / "tools" / "proof_plan.toml").write_text(
        'always = ["echo queue-gate"]\n', encoding="utf-8"
    )
    _git(work, "add", "--", "tools/proof_plan.toml")
    _git(work, "commit", "-q", "--no-verify", "-m", "main driver")
    _git(work, "push", "-q", "origin", "HEAD:main")
    lane = tmp_path / "lane"
    _git(work, "worktree", "add", "-q", "-b", "codex/queued", str(lane))
    tip = _commit_file(lane, "queued.txt", "queued\n", "queued work")

    # Integrate's gates export the candidate's import roots, as here. `land`
    # runs as main's `python -I` controller; the runner and supervisor it
    # starts must keep that isolation, or they import the candidate's modules
    # and die at startup while `land --wait` waits.
    env = dict(os.environ)
    env["PYTHONPATH"] = os.pathsep.join((str(REPO_ROOT / "src"), str(REPO_ROOT)))
    result = run_guarded_test_process(
        [sys.executable, str(SCRIPT_PATH), "land", "--wait", "--repo", str(lane)],
        cwd=REPO_ROOT,
        env=ProcessEnvironment(env),
        timeout=600,
    )

    runner_diagnostics = (
        "\n".join(
            str(path) + ":\n" + path.read_text(encoding="utf-8")
            for path in (work / ".git/molt/landing-queue/runners").glob("*/run.log")
        )
        if result.returncode
        else ""
    )
    assert result.returncode == EXIT_OK, (
        result.stdout + result.stderr + runner_diagnostics
    )
    assert "landed in" in result.stderr
    _git(work, "fetch", "-q", "origin")
    landed = _git(work, "show", "origin/main:queued.txt").stdout
    assert landed == "queued\n"
    assert _git(work, "rev-parse", "origin/main").stdout.strip() != tip, "replayed"
    from molt.checkout_provisioning import selected_development_environment

    # Both checkouts declare the real driver project, but the selected echo
    # policy grants no source-Python environment. Observe persistent selection
    # state after the real child protocol, not a mocked provisioner call count.
    from tools import molt_dev_queue as queue

    for checkout in (lane, queue.queue_paths(work).sandbox):
        assert selected_development_environment(checkout, os.environ) is None


def test_land_wait_fails_when_its_runner_exits_without_landing(tmp_path, monkeypatch):
    from tools import molt_dev_queue as queue

    paths = queue.QueuePaths(
        tmp_path / "landing-queue", tmp_path / "sandbox", tmp_path / "data/evidence"
    )
    request = queue.enqueue(paths, head="1" * 40, worktree=tmp_path, branch=None)
    runner = paths.runners / "runner-1"
    runner.mkdir(parents=True)
    # A runner that has not finished may still be starting: keep waiting.
    assert queue._runner_exited_without(paths, request.id) is None
    (runner / "rc").write_text("1\n", encoding="utf-8")
    monkeypatch.setattr(queue, "_AWAIT_POLL_MIN_S", 0.01)
    monkeypatch.setattr(queue, "_AWAIT_POLL_MAX_S", 0.01)

    assert queue._await_landing(paths, request.id) == EXIT_FAIL
    assert queue._runner_exited_without(paths, request.id) == runner


@pytest.mark.parametrize("recorded", ["0", "-7", str(2**32 + 1)])
def test_land_wait_reads_a_pid_that_names_no_process_as_unwritten(tmp_path, recorded):
    from tools import molt_dev_queue as queue

    paths = queue.QueuePaths(
        tmp_path / "landing-queue", tmp_path / "sandbox", tmp_path / "data/evidence"
    )
    request = queue.enqueue(paths, head="1" * 40, worktree=tmp_path, branch=None)
    older, newest = paths.runners / "runner-1", paths.runners / "runner-2"
    for runner in (older, newest):
        runner.mkdir(parents=True)
        (runner / "pid").write_text(recorded, encoding="utf-8")
    # A corrupt pid proves no exit: the newest runner may still be starting.
    assert queue._runner_exited_without(paths, request.id) is None
    # An older runner with the same pid file is not the one still starting.
    (newest / "rc").write_text("1\n", encoding="utf-8")
    assert queue._runner_exited_without(paths, request.id) == newest


def test_land_wait_looks_again_at_a_doubling_interval(tmp_path, monkeypatch):
    from tools import molt_dev_queue as queue
    from tests.process_guard_common import install_module_view

    paths = queue.QueuePaths(
        tmp_path / "landing-queue", tmp_path / "sandbox", tmp_path / "data/evidence"
    )
    request = queue.enqueue(paths, head="1" * 40, worktree=tmp_path, branch=None)
    waits: list[float] = []

    def wait(seconds: float) -> None:
        waits.append(seconds)
        if len(waits) == 7:
            queue.record_result(
                paths, request, status="landed", detail="", landed="2" * 40
            )

    install_module_view(monkeypatch, "time", time, queue, sleep=wait)

    assert queue._await_landing(paths, request.id) == EXIT_OK
    # From 0.05 s, each wait doubles, up to one second.
    assert waits == pytest.approx([0.05, 0.1, 0.2, 0.4, 0.8, 1.0, 1.0])


# Resolve the launcher's recorded supervisor, never the possibly adopted PPID.
# Explicit release and a bounded lifetime also close failed test assertions.
_ORPHAN_EXITING_SLEEPER = (
    "import os, sys, time\n"
    "from pathlib import Path\n"
    "pid_path = Path(sys.argv[1])\n"
    "state = pid_path.parent\n"
    "release = state / 'command-release'\n"
    f"deadline = time.monotonic() + {_HANG_BOUND_S}\n"
    "(state / 'command-pid').write_text(str(os.getpid()), encoding='utf-8')\n"
    "try:\n"
    "    while not pid_path.exists() and not release.exists():\n"
    "        assert time.monotonic() < deadline, 'supervisor pid publication deadline'\n"
    "        time.sleep(0.01)\n"
    "    if not release.exists():\n"
    "        supervisor = int(pid_path.read_text(encoding='utf-8'))\n"
    "        while os.getppid() == supervisor and not release.exists():\n"
    "            assert time.monotonic() < deadline, 'test command release deadline'\n"
    "            time.sleep(0.01)\n"
    "finally:\n"
    "    (state / 'command-done').touch()\n"
)


def _release_orphan_sleeper(runner, supervisor):
    from molt.process_model import pid_alive

    (runner / "command-release").touch()
    deadline = time.monotonic() + _HANG_BOUND_S
    while not (runner / "command-done").exists():
        assert time.monotonic() < deadline, "test command did not release"
        time.sleep(0.01)
    command = int((runner / "command-pid").read_text(encoding="utf-8"))
    while pid_alive(command):
        assert time.monotonic() < deadline, "test command did not exit"
        time.sleep(0.01)
    while os.waitpid(supervisor, os.WNOHANG)[0] == 0:
        assert time.monotonic() < deadline, "test supervisor did not exit"
        time.sleep(0.01)


@pytest.mark.parametrize("adoptive_parent", [1, 4321])
def test_orphan_sleeper_exits_when_started_after_reparenting(tmp_path, adoptive_parent):
    import builtins
    from tests.process_guard_common import ModuleView

    # The detached launcher already recorded the original supervisor, but the
    # command's first Python instruction runs after adoption by init/a subreaper.
    (tmp_path / "pid").write_text("9999", encoding="utf-8")

    def unexpected_sleep(_seconds):
        raise AssertionError("late-start command waited on its adoptive parent")

    imports = {
        "os": ModuleView(os, getppid=lambda: adoptive_parent),
        "sys": ModuleView(sys, argv=["-c", str(tmp_path / "pid")]),
        "time": ModuleView(time, sleep=unexpected_sleep),
    }

    def selected_import(name, *args, **kwargs):
        if name in imports:
            return imports[name]
        return builtins.__import__(name, *args, **kwargs)

    exec(
        _ORPHAN_EXITING_SLEEPER,
        {"__builtins__": {**vars(builtins), "__import__": selected_import}},
    )


@pytest.mark.host("posix", "an unreaped child (a zombie) is a POSIX state")
def test_land_wait_counts_every_runner_that_may_still_land(tmp_path):
    """An older runner waiting for the lock may land the request after the
    newest runner exits; a pid that another process now holds does not count.
    """
    import signal

    from molt import process_model
    from tools import molt_dev_queue as queue

    paths = queue.QueuePaths(
        tmp_path / "landing-queue", tmp_path / "sandbox", tmp_path / "data/evidence"
    )
    request = queue.enqueue(paths, head="1" * 40, worktree=tmp_path, branch=None)
    # A stale record whose pid names a live process that is not its supervisor.
    stale = paths.runners / "runner-0"
    stale.mkdir(parents=True)
    (stale / "pid").write_text(str(os.getpid()), encoding="utf-8")
    # An older runner whose real detached supervisor is alive (waiting).
    runner = paths.runners / "runner-1"
    molt_dev.cmd_detached_run(
        _dr_ns(
            molt_dev,
            "runner-1",
            paths.runners,
            [sys.executable, "-c", _ORPHAN_EXITING_SLEEPER, str(runner / "pid")],
        )
    )
    supervisor = int((runner / "pid").read_text(encoding="utf-8"))
    try:
        deadline = time.monotonic() + _HANG_BOUND_S
        while not (runner / "command-pid").exists():
            assert time.monotonic() < deadline, "test command did not start"
            time.sleep(0.01)
        # The newest runner has exited.
        newest = paths.runners / "runner-2"
        newest.mkdir()
        (newest / "pid").write_text(str(os.getpid()), encoding="utf-8")
        (newest / "rc").write_text("1\n", encoding="utf-8")

        assert queue._runner_exited_without(paths, request.id) is None

        os.kill(supervisor, signal.SIGKILL)  # This test owns exactly this child.
        # The signal is delivered asynchronously; the kernel then lists an
        # unreaped zombie, which counts as gone.
        while process_model.pid_alive(supervisor):
            assert time.monotonic() < deadline, "test supervisor did not exit"
            time.sleep(0.01)
        assert queue._runner_exited_without(paths, request.id) == newest
    finally:
        _release_orphan_sleeper(runner, supervisor)


@pytest.mark.host("posix", "an unreaped child (a zombie) is a POSIX state")
@pytest.mark.parametrize("failure_stage", [None, "before-kill", "after-kill"])
def test_land_wait_fails_when_its_runner_supervisor_dies_without_rc(
    tmp_path, monkeypatch, failure_stage
):
    import signal

    from tools import molt_dev_queue as queue
    from tests.process_guard_common import install_module_view

    paths = queue.QueuePaths(
        tmp_path / "landing-queue", tmp_path / "sandbox", tmp_path / "data/evidence"
    )
    request = queue.enqueue(paths, head="1" * 40, worktree=tmp_path, branch=None)
    # A real detached supervisor, started by this process as `land` starts it.
    runner = paths.runners / "runner-1"
    molt_dev.cmd_detached_run(
        _dr_ns(
            molt_dev,
            "runner-1",
            paths.runners,
            [sys.executable, "-c", _ORPHAN_EXITING_SLEEPER, str(runner / "pid")],
        )
    )
    supervisor = int((runner / "pid").read_text(encoding="utf-8"))
    injected = AssertionError("injected test failure")
    observed_failure = None
    try:
        # Observe the actual command, rather than assuming the supervisor has
        # exec'd it when its own readiness record becomes available.
        deadline = time.monotonic() + _HANG_BOUND_S
        while not (runner / "command-pid").exists():
            assert time.monotonic() < deadline, "test command did not start"
            time.sleep(0.01)
        # A live supervisor without rc may still land the request: keep waiting.
        assert queue._runner_exited_without(paths, request.id) is None
        if failure_stage == "before-kill":
            raise injected

        # Dead before it wrote rc. It stays this process's unreaped child, as the
        # supervisor stays `land`'s, so `kill(pid, 0)` still finds it.
        os.kill(supervisor, signal.SIGKILL)
        if failure_stage == "after-kill":
            raise injected
        deadline = time.monotonic() + _HANG_BOUND_S

        def bounded_sleep(seconds: float) -> None:
            assert time.monotonic() < deadline, "land --wait waits on a dead runner"
            time.sleep(seconds)

        install_module_view(monkeypatch, "time", time, queue, sleep=bounded_sleep)
        monkeypatch.setattr(queue, "_AWAIT_POLL_MIN_S", 0.01)
        monkeypatch.setattr(queue, "_AWAIT_POLL_MAX_S", 0.01)

        assert queue._await_landing(paths, request.id) == EXIT_FAIL
        assert not (runner / "rc").exists()
        assert queue._runner_exited_without(paths, request.id) == runner
        # The kernel still lists the supervisor: the wait saw a zombie, unreaped.
        os.kill(supervisor, 0)
    except AssertionError as error:
        assert failure_stage is not None and error is injected
        observed_failure = error
    finally:
        _release_orphan_sleeper(runner, supervisor)
    assert (observed_failure is injected) == (failure_stage is not None)


def _code_order(requests) -> dict:
    """Fake heads classify as code lanes that close no row."""
    from tools import molt_dev_queue as queue
    from tools.molt_dev_policy import LandingClass

    return {
        request.id: queue.RequestOrder(LandingClass.CODE, False) for request in requests
    }


def test_queue_plan_survives_between_runners_and_drops_closed_requests(
    tmp_path, monkeypatch
):
    from datetime import UTC, datetime, timedelta, tzinfo
    from typing import Self

    from tools import molt_dev_queue as queue

    paths = queue.QueuePaths(
        tmp_path / "landing-queue", tmp_path / "sandbox", tmp_path / "data/evidence"
    )
    # The ARM guest stepped UTC backwards between two publications. Equal
    # readings also must not overwrite requests with a shared head prefix.
    first = datetime(2026, 12, 19, 22, 15, 52, 734644, tzinfo=UTC)
    earlier = first - timedelta(milliseconds=153)

    class GuestClock(datetime):
        @classmethod
        def now(cls, tz: tzinfo | None = None) -> Self:
            return cls.fromtimestamp(wall.timestamp(), tz)

    requests = []
    with monkeypatch.context() as clock:
        clock.setattr(queue, "datetime", GuestClock)
        for index, wall in enumerate([first, earlier, earlier, earlier, first], 1):
            requests.append(
                queue.enqueue(
                    paths, head=f"{index:040x}", worktree=tmp_path, branch=None
                )
            )
    assert len({request.id for request in requests}) == len(requests)
    assert datetime.fromisoformat(requests[1].enqueued_at) == earlier
    order = _code_order(requests)
    batch = queue.next_batch(paths, queue.pending(paths), order=order)
    assert batch == requests
    # requests[4] conflicted and left; the four that applied failed together.
    queue.record_result(
        paths, requests[4], status=queue.LandingStatus.CONFLICT, detail=""
    )
    queue.bisect(paths, batch, requests[:4])
    batch = queue.next_batch(paths, queue.pending(paths), order=order)
    assert batch == requests[:2]
    for request in batch:
        queue.record_result(
            paths, request, status=queue.LandingStatus.LANDED, detail="", landed=None
        )
    queue.retire_batch_plan(paths, batch)
    assert queue.next_batch(paths, queue.pending(paths), order=order) == requests[2:4]
    # A request closed outside the runner drops out of the plan.
    queue.record_result(
        paths, requests[2], status=queue.LandingStatus.FAILED, detail=""
    )
    assert queue.next_batch(paths, queue.pending(paths), order=order) == requests[3:4]
    queue.record_result(
        paths, requests[3], status=queue.LandingStatus.LANDED, detail="", landed=None
    )
    assert queue.next_batch(paths, queue.pending(paths), order=order) == []
    assert not paths.plan.exists()
    # Re-submit the first head at its original time after every request closed.
    with monkeypatch.context() as clock:
        clock.setattr(queue, "datetime", GuestClock)
        retry = queue.enqueue(
            paths, head=requests[0].head, worktree=tmp_path, branch=None
        )
    assert retry.id not in order
    assert queue.pending(paths) == [retry]


def test_queue_takes_all_requests_in_ledger_order(tmp_path: Path) -> None:
    from tools import molt_dev_queue as queue
    from tools.molt_dev_policy import LandingClass

    paths = queue.QueuePaths(
        tmp_path / "landing-queue", tmp_path / "sandbox", tmp_path / "data/evidence"
    )
    code, closing, ledger, later, last = (
        queue.enqueue(paths, head=f"{index:040x}", worktree=tmp_path, branch=None)
        for index in range(1, 6)
    )
    order = {
        code.id: queue.RequestOrder(LandingClass.CODE, False),
        closing.id: queue.RequestOrder(LandingClass.LEDGER, True),
        ledger.id: queue.RequestOrder(LandingClass.LEDGER, False),
        later.id: queue.RequestOrder(LandingClass.CODE, False),
        last.id: queue.RequestOrder(LandingClass.CODE, False),
    }
    assert queue.next_batch(paths, queue.pending(paths), order=order) == [
        ledger,
        code,
        closing,
        later,
        last,
    ]


@pytest.mark.parametrize("recent", [0, 1, 3, 100])
def test_queue_status_bounds_result_bodies_and_live_inventory(
    drv, tmp_path, monkeypatch, capsys, recent
):
    import weakref
    from datetime import UTC, datetime, timedelta

    from tools import molt_dev_queue as queue

    paths = queue.QueuePaths(
        tmp_path / "landing-queue", tmp_path / "sandbox", tmp_path / "data/evidence"
    )
    waiting = queue.enqueue(paths, head="f" * 40, worktree=tmp_path, branch=None)
    queue._write_plan(paths, [[waiting.id]])
    paths.results.mkdir()
    # File names, enqueue order and completion order deliberately disagree.
    records = {
        f"{index:03d}.json": {
            "result": index,
            "recorded_at": (
                datetime(2026, 10, 21, tzinfo=UTC)
                + timedelta(seconds=(index * 29 % 64) // 2)
            ).isoformat(),
            "request": {"id": f"{63 - index:040x}"},
        }
        for index in range(64)
    }
    health_records = [
        {
            "schema": queue.POSTSUBMIT_SCHEMA,
            "status": queue.PostsubmitStatus.GREEN.value,
            "commit": f"{index:040x}",
            "finished_at": records[f"{index:03d}.json"]["recorded_at"],
        }
        for index in range(64)
    ]
    paths.evidence.mkdir(parents=True)
    for record in health_records:
        (paths.evidence / f"{record['commit']}.postsubmit-result.json").write_text(
            json.dumps(record), encoding="utf-8"
        )
    for index in range(64):
        name = f"{index * 17 % 64:03d}.json"
        (paths.results / name).write_text(json.dumps(records[name]), encoding="utf-8")
    (paths.results / ".unpublished.json").write_text("not JSON", encoding="utf-8")
    live = weakref.WeakSet()
    max_live = 0
    glob_calls = 0
    reads = []
    original_loads = json.loads

    class ObservedBody(dict):
        __hash__ = object.__hash__

    def observe_loads(value, *args, **kwargs):
        nonlocal max_live
        parsed = original_loads(value, *args, **kwargs)
        if isinstance(parsed, dict) and (
            set(parsed)
            == {
                "result",
                "recorded_at",
                "request",
            }
            or parsed.get("schema") == queue.POSTSUBMIT_SCHEMA
        ):
            parsed = ObservedBody(parsed)
            live.add(parsed)
            max_live = max(max_live, len(live))
        return parsed

    class ObservedResult:
        def __init__(self, path):
            self.path = path
            self.name = path.name

        def read_text(self, *, encoding):
            reads.append(self.name)
            return self.path.read_text(encoding=encoding)

    class ObservedQueuePath(type(tmp_path)):
        def glob(self, pattern):
            nonlocal glob_calls
            entries = super().glob(pattern)
            if self != paths.results:
                return entries
            glob_calls += 1
            return (ObservedResult(path) for path in entries)

    paths = queue.QueuePaths(
        ObservedQueuePath(paths.root), paths.sandbox, paths.evidence
    )
    monkeypatch.setattr(queue, "queue_paths", lambda _repo: paths)
    monkeypatch.setattr(queue.json, "loads", observe_loads)
    args = drv.build_parser().parse_args(
        ["queue", "status", "--repo", str(tmp_path), "--recent", str(recent)]
    )
    assert args.func(args) == EXIT_OK
    report = original_loads(capsys.readouterr().out)
    expected = sorted(
        records.values(),
        key=lambda row: (
            datetime.fromisoformat(row["recorded_at"]),
            row["request"]["id"],
        ),
    )
    # The fixture's repo is no checkout: the custody counts say why.
    assert set(report.pop("custody")) == {"unavailable"}
    assert report == {
        "pending": [waiting.id],
        "plan": [[waiting.id]],
        "recent": expected[-recent:] if recent else [],
        "postsubmit": sorted(
            health_records,
            key=lambda row: (datetime.fromisoformat(row["finished_at"]), row["commit"]),
            reverse=True,
        )[:recent],
        # No instruction signal has measured this repository.
        "instructions": None,
    }
    # A positive selection must read every completion timestamp exactly once.
    assert sorted(reads) == (sorted(records) if recent else [])
    assert glob_calls == (1 if recent else 0)
    # Observe actual retained bodies, rather than temporary path wrappers.
    assert max_live <= 2 * min(recent, len(records)) + 2


@pytest.mark.parametrize("recent", ["-1", "-100"])
def test_queue_status_rejects_negative_recent_before_queue_access(
    drv, tmp_path, monkeypatch, capsys, recent
):
    from tools import molt_dev_queue as queue

    def unexpected_queue_access(_repo):
        pytest.fail("negative result count inspected the queue")

    monkeypatch.setattr(queue, "queue_paths", unexpected_queue_access)
    assert (
        drv.main(["queue", "status", "--repo", str(tmp_path), "--recent", recent])
        == EXIT_USAGE
    )
    output = capsys.readouterr()
    assert "--recent must be non-negative" in output.err
    assert output.out == ""


def test_queue_status_preserves_selected_result_parse_errors(
    drv, tmp_path, monkeypatch
):
    from tools import molt_dev_queue as queue

    paths = queue.QueuePaths(
        tmp_path / "landing-queue", tmp_path / "sandbox", tmp_path / "data/evidence"
    )
    paths.results.mkdir(parents=True)
    (paths.results / "newest.json").write_text("not JSON", encoding="utf-8")
    monkeypatch.setattr(queue, "queue_paths", lambda _repo: paths)
    args = drv.build_parser().parse_args(
        ["queue", "status", "--repo", str(tmp_path), "--recent", "1"]
    )
    with pytest.raises(json.JSONDecodeError):
        args.func(args)


def test_queue_status_rejects_noninteger_recent(drv, capsys):
    with pytest.raises(SystemExit) as error:
        drv.build_parser().parse_args(["queue", "status", "--recent", "many"])
    assert error.value.code == EXIT_USAGE
    assert "invalid int value" in capsys.readouterr().err


def test_queue_retires_old_runner_logs_and_results_only(tmp_path):
    from tools import molt_dev_queue as queue

    paths = queue.QueuePaths(
        tmp_path / "landing-queue", tmp_path / "sandbox", tmp_path / "data/evidence"
    )
    now = 50_000_000.0
    for index in range(queue.RUNNER_LOGS_KEPT + 3):
        runner = paths.runners / f"runner-{index:03d}"
        runner.mkdir(parents=True)
        (runner / "rc").write_text("0\n", encoding="utf-8")
        os.utime(runner / "rc", (now - index, now - index))
    live = paths.runners / "runner-live"
    live.mkdir()
    old = queue.enqueue(paths, head="1" * 40, worktree=tmp_path, branch=None)
    recent = queue.enqueue(paths, head="2" * 40, worktree=tmp_path, branch=None)
    waiting = queue.enqueue(paths, head="3" * 40, worktree=tmp_path, branch=None)
    for request, age_days in ((old, queue.RESULT_DAYS + 1), (recent, 1)):
        queue.record_result(
            paths, request, status=queue.LandingStatus.LANDED, detail="", landed=None
        )
        result = paths.results / f"{request.id}.json"
        os.utime(result, (now - age_days * 86400, now - age_days * 86400))

    held = queue.enqueue(paths, head="4" * 40, worktree=tmp_path, branch=None)
    queue.record_result(
        paths,
        held,
        status=queue.LandingStatus.LANDED_RETIREMENT_FAILED,
        detail="unharvested signal",
        landed="4" * 40,
    )
    held_path = paths.results / f"{held.id}.json"
    os.utime(held_path, (0, 0))
    queue.retire_old_records(paths, now=now)
    assert queue.read_result(paths, held.id)["detail"] == "unharvested signal"

    kept = sorted(entry.name for entry in paths.runners.iterdir())
    assert kept == sorted(
        [f"runner-{index:03d}" for index in range(queue.RUNNER_LOGS_KEPT + 3)]
        + ["runner-live"]
    )
    for index in range(queue.RUNNER_LOGS_KEPT, queue.RUNNER_LOGS_KEPT + 3):
        assert (paths.runners / f"runner-{index:03d}" / "storage-index.json").is_file()
    assert queue.read_result(paths, old.id)["status"] == "landed"
    assert queue.read_result(paths, recent.id)["status"] == "landed"
    assert queue.pending(paths) == [waiting]


@pytest.mark.parametrize("outcome", ["success", "driver-error", "interrupt"])
def test_integrate_lock_released_on_every_exclusive_exit(
    drv, origin_and_clone, monkeypatch, outcome
):
    from molt import file_locks

    _, work = origin_and_clone
    lock_path = work / ".git" / "molt-integrate.lock"
    held_identity = None
    acquisition_events = []
    original_emit = drv._IntegrationProgress.emit

    def observe_acquisition(progress, event, **details):
        if event == "integration_lock_acquired":
            unexpected = file_locks._try_acquire_file_lock(lock_path, create=False)
            if unexpected is not None:
                file_locks._release_file_lock(unexpected)
                pytest.fail("integration acquisition event preceded its OS lock")
            acquisition_events.append(details["acquisition_seconds"])
        return original_emit(progress, event, **details)

    monkeypatch.setattr(drv._IntegrationProgress, "emit", observe_acquisition)

    def exclusive(
        args: argparse.Namespace,
        *,
        progress: molt_dev._IntegrationProgress,
        place: TryPlace | None = None,
    ) -> int:
        nonlocal held_identity
        assert Path(args.repo) == work
        stat = lock_path.stat()
        held_identity = (stat.st_dev, stat.st_ino)
        unexpected = file_locks._try_acquire_file_lock(lock_path, create=False)
        if unexpected is not None:
            file_locks._release_file_lock(unexpected)
            pytest.fail("exclusive body entered without its integration lock")
        if outcome == "driver-error":
            raise DriverError("independent integration failure")
        if outcome == "interrupt":
            raise KeyboardInterrupt("independent integration interruption")
        return 73

    monkeypatch.setattr(drv, "_integrate_exclusive", exclusive)
    args = _integrate_ns(drv, repo=str(work))
    if outcome == "success":
        assert drv.cmd_integrate(args) == 73
    elif outcome == "driver-error":
        with pytest.raises(DriverError, match="independent integration failure"):
            drv.cmd_integrate(args)
    else:
        with pytest.raises(
            KeyboardInterrupt, match="independent integration interruption"
        ):
            drv.cmd_integrate(args)
    assert len(acquisition_events) == 1
    assert acquisition_events[0] >= 0
    # A stable file remains; only the OS handle's lifetime governs ownership.
    stat = lock_path.stat()
    assert (stat.st_dev, stat.st_ino) == held_identity
    handle = file_locks._try_acquire_file_lock(lock_path, create=False)
    assert handle is not None, "terminal integration leaked its lock"
    file_locks._release_file_lock(handle)


def test_integrate_lock_covers_fetch_gates_push_confirmation_and_cleanup(
    drv, origin_and_clone, monkeypatch
):
    from molt import file_locks

    _, work = origin_and_clone
    _commit_file(work, "new-source.txt", "source\n", "source for complete integration")
    lock_path = work / ".git" / "molt-integrate.lock"
    observed = []

    def require_held(phase):
        handle = file_locks._try_acquire_file_lock(lock_path, create=False)
        if handle is not None:
            file_locks._release_file_lock(handle)
            pytest.fail(f"integration lock released before {phase}")
        observed.append(phase)

    original_git = drv.Git._run
    original_gate = drv.run_gate

    def git_run(self, args, **kwargs):
        if args[0] in {"fetch", "push"}:
            require_held(args[0])
        return original_git(self, args, **kwargs)

    def gate(command, repo, env):
        require_held("gate")
        return original_gate(command, repo, env)

    def cleanup(*args, **kwargs):
        require_held("cleanup")
        return EXIT_OK

    monkeypatch.setattr(drv.Git, "_run", git_run)
    monkeypatch.setattr(drv, "run_captured_gate", _captured_gate(gate))
    # Cleanup's own destructive/dirty-tree contract has separate real-worktree
    # tests above; this seam asserts the integration lock remains held at entry.
    monkeypatch.setattr(molt_dev_retire, "cleanup_worktree", cleanup)
    assert (
        drv.cmd_integrate(_integrate_ns(drv, repo=str(work), cleanup_worktree=True))
        == EXIT_OK
    )
    assert observed == ["fetch", "gate", "push", "fetch", "cleanup"]
    handle = file_locks._try_acquire_file_lock(lock_path, create=False)
    assert handle is not None
    file_locks._release_file_lock(handle)


@pytest.mark.parametrize("explicit", [False, True])
def test_integrate_gates_build_into_the_checkouts_cargo_target(
    drv, origin_and_clone, monkeypatch, tmp_path, explicit
):
    from molt.dx import project_cargo_target_dir

    _, work = origin_and_clone
    _commit_file(work, "gate-source.txt", "source\n", "source for gate target")
    monkeypatch.setenv("MOLT_PREFER_EXTERNAL_ARTIFACTS", "1")
    if explicit:
        monkeypatch.setenv("CARGO_TARGET_DIR", str(tmp_path / "operator-target"))
    else:
        monkeypatch.delenv("CARGO_TARGET_DIR", raising=False)
    targets = []

    def gate(command, repo, env):
        targets.append((env.environment["CARGO_TARGET_DIR"], dict(env.environment)))
        return 0

    monkeypatch.setattr(drv, "run_captured_gate", _captured_gate(gate))
    assert drv.cmd_integrate(_integrate_ns(drv, repo=str(work))) == EXIT_OK
    assert targets
    for target, env in targets:
        if explicit:
            assert target == str(tmp_path / "operator-target")
            continue
        # The target Molt's own builds of this checkout select, which outlives
        # the worktree: never the worktree's ./target.
        without = {
            key: value for key, value in env.items() if key != "CARGO_TARGET_DIR"
        }
        assert target == str(project_cargo_target_dir(work.resolve(), without))
        assert not Path(target).is_relative_to(work.resolve())


@pytest.mark.parametrize("outcome", ["success", "nonzero", "interrupt", "exception"])
def test_integration_progress_preserves_gate_outcomes(
    drv, origin_and_clone, monkeypatch, capsys, outcome
):
    from datetime import datetime

    _, work = origin_and_clone
    tip = _commit_file(work, "change.txt", "changed\n", "candidate")
    upstream = _git(work, "rev-parse", "origin/main").stdout.strip()
    shell = "printf '%s\\n' 'literal shell text'"
    argv = ("python", "-c", "print('literal [argument]')", "line\nbreak")
    commands = [shell, argv, "echo final-gate"]
    selected = [SelectedGate(command, ()) for command in commands]
    monkeypatch.setattr(GateConfig, "select", lambda *a, **kw: (selected, []))
    seen = []
    selected_environments = []

    def run_gate(command, repo, environment):
        seen.append(command)
        selected_environments.append(environment.environment)
        assert "PYTEST_ADDOPTS" not in environment.environment
        if command == argv:
            if outcome == "interrupt":
                raise KeyboardInterrupt("independent interrupted child")
            if outcome == "exception":
                raise DriverError("independent launch failure")
            if outcome == "nonzero":
                return 7
        return 0

    monkeypatch.setattr(drv, "run_captured_gate", _captured_gate(run_gate))
    monkeypatch.setenv("MOLT_EVENT_SECRET_CONTROL", "must-not-appear-in-events")
    monkeypatch.setenv("PYTEST_ADDOPTS", "--skip-slow")
    from molt import dx

    published = []

    def collect(env, *, cwd):
        output = capsys.readouterr().out
        terminal = json.loads(output.splitlines()[-1])
        assert terminal["event"] == "integration_finished"
        assert env is selected_environments[-1]
        assert cwd == work
        published.append(output)

    monkeypatch.setattr(dx, "collect_checkout_state_after_result", collect)
    args = _integrate_ns(drv, repo=str(work), no_push=True)
    if outcome == "interrupt":
        with pytest.raises(KeyboardInterrupt, match="independent interrupted child"):
            drv.cmd_integrate(args)
    elif outcome in {"exception", "nonzero"}:
        with pytest.raises(DriverError):
            drv.cmd_integrate(args)
    else:
        try:
            raise LookupError("unrelated caller exception")
        except LookupError:
            assert drv.cmd_integrate(args) == 0
    assert len(published) == 1
    output = "".join(published) + capsys.readouterr().out
    events = [json.loads(line) for line in output.splitlines()]
    expected_commands = commands if outcome == "success" else commands[:2]
    assert seen == expected_commands
    assert [event["event"] for event in events] == [
        "integration_lock_acquired",
        "candidate_selected",
        *[
            name
            for _ in expected_commands
            for name in ("gate_started", "gate_finished")
        ],
        "integration_finished",
    ]
    assert "must-not-appear-in-events" not in output
    assert all(event["schema"] == "molt.integration-progress.v1" for event in events)
    assert all(event["advisory"] is True for event in events)
    acquisition = events[0]
    assert acquisition["source_commit"] is None
    assert acquisition["upstream_commit"] is None
    assert acquisition["gate_total"] == 0
    assert 0 <= acquisition["acquisition_seconds"] <= acquisition["elapsed_seconds"]
    selected_events = events[1:]
    assert all(event["source_commit"] == tip for event in selected_events)
    assert all(event["upstream_commit"] == upstream for event in selected_events)
    assert all(event["gate_total"] == 3 for event in selected_events)
    assert all(
        datetime.fromisoformat(event["recorded_at"]).utcoffset().total_seconds() == 0
        for event in events
    )
    clocks = [event["monotonic_seconds"] for event in events]
    assert clocks == sorted(clocks)
    assert all(event["elapsed_seconds"] >= 0 for event in events)
    for ordinal, command in enumerate(expected_commands, 1):
        start, finish = selected_events[ordinal * 2 - 1 : ordinal * 2 + 1]
        expected = (
            {"kind": "shell", "source": command}
            if isinstance(command, str)
            else {"kind": "argv", "argv": list(command)}
        )
        assert start["command"] == finish["command"] == expected
        assert start["gate_ordinal"] == finish["gate_ordinal"] == ordinal
        assert start["toolchains"] == finish["toolchains"] == []
        assert finish["duration_seconds"] >= 0
    final_gate = events[-2]
    terminal = events[-1]
    expected_gate_rc = {
        "success": 0,
        "nonzero": 7,
        "interrupt": None,
        "exception": None,
    }
    assert final_gate["returncode"] == expected_gate_rc[outcome]
    assert (
        terminal["returncode"]
        == {"success": 0, "nonzero": 1, "interrupt": 130, "exception": 1}[outcome]
    )
    assert (
        terminal["status"]
        == {
            "success": "completed",
            "nonzero": "failed",
            "interrupt": "interrupted",
            "exception": "failed",
        }[outcome]
    )
    assert terminal["dry_run"] is False
    # A start event or successful prefix never claims whole-integration success.
    assert not any(event.get("status") == "completed" for event in events[:-1])
    assert _git(work, "rev-parse", "origin/main").stdout.strip() == upstream


def test_integration_progress_flushes_and_does_not_mask_output_failure(
    drv, monkeypatch
):
    writes = []

    def capture(value, *, flush):
        writes.append((json.loads(value), flush))

    monkeypatch.setattr(drv, "print", capture, raising=False)
    progress = drv._IntegrationProgress()
    progress.emit("candidate_selected")
    assert len(writes) == 1 and writes[0][1] is True
    assert writes[0][0]["source_commit"] is None
    assert writes[0][0]["upstream_commit"] is None

    def unavailable(*args, **kwargs):
        raise BrokenPipeError("closed diagnostics consumer")

    monkeypatch.setattr(drv, "print", unavailable)
    progress.emit("integration_finished", returncode=7)


def test_gate_time_summary_names_the_total_and_the_slowest_gates(drv):
    summary = drv.gate_time_summary(
        [(1.0, "ruff"), (612.25, "pytest serial"), (3.5, "clippy"), (40.0, "cargo")],
        top=2,
    )
    assert summary.splitlines() == [
        "    gates: 4 in 656.8 s; slowest:",
        "        612.2 s  pytest serial",
        "         40.0 s  cargo",
    ]


def test_integrate_dry_run_never_resolves_or_acquires_integration_lock(
    drv, origin_and_clone, monkeypatch
):
    _, work = origin_and_clone
    _commit_file(work, "dry-source.txt", "source\n", "dry-run source")
    lock_path = work / ".git" / "molt-integrate.lock"
    assert not lock_path.exists()

    def forbidden(*args, **kwargs):
        pytest.fail("dry-run entered the live integration lock policy")

    monkeypatch.setattr(drv, "_integration_lock_path", forbidden)
    monkeypatch.setattr(drv, "_try_acquire_file_lock", forbidden)
    commands = _record_driver_git_commands(drv, monkeypatch)
    assert (
        drv.cmd_integrate(_integrate_ns(drv, repo=str(work), dry_run=True)) == EXIT_OK
    )
    assert not lock_path.exists()
    assert not any(args[0] in {"fetch", "push", "rebase"} for args in commands)


# --------------------------------------------------------------------------
# namespace builders (argparse.Namespace with the fields each cmd reads)
# --------------------------------------------------------------------------


def _ns(drv, **kwargs):
    import argparse

    return argparse.Namespace(**kwargs)


def _integrate_ns(drv, **overrides):
    base = dict(
        repo=None,
        remote="origin",
        branch="main",
        dry_run=False,
        no_push=False,
        expected_upstream=None,
        candidate_controller=False,
        pinned_controller=None,
        wait_for_lock=False,
        marker=None,
        extra_gate=None,
        cleanup_worktree=False,
        ignore=None,
        session_id="devtool-test",
    )
    base.update(overrides)
    import argparse

    return argparse.Namespace(**base)


# --------------------------------------------------------------------------
# Hazard 11: backgrounded long-runs die silently (detached-run / detached-verify)
# --------------------------------------------------------------------------


def _dr_ns(drv, name, state_root, command, *, cwd=None, env=None, replace=False):
    options = [
        "detached-run",
        "--name",
        name,
        "--state-dir",
        str(state_root),
    ]
    if cwd is not None:
        options.extend(("--cwd", str(cwd)))
    for value in env or ():
        options.extend(("--env", value))
    if replace:
        options.append("--replace")
    return drv.build_parser().parse_args([*options, "--", *command])


def _dv_ns(drv, name, state_root, *, min_age_s=0.0, as_json=True):
    import argparse

    return argparse.Namespace(
        name=name, state_dir=str(state_root), min_age_s=min_age_s, json=as_json
    )


def _wait_done(
    drv: ModuleType,
    capsys: pytest.CaptureFixture[str],
    name: str,
    state_root: Path,
) -> dict:
    import time

    deadline = time.monotonic() + _HANG_BOUND_S
    last: dict | None = None
    while time.monotonic() < deadline:
        _rc, verdict = _verify_json(
            drv, capsys, _dv_ns(drv, name, state_root, min_age_s=0.0)
        )
        last = verdict
        if verdict["status"] == "done":
            return verdict
        if verdict["status"] == "died-silent":
            raise AssertionError(f"detached {name!r} died silently: {verdict}")
        time.sleep(0.1)
    raise AssertionError(
        f"detached {name!r} never completed within {_HANG_BOUND_S}s; last={last}"
    )


def _verify_json(drv, capsys, ns) -> tuple[int, dict]:
    import json as _json

    rc = drv.cmd_detached_verify(ns)
    out = capsys.readouterr().out
    payload = next(line for line in out.splitlines() if line.strip().startswith("{"))
    return rc, _json.loads(payload)


def test_subcommand_identity_destinations_never_alias_payloads(drv):
    import argparse

    def check(parser, identities):
        for action in parser._actions:
            assert action.dest not in identities, (parser.prog, action.dest)
            if isinstance(action, argparse._SubParsersAction):
                for child in action.choices.values():
                    check(child, identities | {action.dest})

    check(drv.build_parser(), set())


@pytest.mark.parametrize(
    ("argv", "pinned"),
    [
        (["lane", "start", "feature"], True),
        (["lane", "retire", "feature"], True),
        (["lane", "start", "feature", "--candidate-controller"], False),
        (["lane", "retire", "feature", "--candidate-controller"], False),
        (["lane", "list"], False),
        # The handoff itself: main's controller receives these and runs it.
        (
            [
                "lane",
                "start",
                "feature",
                "--repo",
                "/repo",
                "--pinned-controller",
                "a" * 32,
                "--controller-cwd",
                "/repo",
            ],
            False,
        ),
        (["land"], True),
        (["queue", "status"], False),
    ],
)
def test_lane_start_and_retire_run_mains_driver(drv, argv, pinned) -> None:
    """HF-468: a lane's start provisions it at main and its retirement judges
    its trees against main, so both run main's pinned driver, as land does;
    a driver at another commit read their manifests with another schema."""
    parsed = drv.build_parser().parse_args(argv)
    assert molt_dev.molt_dev_controller.runs_from_pinned_controller(parsed) is pinned


def test_detached_run_completes_and_records_rc(drv, tmp_path, capsys):
    state_root = tmp_path / "detached"
    # Exercise the complete dispatcher, not only the detached handler: payload
    # argv must never replace the subcommand identity used by the controller.
    argv = [
        "detached-run",
        "--name",
        "ok-run",
        "--state-dir",
        str(state_root),
        "--",
        sys.executable,
        "-c",
        "print('MARKER-OUT', flush=True)",
    ]
    parsed = drv.build_parser().parse_args(argv)
    assert parsed.command == "detached-run"
    payload = parsed.argv[1:] if parsed.argv[:1] == ["--"] else parsed.argv
    assert payload == argv[6:]
    assert not molt_dev.molt_dev_controller.runs_from_pinned_controller(parsed)
    rc = drv.main(argv)
    assert rc == EXIT_OK
    state = state_root / "ok-run"
    assert _wait_done(drv, capsys, "ok-run", state_root)["rc"] == 0
    # Unbuffered log captured the child's stdout despite daemonization.
    assert "MARKER-OUT" in (state / "run.log").read_text(encoding="utf-8")
    # cmd.json records the exact argv for postmortems.
    import json as _json

    recorded = _json.loads((state / "cmd.json").read_text(encoding="utf-8"))
    assert recorded["argv"][0] == sys.executable
    vrc, verdict = _verify_json(drv, capsys, _dv_ns(drv, "ok-run", state_root))
    assert vrc == EXIT_OK
    assert verdict["status"] == "done" and verdict["rc"] == 0


@pytest.mark.parametrize(
    "explicit_root", [False, True], ids=["default-root", "explicit-root"]
)
def test_detached_run_prints_a_verify_command_that_finds_its_state(
    drv, tmp_path, capsys, monkeypatch, explicit_root
):
    import tempfile

    from tools import molt_dev_detached as detached

    launch_temp = tmp_path / "launch temporary é"
    verify_temp = tmp_path / "later temporary é"
    unrelated_cwd = tmp_path / "unrelated cwd"
    for directory in (launch_temp, verify_temp, unrelated_cwd):
        directory.mkdir()
    launch_temp = launch_temp.resolve()
    verify_temp = verify_temp.resolve()
    # Observe a different default only in this test's detached module. Do not
    # change process-wide tempfile state used by guard/sentinel threads.
    install_thread_module_view(
        monkeypatch,
        "tempfile",
        tempfile,
        detached,
        gettempdir=lambda: str(launch_temp),
    )
    state_root = launch_temp / (
        "explicit runners" if explicit_root else "molt_dev_detached"
    )
    marker = tmp_path / "payload ran once"
    command = [
        sys.executable,
        "-c",
        "from pathlib import Path\n"
        f"with Path({str(marker)!r}).open('x', encoding='utf-8') as stream:\n"
        "    stream.write('ran once\\n')\n",
    ]
    options = [
        "detached-run",
        "--name",
        "hinted",
        "--json",
        "--verify-min-age-hint",
        "0",
    ]
    if explicit_root:
        options.extend(("--state-dir", str(state_root)))
    args = drv.build_parser().parse_args([*options, "--", *command])
    assert drv.cmd_detached_run(args) == 0
    printed = capsys.readouterr()
    launched = json.loads(printed.out)
    state = state_root / "hinted"
    argv = launched["verify_argv"]
    expected_prefix = [
        sys.executable,
        *(["-I"] if sys.flags.isolated else []),
        "-B",
        "-X",
        f"pycache_prefix={sys.pycache_prefix or ''}",
        "-X",
        f"utf8={sys.flags.utf8_mode}",
        str(SCRIPT_PATH),
    ]
    assert argv == [
        *expected_prefix,
        "detached-verify",
        "--name",
        "hinted",
        "--state-dir",
        str(state_root),
        "--min-age-s",
        "0",
    ]
    assert Path(argv[0]).is_absolute() and SCRIPT_PATH.is_absolute()
    assert launched["name"] == "hinted" and launched["state_dir"] == str(state)
    assert type(launched["pid"]) is int and launched["pid"] > 0
    # The human projection and machine handoff carry the same coordinates.
    if os.name == "nt":
        assert "JSON argument array; launch without a shell" in printed.err
        assert "      " + json.dumps(argv) in printed.err
    else:
        assert "POSIX shell command:" in printed.err
        assert "      " + shlex.join(argv) in printed.err
    assert _wait_done(drv, capsys, "hinted", state_root)["rc"] == 0
    pid_before = (state / "pid").read_bytes()
    command_before = (state / "cmd.json").read_bytes()
    assert int(pid_before) == launched["pid"]
    assert marker.read_text(encoding="utf-8") == "ran once\n"
    verify_env = dict(os.environ)
    verify_env.update(
        TMPDIR=str(verify_temp),
        TMP=str(verify_temp),
        TEMP=str(verify_temp),
        MOLT_PRESERVE_AMBIENT_TMPDIR="1",
    )
    # A fresh verifier with the default lookup cannot see the first process's
    # state. This independent negative proves the different environment is real.
    root_index = argv.index("--state-dir")
    missing_root = run_guarded_test_process(
        [*argv[:root_index], *argv[root_index + 2 :]],
        cwd=unrelated_cwd,
        env=verify_env,
        timeout=PYTHON_IDENTITY_PROBE_TIMEOUT_S,
    )
    assert missing_root.returncode != EXIT_OK
    assert "no state" in missing_root.stderr
    assert str(verify_temp / "molt_dev_detached" / "hinted") in missing_root.stderr
    # Execute the actual returned argv unchanged, from the other environment
    # and cwd. Verification observes the original run; it must never relaunch it.
    completed = run_guarded_test_process(
        argv, cwd=unrelated_cwd, env=verify_env, timeout=PYTHON_IDENTITY_PROBE_TIMEOUT_S
    )
    assert completed.returncode == EXIT_OK, completed.stdout + completed.stderr
    assert "DONE rc=0" in completed.stderr
    assert (state / "pid").read_bytes() == pid_before
    assert (state / "cmd.json").read_bytes() == command_before
    assert marker.read_text(encoding="utf-8") == "ran once\n"


# The bytecode prefix and UTF-8 mode reach the child independently, so two
# cases cover each value of each factor (pairwise); the full product added
# 44 s of child startups and no new path.
@pytest.mark.parametrize(("prefix_selected", "utf8"), [(False, 0), (True, 1)])
def test_detached_python_child_preserves_startup_policy_without_writes(
    tmp_path, prefix_selected, utf8
):
    from tools.command_execution import CommandExecutor
    from tests.python_environment_test_support import create_test_venv

    # Isolated startup must not import a borrowed image's editable donor via
    # sitecustomize before the child selects this checkout. Keep the private
    # installation outside the probe tree whose bytecode writes we observe.
    python = create_test_venv(tmp_path.with_name(tmp_path.name + "-python"))

    fixture = tmp_path / "fixture"
    fixture.mkdir()
    (fixture / "owned_probe.py").write_text("value = 37\n", encoding="utf-8")
    prefix = str(tmp_path / "selected bytecode") if prefix_selected else ""
    # -S prevents this deliberately unsafe old-helper control from importing
    # site packages before the owned fixture. The child's only source import
    # is ours; no immutable environment can acquire baseline bytecode writes.
    child = (
        "import sys; sys.path.insert(0, sys.argv[1]); import owned_probe; "
        "print(repr((sys.flags.isolated, sys.dont_write_bytecode, "
        "sys.pycache_prefix, sys.flags.utf8_mode, owned_probe.value)))"
    )
    parent = (
        "import json, subprocess, sys; sys.path.insert(0, sys.argv[1]); "
        "from tools.detached_execution import python_command; "
        "result = subprocess.check_output(python_command('-S', '-c', sys.argv[2], sys.argv[3]), text=True, encoding='utf-8'); "
        "print(json.dumps({'child': result, 'prefix': sys.pycache_prefix}))"
    )
    env = dict(
        os.environ,
        PYTHONDONTWRITEBYTECODE="1",
        PYTHONPYCACHEPREFIX=str(tmp_path / "ambient bytecode"),
        PYTHONUTF8=str(1 - utf8),
    )
    completed = CommandExecutor.for_file(__file__, stem="MOLT_PYTEST").run(
        [
            str(python),
            "-I",
            "-B",
            "-X",
            f"pycache_prefix={prefix}",
            "-X",
            f"utf8={utf8}",
            "-c",
            parent,
            str(REPO_ROOT),
            child,
            str(fixture),
        ],
        cwd=tmp_path,
        env=env,
        capture_output=True,
        text=True,
        encoding="utf-8",
        check=True,
        timeout=30,
    )
    observed = json.loads(completed.stdout)
    expected_prefix = prefix if prefix_selected else None
    assert observed["prefix"] == expected_prefix
    assert not list(tmp_path.rglob("*.pyc")), observed
    assert (fixture / "owned_probe.py").read_bytes() == b"value = 37\n"
    assert observed["child"].strip() == repr((1, True, expected_prefix, utf8, 37))


@pytest.mark.parametrize(("isolated", "expected_flags"), [(0, []), (1, ["-I"])])
def test_detached_verify_argv_preserves_interpreter_isolation(
    tmp_path, monkeypatch, isolated, expected_flags
):
    from types import SimpleNamespace

    from tools import molt_dev_detached as detached

    install_thread_module_view(
        monkeypatch,
        "sys",
        sys,
        detached_execution,
        flags=SimpleNamespace(isolated=isolated, utf8_mode=1),
        pycache_prefix="/selected bytecode",
    )
    state_root = tmp_path / "state root"
    assert detached.verify_command("retained", state_root, 31) == [
        sys.executable,
        *expected_flags,
        "-B",
        "-X",
        "pycache_prefix=/selected bytecode",
        "-X",
        "utf8=1",
        str(SCRIPT_PATH),
        "detached-verify",
        "--name",
        "retained",
        "--state-dir",
        str(state_root),
        "--min-age-s",
        "31",
    ]


def test_detached_runner_never_forks_the_live_python_process(drv):
    """Detachment stays safe under memory-guard and free-threaded callers."""
    source = (
        Path(drv.__file__)
        .with_name("detached_execution.py")
        .read_text(encoding="utf-8")
    )
    assert "os.fork(" not in source
    assert "start_new_session" in source


def test_detached_run_nonzero_rc_is_loud(drv, tmp_path, capsys):
    state_root = tmp_path / "detached"
    drv.cmd_detached_run(
        _dr_ns(
            drv,
            "fail-run",
            state_root,
            [sys.executable, "-c", "import sys; sys.exit(7)"],
        )
    )
    assert _wait_done(drv, capsys, "fail-run", state_root)["rc"] == 7
    vrc, verdict = _verify_json(drv, capsys, _dv_ns(drv, "fail-run", state_root))
    assert vrc == EXIT_FAIL
    assert verdict["status"] == "done" and verdict["rc"] == 7


def test_detached_daemon_survives_spawner_and_runs_in_new_session(
    drv, tmp_path, capsys
):
    state_root = tmp_path / "detached"
    rc = drv.cmd_detached_run(
        _dr_ns(
            drv,
            "sleeper",
            state_root,
            [sys.executable, "-c", "import time; time.sleep(2); print('woke')"],
        )
    )
    assert rc == EXIT_OK  # spawner returned while the daemon still runs
    state = state_root / "sleeper"
    assert not (state / "rc").exists()  # still running -> detachment is real
    sid_text = (state / "sid").read_text(encoding="utf-8").strip()
    if os.name == "nt":
        assert sid_text.startswith("windows-process-group:")
    else:
        # New session: daemon sid differs from the test process's sid.
        assert int(sid_text) != os.getsid(0)
    vrc, verdict = _verify_json(
        drv, capsys, _dv_ns(drv, "sleeper", state_root, min_age_s=0.0)
    )
    assert vrc == EXIT_OK and verdict["status"] == "running"
    assert _wait_done(drv, capsys, "sleeper", state_root)["rc"] == 0
    vrc2, verdict2 = _verify_json(drv, capsys, _dv_ns(drv, "sleeper", state_root))
    assert vrc2 == EXIT_OK and verdict2["status"] == "done"


def test_detached_run_refuses_live_duplicate_and_never_kills(drv, tmp_path, capsys):
    state_root = tmp_path / "detached"
    drv.cmd_detached_run(
        _dr_ns(
            drv,
            "dup",
            state_root,
            [sys.executable, "-c", "import time; time.sleep(3)"],
        )
    )
    state = state_root / "dup"
    live_pid = int((state / "pid").read_text(encoding="utf-8").strip())
    # A second spawn under the same name must REFUSE (never kill), even
    # with --replace (replace only clears DEAD state).
    for replace in (False, True):
        with pytest.raises(DriverError, match="RUNNING"):
            drv.cmd_detached_run(
                _dr_ns(
                    drv,
                    "dup",
                    state_root,
                    [sys.executable, "-c", "print('imposter')"],
                    replace=replace,
                )
            )
    # The original daemon was not harmed by the refusals.
    assert drv.probe_pid(live_pid)["alive"]
    assert _wait_done(drv, capsys, "dup", state_root)["rc"] == 0
    # After completion: same name still refuses WITHOUT --replace...
    with pytest.raises(DriverError, match="--replace"):
        drv.cmd_detached_run(
            _dr_ns(drv, "dup", state_root, [sys.executable, "-c", "print('x')"])
        )
    # ...and respawns cleanly WITH --replace.
    rc = drv.cmd_detached_run(
        _dr_ns(
            drv,
            "dup",
            state_root,
            [sys.executable, "-c", "print('second')"],
            replace=True,
        )
    )
    assert rc == EXIT_OK
    assert _wait_done(drv, capsys, "dup", state_root)["rc"] == 0
    assert "second" in (state / "run.log").read_text(encoding="utf-8")


def test_detached_verify_detects_died_silent(
    drv: ModuleType,
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from tools import molt_dev_detached

    # Fabricate the hazard-11 signature: a pid that is GONE and no rc file.
    dead_pid = 999_999_999
    state = tmp_path / "detached" / "ghost"
    state.mkdir(parents=True)
    (state / "pid").write_text(str(dead_pid), encoding="utf-8")
    (state / "run.log").write_text("", encoding="utf-8")
    vrc, verdict = _verify_json(
        drv, capsys, _dv_ns(drv, "ghost", tmp_path / "detached")
    )
    assert vrc == EXIT_FAIL
    assert verdict["status"] == "died-silent"

    def finish_during_probe(pid: int) -> dict[str, int | bool]:
        (state / "rc").write_text("7", encoding="utf-8")
        return {"pid": pid, "alive": False}

    monkeypatch.setattr(molt_dev_detached, "probe_pid", finish_during_probe)
    vrc, verdict = _verify_json(drv, capsys, _dv_ns(drv, "ghost", state.parent))
    assert vrc == EXIT_FAIL
    assert verdict["status"] == "done" and verdict["rc"] == 7


def test_detached_verify_too_young_is_not_trusted(drv, tmp_path, capsys):
    state_root = tmp_path / "detached"
    drv.cmd_detached_run(
        _dr_ns(
            drv,
            "young",
            state_root,
            [sys.executable, "-c", "import time; time.sleep(3)"],
        )
    )
    vrc, verdict = _verify_json(
        drv, capsys, _dv_ns(drv, "young", state_root, min_age_s=9999.0)
    )
    assert vrc == EXIT_FAIL
    assert verdict["status"] == "too-young"
    assert _wait_done(drv, capsys, "young", state_root)["rc"] == 0


def test_detached_run_missing_command_is_usage_error(drv, tmp_path):
    with pytest.raises(DriverError) as exc_info:
        drv.cmd_detached_run(_dr_ns(drv, "noop", tmp_path / "detached", []))
    assert exc_info.value.code == EXIT_USAGE


def test_detached_run_exec_failure_records_sentinel_rc(drv, tmp_path, capsys):
    state_root = tmp_path / "detached"
    drv.cmd_detached_run(
        _dr_ns(
            drv,
            "noexec",
            state_root,
            ["/nonexistent/binary/definitely-not-here"],
        )
    )
    state = state_root / "noexec"
    assert _wait_done(drv, capsys, "noexec", state_root)["rc"] == 127
    assert "exec failed" in (state / "run.log").read_text(encoding="utf-8")
    vrc, verdict = _verify_json(drv, capsys, _dv_ns(drv, "noexec", state_root))
    assert vrc == EXIT_FAIL
    assert verdict["status"] == "done" and verdict["rc"] == 127


# --------------------------------------------------------------------------
# Hazard 12: split-root toolchain (difftest)
# --------------------------------------------------------------------------


def test_difftest_toolchain_env_roots_frontend_and_backend_together(drv, tmp_path):
    """The hazard-12 core: ONE --root drives BOTH the frontend import path
    (PYTHONPATH) and the runtime/backend build root (MOLT_PROJECT_ROOT), so a
    worktree edit can never be silently compiled out of one but not the other.
    """
    root = tmp_path / "wt"
    env = drv._difftest_toolchain_env(root, "sess-x", None)
    assert env["MOLT_PROJECT_ROOT"] == str(root)
    assert env["PYTHONPATH"].split(os.pathsep)[0] == str(root / "src")
    assert env["MOLT_SESSION_ID"] == "sess-x"


def test_difftest_toolchain_env_preserves_existing_pythonpath(
    drv, tmp_path, monkeypatch
):
    monkeypatch.setenv("PYTHONPATH", "/pre/existing")
    env = drv._difftest_toolchain_env(tmp_path, "s", None)
    parts = env["PYTHONPATH"].split(os.pathsep)
    assert parts[0] == str(tmp_path / "src")
    assert "/pre/existing" in parts  # prepended, not clobbered


def test_difftest_toolchain_env_passthrough_and_bad_kv(drv, tmp_path):
    env = drv._difftest_toolchain_env(tmp_path, "s", ["MOLT_TRACE_X=1"])
    assert env["MOLT_TRACE_X"] == "1"
    with pytest.raises(DriverError) as exc:
        drv._difftest_toolchain_env(tmp_path, "s", ["NOEQUALS"])
    assert exc.value.code == EXIT_USAGE


def _difftest_ns(drv, program, root):
    return drv.build_parser().parse_args(
        ["difftest", str(program), "--root", str(root)]
    )


def test_difftest_refuses_non_molt_root(drv, tmp_path):
    """A --root without the Molt CLI package is a LOUD usage refusal, never a
    build that silently uses the canonical checkout's runtime."""
    prog = tmp_path / "p.py"
    prog.write_text("print('hi')\n", encoding="utf-8")
    not_a_checkout = tmp_path / "empty"
    not_a_checkout.mkdir()
    with pytest.raises(DriverError) as exc:
        drv.cmd_difftest(_difftest_ns(drv, prog, not_a_checkout))
    assert exc.value.code == EXIT_USAGE
    assert "not a molt checkout" in str(exc.value)


def test_difftest_refuses_missing_program(drv):
    """A missing program file refuses before any build (root is the real repo
    so the root check passes and the program check fires)."""
    with pytest.raises(DriverError) as exc:
        drv.cmd_difftest(_difftest_ns(drv, REPO_ROOT / "does-not-exist.py", REPO_ROOT))
    assert exc.value.code == EXIT_USAGE
    assert "not found" in str(exc.value)


def test_difftest_runs_the_roots_own_oracle_with_one_toolchain_root(
    drv: ModuleType, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """difftest delegates to --root's tests/molt_diff.py, never the driver's.

    The oracle, the frontend (PYTHONPATH) and the runtime/backend
    (MOLT_PROJECT_ROOT) must all come from --root (hazard 12), and the oracle's
    failure must fail the verb with the rooted maintenance selection.
    """
    root = tmp_path / "wt"
    (root / "src" / "molt" / "cli").mkdir(parents=True)
    (root / "tests").mkdir()
    (root / "src" / "molt" / "cli" / "__init__.py").write_text("", encoding="utf-8")
    (root / "tests" / "molt_diff.py").write_text("", encoding="utf-8")
    program = root / "case.py"
    program.write_text("print('ok')\n", encoding="utf-8")
    launched = []
    outcomes = iter([0, 9])

    def live_gate(
        command: tuple[str, ...], *, repo: Path, env: ProcessEnvironment
    ) -> int:
        launched.append((command, repo, env))
        return next(outcomes)

    monkeypatch.setattr(drv, "_run_live_gate", live_gate)
    monkeypatch.setattr(drv, "_collect_driver_maintenance", lambda *_a: None)
    ns = drv.build_parser().parse_args(
        ["difftest", str(program), "--root", str(root), "--target", "wasm"]
        + ["--target", "native", "--python-version", "3.12", "--json"]
    )
    assert drv.cmd_difftest(ns) == EXIT_OK
    with pytest.raises(DriverError) as failed:
        drv.cmd_difftest(ns)

    command, repo, env = launched[0]
    assert command == (
        sys.executable,
        str(root / "tests" / "molt_diff.py"),
        "--python-version",
        "3.12",
        "--target",
        "wasm",
        "--target",
        "native",
        "--json",
        str(program),
    )
    assert repo == root
    assert env["MOLT_PROJECT_ROOT"] == str(root)
    assert env["PYTHONPATH"].split(os.pathsep)[0] == str(root / "src")
    assert "exited 9" in str(failed.value)
    assert failed.value.maintenance_selection[0] == root


def _commit_integration_policy(work: Path, commands: list[str]) -> str:
    return _commit_file(
        work,
        "tools/proof_plan.toml",
        "always = " + json.dumps(commands) + "\n",
        "policy",
    )


def _integration_python(source: str) -> str:
    return shlex.join([sys.executable, "-c", source])


@pytest.mark.parametrize("fails", [False, True])
def test_farm_exec_runs_one_command_at_the_exact_commit(
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    tmp_path: Path,
    fails: bool,
) -> None:
    """A lane offloads one heavy command to a farm host through the remote
    landing executor: the gate is the command, at the checkout's HEAD."""
    from tools import trunk_landing, trunk_loop

    sent: list[tuple[tuple[str, ...], tuple[str, ...], str, str]] = []
    monkeypatch.setattr(trunk_loop, "checked", lambda _argv: "c" * 40)

    def remote(
        repo: Path,
        commit: str,
        gates: Sequence[SelectedGate],
        *,
        config: GateConfig,
        purpose: trunk_landing.FarmPurpose,
        expected_seconds: int,
    ) -> trunk_landing.RemoteRun:
        assert expected_seconds == 13
        (gate,) = gates
        assert isinstance(gate.command, tuple)
        sent.append((gate.command, gate.toolchains, commit, purpose))
        if fails:
            raise CandidateFailure("remote landing gate failed: exit 1")
        return trunk_landing.RemoteRun(
            [(12.5, molt_dev_gates.display(gate.command))], tmp_path, None
        )

    monkeypatch.setattr(trunk_landing, "run_remote", remote)
    monkeypatch.setattr(trunk_landing, "farm_platform", lambda *_: _X86_LINUX_FARM)
    # The fake farm admits at once (molt_dev_precheck._farm_wait).
    monkeypatch.setattr(
        trunk_landing, "place_run", lambda *_, **__: ("f", {"candidates": {"f": {}}})
    )
    rc = trunk_landing.exec_remote(
        [
            "--repo",
            str(REPO_ROOT),
            "--expected-seconds",
            "13",
            "--toolchain",
            "python",
            "--",
            "python",
            "tests/molt_diff.py",
            "a b.py",
        ]
    )
    assert sent == [
        (("python", "tests/molt_diff.py", "a b.py"), ("python",), "c" * 40, "exec")
    ]
    output = capsys.readouterr()
    if fails:
        assert rc == 1 and "command failed at" in output.err
    else:
        assert rc == 0 and f"logs: {tmp_path}" in output.out


def test_farm_exec_observes_changed_external_script_at_same_path(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    tmp_path: Path,
    borrowed_gate_python: object,
) -> None:
    from tools import trunk_landing
    from tools.proof_plan import CargoTargetAccess

    _, work = origin_and_clone
    script = tmp_path / "job.py"
    command = (
        sys.executable,
        "-c",
        "import runpy, sys; runpy.run_path(sys.argv[1])",
        str(script),
    )
    commit = _commit_file(work, "tools/proof_plan.toml", _CARGO_TOOL_POLICY, "policy")
    request = trunk_landing.landing_request(
        commit,
        _git(work, "rev-parse", "HEAD^{tree}").stdout.strip(),
        [
            SelectedGate(
                command, ("cargo",), cargo_target_access=CargoTargetAccess.ISOLATED
            )
        ],
        config=GateConfig.load(work / "tools/proof_plan.toml"),
        keep_going=False,
        purpose=trunk_landing.FarmPurpose.EXEC,
    )
    from molt.disk_capacity import BatchReservation

    for code in (0, 1):
        script.write_text(f"raise SystemExit({code})", encoding="utf-8")
        output = tmp_path / f"output-{code}"
        output.mkdir()
        rc = trunk_landing.execute(
            {"landing": request, "checkout": str(work)},
            output,
            reservation=BatchReservation(24 << 30),
        )
        receipt = json.loads((output / "receipt.json").read_bytes())
        assert rc == code
        assert receipt["status"] == ("failure" if code else "success"), receipt


def test_a_remote_landing_request_names_the_toolchains_admission_records(
    tmp_path: Path,
) -> None:
    """The remote host fingerprints each gate's toolchain closure (a cargo gate
    also admits git). The request must name that same closure, or a passing
    farm run is refused as "receipt omits admitted toolchains" (2026-11-29,
    the first farm landing on molt-gate)."""
    from tools import trunk_landing
    from tools.molt_dev_policy import GateConfig

    config = GateConfig.load(REPO_ROOT / "tools" / "proof_plan.toml")
    gate = SelectedGate("echo crate tests", ("python", "rustc", "cargo"))
    request = trunk_landing.landing_request(
        "a" * 40,
        "b" * 40,
        [gate],
        config=config,
        keep_going=False,
        purpose=trunk_landing.FarmPurpose.LANDING,
    )
    assert "git" in request["toolchains"]
    assert set(request["toolchains"]) == set(config.admitted_toolchain_names([gate]))
    # A trunk writer with no per-gate profile must reach the candidate.
    wire = dict(request["gates"][0])
    wire.pop("backend_profile", None)
    assert trunk_landing.decode_gates([wire]) == (gate,)
    del wire["backend"]
    refused = {**request, "gates": [wire]}
    record = {"landing": refused, "checkout": str(tmp_path)}
    assert trunk_landing.execute(record, tmp_path) == 1
    failure = json.loads((tmp_path / "receipt.json").read_bytes())
    assert failure["passed"] == []
    with pytest.raises(GateStopped, match="incomplete or unknown"):
        trunk_landing.admit_result(failure, refused, config=config)
    base = {
        "schema": trunk_landing.SCHEMA,
        "source_commit": request["commit"],
        "source_tree": request["tree"],
        "source_tree_state": "clean",
        "request_sha256": trunk_landing.request_digest(request),
        "status": "success",
        "passed": [0],
        "seconds": [1.0],
    }
    admitted = {name: {} for name in request["toolchains"]}
    trunk_landing.admit_result(
        {**base, "toolchains": admitted}, request, config=_gate_config()
    )
    # A stopped executor never reached a clean tree; its own error surfaces.
    stopped = {**base, "status": "infrastructure", "source_tree_state": "unknown"}
    with pytest.raises(DriverError, match="infrastructure stopped: refused"):
        trunk_landing.admit_result(
            {**stopped, "error": "refused"}, request, config=_gate_config()
        )
    missing = {name: {} for name in request["toolchains"] if name != "git"}
    with pytest.raises(DriverError, match="omits admitted toolchains"):
        trunk_landing.admit_result(
            {**base, "toolchains": missing}, request, config=_gate_config()
        )


@pytest.mark.parametrize("keep_going", [False, True])
@pytest.mark.parametrize("exitcode", [0, 7])
@pytest.mark.host("posix", "farm capture uses POSIX pipes")
def test_remote_landing_executes_selected_gates_without_publishing(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    tmp_path: Path,
    borrowed_gate_python: object,
    exitcode: int,
    keep_going: bool,
) -> None:
    from tools import trunk_landing

    _, work = origin_and_clone
    upstream = _git(work, "rev-parse", "origin/main").stdout.strip()
    output = tmp_path / "remote-output"
    deferred = keep_going
    ordinal = 2 if deferred else 1
    stdout = output / f"gate-{ordinal:03d}.stdout.log"
    stderr = output / f"gate-{ordinal:03d}.stderr.log"
    limit = 256 * 1024
    half = limit // 2
    command = _integration_python(
        "import os, sys; "
        "sys.stdout.buffer.write(b'a' * 131072 + b'\\ntest failed_case ... FAILED\\nassertion left == right failed\\n' + b'x' * 400000 + b'b' * 131072); "
        "sys.stderr.buffer.write(b'c' * 131072 + b'y' * 500000 + b'd' * 131072); "
        f"raise SystemExit({exitcode})"
    )
    policy = "always = " + json.dumps([command]) + "\n"
    if deferred:
        policy += '[[toolchain_policy]]\nname = "node"\nexecutable = "node"\n'
    commit = _commit_file(work, "tools/proof_plan.toml", policy, "policy")
    gate = SelectedGate(command, ())
    gates = [gate]
    tools = []
    if deferred:
        gates.insert(0, SelectedGate("exit 99", ("node",)))
        tools = ["node"]
        (tmp_path / "provision.json").write_text(
            json.dumps({"admission": {"refused": {"node": "unavailable"}}}),
            encoding="utf-8",
        )
    request = {
        "commit": commit,
        "tree": _git(work, "rev-parse", "HEAD^{tree}").stdout.strip(),
        "gates": trunk_landing.gate_records(gates),
        "toolchains": tools,
        "keep_going": keep_going,
        "purpose": "postsubmit" if keep_going else "landing",
    }
    output.mkdir()
    rc = trunk_landing.execute({"landing": request, "checkout": str(work)}, output)
    receipt = json.loads((output / "receipt.json").read_text(encoding="utf-8"))
    assert rc == (0 if exitcode == 0 else 1), receipt
    assert receipt["status"] == ("success" if exitcode == 0 else "failure"), receipt
    assert (
        stdout.read_bytes()
        == b"a" * half
        + b"\ntest failed_case ... FAILED\nassertion left == right failed\n"
        + b"x" * 400000
        + b"b" * half
    )
    if exitcode:
        assert "test failed_case ... FAILED" in receipt["error"]
        assert "assertion left == right failed" in receipt["error"]
        assert str(stdout) in receipt["error"]
    assert stderr.read_bytes() == b"c" * half + b"y" * 500000 + b"d" * half
    lines = (output / "gate-events.jsonl").read_bytes().splitlines(keepends=True)
    assert all(len(line) <= 256 for line in lines)
    start, end = map(json.loads, lines)
    assert start == {"event": "gate_started", "gate": ordinal, "dir": ".", "attempt": 1}
    assert end["event"] == "gate_finished"
    assert end["gate"] == start["gate"] and end["attempt"] == start["attempt"]
    assert end["rc"] == exitcode and end["dropped"] in (None, [0, 0])
    if exitcode and not keep_going:
        with pytest.raises(CandidateFailure, match="remote landing gate failed"):
            trunk_landing.admit_result(receipt, request, config=_gate_config())
    else:
        # A keep-going failure is admitted; its receipt names no passed gate.
        trunk_landing.admit_result(receipt, request, config=_gate_config())
        assert receipt["passed"] == ([] if exitcode else [ordinal - 1])
    assert (
        _git(work, "ls-remote", "origin", "refs/heads/main").stdout.split()[0]
        == upstream
    )
    assert _git(work, "rev-parse", "HEAD").stdout.strip() == commit


def _gate_config() -> GateConfig:
    return GateConfig.load(REPO_ROOT / "tools" / "proof_plan.toml")


def test_red_landing_records_later_heavy_failures_in_the_same_receipt(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    tmp_path: Path,
    borrowed_gate_python: object,
) -> None:
    from tools import trunk_landing

    _, work = origin_and_clone
    gates = []
    for name, passes in (
        ("wasm_runtime_call_signature_authority", False),
        ("later_independent_check", False),
        ("passing_check", True),
    ):
        path = f"tests/test_{name}.py"
        _commit_file(work, path, f"def test_check():\n    assert {passes}\n", name)
        gates.append(
            SelectedGate(("python", "-m", "pytest", "-q", path), (), pytest=True)
        )
    commit = _commit_integration_policy(work, [])
    config = _gate_config()
    request = trunk_landing.landing_request(
        commit,
        _git(work, "rev-parse", "HEAD^{tree}").stdout.strip(),
        gates,
        config=config,
        keep_going=True,
        purpose=trunk_landing.FarmPurpose.LANDING,
    )
    output = tmp_path / "red-output"
    output.mkdir()
    assert (
        trunk_landing.execute({"landing": request, "checkout": str(work)}, output) == 1
    )
    receipt = json.loads((output / "receipt.json").read_bytes())
    assert receipt["status"] == "failure", receipt
    assert receipt["passed"] == [2]
    assert set(receipt["failed"]) == {
        molt_dev_gates.display(gate.command) for gate in gates[:2]
    }
    assert len(receipt["seconds"]) == 3


def test_a_farm_worker_reports_an_unfit_gate_as_unproven(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    tmp_path: Path,
    borrowed_gate_python: object,
) -> None:
    from tools import trunk_landing

    _, work = origin_and_clone
    path = "tests/test_wide.py"
    _commit_file(work, path, "def test_check():\n    pass\n", "wide")
    # Post-submit gives a pytest gate the options of this repository's
    # conftest, which this checkout lacks. So the gate that runs is a command.
    size = "--molt-worker-memory-gb=1024"
    gates = [
        SelectedGate(_integration_python("raise SystemExit(0)"), ()),
        SelectedGate(("python", "-m", "pytest", "-q", size, path), (), pytest=True),
    ]
    commit = _commit_integration_policy(work, [])
    config = _gate_config()
    request = trunk_landing.landing_request(
        commit,
        _git(work, "rev-parse", "HEAD^{tree}").stdout.strip(),
        gates,
        config=config,
        keep_going=True,
        purpose=trunk_landing.FarmPurpose.POSTSUBMIT,
    )
    output = tmp_path / "unproven"
    output.mkdir()
    record = {"landing": request, "checkout": str(work)}
    assert trunk_landing.execute(record, output) == 1
    receipt = json.loads((output / "receipt.json").read_bytes())
    assert receipt["status"] == "unproven", receipt
    assert receipt["passed"] == [0]
    assert [(item["gate"], item["floor_bytes"]) for item in receipt["not_run"]] == [
        (1, 1 << 40)
    ]
    trunk_landing.admit_result(receipt, request, config=config)


@pytest.mark.parametrize("route", ["queue", "fast"])
def test_red_landing_runs_later_serial_gates_after_a_closed_deadline(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    route: Literal["queue", "fast"],
) -> None:
    from tools import landing_receipt, molt_dev_policy, molt_dev_queue

    _, work = origin_and_clone
    base = _remote_main(work)
    later = tmp_path / "later-gate"
    commands = ["exit 7", "sleep 5", f"echo completed > {shlex.quote(str(later))}"]
    _commit_file(
        work,
        "tools/proof_plan.toml",
        'always = []\n[[rule]]\nname = "serial"\nglobs = ["**"]\ntoolchains = []\n'
        + f"gates = {json.dumps(commands)}\n",
        "red landing deadline control",
    )
    _record_red_gate(work, SelectedGate(commands[0], ()))
    monkeypatch.setattr(
        molt_dev_policy,
        "FAST_LANDING_BUDGET",
        molt_dev_policy.PrecheckBudget(seconds=1),
    )

    if route == "queue":
        head = _git(work, "rev-parse", "HEAD").stdout.strip()
        paths, requests = _enqueue(drv, work, head)
        assert _run_queue(drv, work) == EXIT_OK
        stopped = molt_dev_queue.read_result(paths, requests[0].id)
        assert stopped["status"] == "stopped"
        assert stopped["stop"] == {"stage": "precheck", "reason": "incomplete"}
        assert "incomplete candidate comparison" in stopped["detail"]
        assert "reached its 1 s deadline" in stopped["detail"]
        assert not molt_dev_queue.pending(paths)
    else:
        assert _land_fast(drv, work, "--no-push") == EXIT_FAIL
    assert later.read_text(encoding="utf-8") == "completed\n"
    tree = _git(work, "rev-parse", "HEAD^{tree}").stdout.strip()
    path = landing_receipt.receipt_path(work / ".git", tree=tree, base=base)
    receipt = json.loads(path.with_suffix(".failed.json").read_bytes())
    assert [gate["command"] for gate in receipt["gates"]] == commands[-1:]
    assert _remote_main(work) == base


@pytest.mark.skipif(os.name == "nt", reason="flock semantics per open description")
@pytest.mark.parametrize("demand", ["host_capacity.Demand(1, 1)", "None"])
@pytest.mark.usefixtures("ample_host_memory")
def test_aged_development_work_never_runs_between_two_gates_of_a_try(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, demand: str
) -> None:
    """2026-12-30: a proof that waited behind one gate of a live try held the
    host for 12 minutes before the try's next gate."""
    from dataclasses import replace

    from molt import host_capacity
    from tests.process_guard_common import (
        close_owned_test_process,
        install_module_view,
        start_owned_test_process,
    )

    state = tmp_path / "host-work"
    admitted = tmp_path / "development.txt"
    development = (
        "import sys\n"
        "from pathlib import Path\n"
        "from molt import host_capacity\n"
        "host_capacity._POLL_SECONDS = 0.02\n"
        "with host_capacity.host_work_slot(Path(sys.argv[1]), label='proof',"
        " work=host_capacity.HostWorkClass.DEVELOPMENT, say=lambda _: None,"
        f" demand={demand}):\n"
        "    Path(sys.argv[2]).write_text('ran', encoding='utf-8')\n"
    )
    first = SelectedGate(("cargo", "check"), ("cargo",))
    second = SelectedGate(("cargo", "test"), ("cargo",))
    children: list[subprocess.Popen[str]] = []
    ran: list[str] = []
    aged = 0
    monkeypatch.delenv(host_capacity.HOST_WORK_HELD_ENV, raising=False)
    monkeypatch.setattr(host_capacity, "host_work_dir", lambda _repo: state)
    monkeypatch.setattr(host_capacity, "_POLL_SECONDS", 0.02)
    install_module_view(
        monkeypatch,
        "time",
        time,
        host_capacity,
        time_ns=lambda: time.time_ns() + aged,
    )

    def run(
        command: str | Sequence[str], *_args: object, **_kwargs: object
    ) -> molt_dev_gates.GateOutcome:
        nonlocal aged
        assert not admitted.exists(), "development work ran before the try's last gate"
        ran.append(command if isinstance(command, str) else shlex.join(command))
        if not children:
            children.append(
                start_owned_test_process(
                    [sys.executable, "-c", development, str(state), str(admitted)]
                )
            )
            deadline = time.monotonic() + _HANG_BOUND_S
            # It queues. Before the fix, work with no demand took the class lock.
            while not (
                list((state / "development.queue").glob("*.ticket"))
                or (state / "development.holder").exists()
            ):
                assert children[0].poll() is None and time.monotonic() < deadline
                time.sleep(0.02)
            # This gate takes longer than the head start of a new try ticket.
            aged = 400 * 1_000_000_000
        return _gate_outcome(0, "", "")

    gates = [first, second]
    # The farm executor's runtime: its class names the try, not a clock.
    runtime = replace(
        _heavy_runtime(molt_dev_gates, tmp_path, gates, run),
        work_class=host_capacity.HostWorkClass.TRY_RUN,
        integration=False,
        admission_timeout=_CALLBACK_BOUND_S,
        # Unequal memory puts each gate in a batch of its own.
        observations={second: molt_dev_gates.GateObservation(10 << 30, None)},
    )
    try:
        molt_dev_gates.run_selected_gates(gates, runtime, [], host_limit=lambda: 1)
        assert len(ran) == 2
        assert children[0].wait(timeout=_HANG_BOUND_S) == 0
        assert admitted.exists()
        assert not list(state.rglob("*.ticket"))
    finally:
        for child in children:
            close_owned_test_process(child)


@pytest.mark.skipif(os.name == "nt", reason="flock semantics per open description")
@pytest.mark.usefixtures("ample_host_memory")
def test_development_work_waits_for_the_base_replay_on_this_host(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The place belonged to one arm. Work that queued during the candidate
    took the host before the serial base replay."""
    from dataclasses import replace

    from molt import host_capacity

    queue = tmp_path / "host-work" / "development.queue"
    development: list[tuple[Path, BinaryIO]] = []
    gate = SelectedGate(("cargo", "check"), ("cargo",))
    monkeypatch.delenv(host_capacity.HOST_WORK_HELD_ENV, raising=False)

    def run(*_args: object, **_kwargs: object) -> molt_dev_gates.GateOutcome:
        if not development:
            rank = host_capacity.HostWorkClass.DEVELOPMENT.queue_rank
            development.append(host_capacity._take_ticket(queue, rank))
        return _gate_outcome(0, "", "")

    def arm(name: str, place: TryPlace, *, follows: bool) -> None:
        runtime = replace(
            _heavy_runtime(molt_dev_gates, tmp_path / name, [gate], run),
            work_class=host_capacity.HostWorkClass.TRY_RUN,
            integration=False,
            admission_timeout=_CALLBACK_BOUND_S,
            place=place.local(),
            arm_follows=follows,
        )
        molt_dev_gates.run_selected_gates([gate], runtime, [], host_limit=lambda: 1)
        assert runtime.passed == [gate]

    try:
        with TryPlace() as place:
            arm("candidate", place, follows=True)
            assert host_capacity.preceding_ticket(queue, development[0][0]) is not None
            arm("base", place, follows=False)
            assert host_capacity.preceding_ticket(queue, development[0][0]) is None
            # A comparison that never runs leaves nothing behind either.
            arm("other", place, follows=True)
        assert host_capacity.preceding_ticket(queue, development[0][0]) is None
    finally:
        for ticket in development:
            host_capacity._drop_ticket(*ticket)


@pytest.mark.usefixtures("ample_host_memory")
def test_a_failed_handover_keeps_the_result_of_the_finished_gate(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The next gate's ticket needs a file. A full disk replaced the finished
    gate's result with an ``OSError``, even after the last gate."""
    from dataclasses import replace

    from molt import host_capacity

    gates = [SelectedGate(("cargo", name), ("cargo",)) for name in ("check", "test")]
    take = host_capacity._take_ticket
    taken: list[int] = []

    def full_disk(
        queue: Path, rank: int, *, arrival_ns: int | None = None, claim: bytes = b""
    ) -> tuple[Path, BinaryIO]:
        taken.append(rank)
        if len(taken) > 1:
            raise OSError(errno.ENOSPC, "no space left on device")
        return take(queue, rank, arrival_ns=arrival_ns, claim=claim)

    monkeypatch.delenv(host_capacity.HOST_WORK_HELD_ENV, raising=False)
    monkeypatch.setattr(host_capacity, "_take_ticket", full_disk)

    def runtime(name: str, returncode: int) -> molt_dev_gates.GateRuntime:
        def run(*_args: object, **_kwargs: object) -> molt_dev_gates.GateOutcome:
            return _gate_outcome(returncode, "", "")

        return replace(
            _heavy_runtime(molt_dev_gates, tmp_path / name, gates, run),
            work_class=host_capacity.HostWorkClass.TRY_RUN,
            integration=False,
            retry_failures=False,
            observations={gates[1]: molt_dev_gates.GateObservation(10 << 30, None)},
        )

    # No gate follows the last one, so nothing is reserved after it.
    alone = runtime("alone", 0)
    molt_dev_gates.run_selected_gates(gates[:1], alone, [], host_limit=lambda: 1)
    assert alone.passed == gates[:1] and len(taken) == 1

    for returncode in (0, 7):
        taken.clear()
        pair = runtime(f"pair-{returncode}", returncode)
        with pytest.raises(molt_dev_gates.GateHandoverFailed) as stopped:
            molt_dev_gates.run_selected_gates(
                gates, pair, [], host_limit=lambda: 1, keep_going=True
            )
        assert len(taken) == 2
        finished, failed = stopped.value.passed, stopped.value.failed
        if returncode == 0:
            assert len(finished) == 1 and failed is None
        else:
            assert finished == () and failed is not None and len(failed.shown) == 1
        assert not list((tmp_path / "host-work").rglob("*.ticket"))
        assert not list((tmp_path / "host-work").rglob("*.grant"))


def test_red_fast_try_run_releases_unadmitted_cargo_at_deadline(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from dataclasses import replace

    from molt import host_capacity
    from tools.molt_dev_try_run import TryPhase, TryRunClock

    gate = SelectedGate(("cargo", "check"), ("cargo",))
    now = 0.0
    clock = TryRunClock("red fast try run", 60.0, lambda: now, wait_seconds=1.0)
    state = tmp_path / "host-work"
    observed = host_capacity.HostBudget(
        cpus=8, memory_bytes=64 * 1024**3, available_bytes=1
    )

    def observe() -> host_capacity.HostBudget:
        nonlocal now
        now += 1.0
        return observed

    monkeypatch.setattr(host_capacity, "host_work_dir", lambda _repo: state)
    monkeypatch.setattr(host_capacity, "_POLL_SECONDS", 0)
    monkeypatch.setattr(host_capacity.HostBudget, "observe", observe)

    def unexpected_launch(*args: object, **kwargs: object) -> None:
        pytest.fail("a gate without a memory grant was launched")

    runtime = replace(
        _heavy_runtime(molt_dev_gates, tmp_path, [gate], unexpected_launch),
        try_run=clock,
        report_phase=clock.arm("host").report,
        cancelled=clock.expired,
        cancel_reason=molt_dev_gates.CancelReason.PRECHECK_BUDGET,
    )
    with pytest.raises(molt_dev_gates.GateCancellation) as caught:
        molt_dev_gates.run_selected_gates([gate], runtime, [], host_limit=lambda: 1)
    assert caught.value.reason is molt_dev_gates.CancelReason.PRECHECK_BUDGET
    assert clock.ended() is TryPhase.WAITING
    assert not runtime.passed
    assert not list(state.rglob("*.ticket"))


def test_red_queue_retains_static_failure_when_host_admission_expires(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from dataclasses import replace
    from threading import Timer

    from molt import host_capacity

    light = SelectedGate(("static-check",), ())
    heavy = SelectedGate(("cargo", "check"), ("cargo",))
    state = host_capacity.host_work_dir(tmp_path)
    state.mkdir()
    lock = _try_acquire_file_lock(state / "landing.lock")
    assert lock is not None
    messages: list[str] = []
    monkeypatch.setattr(host_capacity, "_POLL_SECONDS", 0.01)

    def run(
        command: str | Sequence[str],
        _repo: Path,
        _environment: GateEnvironment,
        _cancelled: Callable[[], bool],
        _streams: tuple[Path, Path] | None = None,
    ) -> molt_dev_gates.GateOutcome:
        assert tuple(command) == light.command, "heavy gate ran without admission"
        return _gate_outcome(7, "", "static failure")

    runtime = replace(
        _heavy_runtime(molt_dev_gates, tmp_path, [light, heavy], run),
        admission_timeout=0.25,
        retry_failures=False,
        say=messages.append,
    )
    # Release the fixture lock even on an implementation with no deadline.
    release = Timer(3, _release_file_lock, args=(lock,))
    release.start()
    try:
        with pytest.raises(
            CandidateFailure, match="red landing host admission reached its"
        ) as caught:
            molt_dev_gates.run_selected_gates(
                [light, heavy], runtime, [], keep_going=True
            )
        assert caught.value.shown == ("static-check",)
        assert any(" waits for " in message for message in messages)
        assert not runtime.passed
        assert not list(state.rglob("*.ticket"))
    finally:
        release.cancel()
        release.join()
        _release_file_lock(lock)


@pytest.mark.parametrize(
    "field,value",
    [
        ("source_commit", "f" * 40),
        ("source_tree", "f" * 40),
        ("source_tree_state", "dirty"),
        ("request_sha256", "f" * 64),
        ("passed", []),
        ("seconds", []),
        ("toolchains", {}),
    ],
)
def test_remote_landing_admission_rejects_substituted_or_partial_success(field, value):
    from tools import trunk_landing

    gates = [
        SelectedGate(
            ("python", "-c", "print('with spaces')"),
            ("python",),
            collection_command=("python", "-V"),
        )
    ]
    request = {
        "commit": "1" * 40,
        "tree": "2" * 40,
        "gates": trunk_landing.gate_records(gates),
        "toolchains": ["python"],
    }
    assert trunk_landing.decode_gates(request["gates"]) == tuple(gates)
    receipt = {
        "schema": trunk_landing.SCHEMA,
        "source_commit": request["commit"],
        "source_tree": request["tree"],
        "source_tree_state": "clean",
        "request_sha256": trunk_landing.request_digest(request),
        "status": "success",
        "passed": [0],
        # The executor times the collection pass and then the gate.
        "seconds": [[0.5, "python -V"], [1.0, "gate"]],
        "toolchains": {"python": {"identity": "remote"}},
    }
    trunk_landing.admit_result(receipt, request, config=_gate_config())
    receipt[field] = value
    with pytest.raises(DriverError):
        trunk_landing.admit_result(receipt, request, config=_gate_config())


def test_farm_client_waits_for_holders_and_refuses_anything_else(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A host held by another run frees when that run ends, so the client
    waits, bounded; a refusal with no such end raises at once."""
    from tools import trunk_landing
    from tools.cross_run import FarmPurpose

    outcomes: list[tuple[str, dict] | Exception] = [
        trunk_landing.FarmHeld("held"),
        trunk_landing.FarmHeld("held"),
        ("molt-linux", {}),
    ]

    def place(*_args: object, **_options: object) -> tuple[str, dict]:
        outcome = outcomes.pop(0)
        if isinstance(outcome, Exception):
            raise outcome
        return outcome

    monkeypatch.setattr(trunk_landing, "place_run", place)
    config = GateConfig.parse('always = ["true"]', "placement", root=tmp_path)
    now = [0.0]
    slept: list[float] = []

    def sleep(seconds: float) -> None:
        slept.append(seconds)
        now[0] += seconds

    placed = trunk_landing.place_when_free(
        tmp_path,
        FarmPurpose.EXEC,
        [],
        config=config,
        clock=lambda: now[0],
        sleep=sleep,
    )
    assert placed == ("molt-linux", {})
    assert slept == [trunk_landing.FARM_HOLDER_POLL_SECONDS] * 2
    from tools.molt_dev_try_run import WORKER_SLOT_WAIT_S, TryRunClock

    trial = TryRunClock("trial", 60, clock=lambda: now[0], wait_seconds=3)
    limit = trunk_landing.RunLimit(arm=trial.arm("farm run"))
    outcomes[:] = [trunk_landing.FarmHeld("held")]
    with pytest.raises(trunk_landing.RemoteGateSuperseded):
        trunk_landing.place_when_free(
            tmp_path,
            FarmPurpose.EXEC,
            [],
            config=config,
            limit=limit,
            clock=lambda: now[0],
            sleep=sleep,
        )
    assert slept.pop() == 3
    # A stopped try cannot dispatch. Hard refusals still fail immediately.
    with pytest.raises(trunk_landing.RemoteGateSuperseded):
        trunk_landing.place_when_free(
            tmp_path, FarmPurpose.PRECHECK, [], config=config, limit=limit
        )
    outcomes[:] = [trunk_landing.FarmHeld("held")]
    with pytest.raises(trunk_landing.FarmHeld):
        trunk_landing.place_when_free(
            tmp_path, FarmPurpose.PRECHECK, [], config=config, sleep=sleep
        )
    outcomes[:] = [DriverError("no room")]
    with pytest.raises(DriverError, match="no room"):
        trunk_landing.place_when_free(
            tmp_path, FarmPurpose.EXEC, [], config=config, sleep=sleep
        )
    assert len(slept) == 2
    # Without a try's clock the wait has the same length and the holder's end.
    waited = now[0]
    outcomes[:] = [trunk_landing.FarmHeld("held")] * 400
    with pytest.raises(trunk_landing.FarmHeld):
        trunk_landing.place_when_free(
            tmp_path,
            FarmPurpose.EXEC,
            [],
            config=config,
            clock=lambda: now[0],
            sleep=sleep,
        )
    assert now[0] - waited == WORKER_SLOT_WAIT_S


def test_a_held_build_volume_ends_a_try_at_its_one_wait_bound(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The volume wait ended at 3,600 s as a refusal that no receipt held."""
    from molt.disk_capacity import BuildVolumeHeld
    from tools import linux_vm, trunk_landing
    from tools.molt_dev_try_run import WORKER_SLOT_WAIT_S, TryPhase, TryRunClock

    now = [0.0]
    trial = TryRunClock("trial", 5400, clock=lambda: now[0])

    # One lsof for each reported minute took 37 s; the bound needs none.
    monkeypatch.setattr(linux_vm, "lock_holders", str)

    def held() -> None:
        raise BuildVolumeHeld(7, tmp_path / "volume.lock")

    def sleep(seconds: float) -> None:
        now[0] += seconds

    with trial.arm("candidate farm run 1") as arm:
        with pytest.raises(trunk_landing.RemoteGateSuperseded):
            trunk_landing.wait_for_holder(
                held,
                purpose=trunk_landing.FarmPurpose.PRECHECK,
                limit=trunk_landing.RunLimit(arm=arm),
                clock=lambda: now[0],
                sleep=sleep,
            )
    assert now[0] == WORKER_SLOT_WAIT_S
    assert trial.ended() is TryPhase.WAITING
    record = trial.record()
    assert record is not None and record["ran_seconds"] == 0
    assert "volume.lock" in trial.limit_text()


def test_a_farm_share_goes_only_to_a_host_that_admits_it_whole(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """2026-12-18: run 2 put a share holding an x86_64-only portability gate
    on the aarch64 guest, which admitted it by OS. A host takes a share only
    when it admits every gate by full identity; a share no host admits whole
    is cut to what one host admits, and each gate left out holds no verdict."""
    from dataclasses import replace
    from tools import trunk_landing
    from tools.cross_run import (
        ExecutionIdentity,
        FarmPurpose,
        Host,
        HostOS,
        HostUnreachable,
        refuse_lost_connection,
    )
    from tools.molt_dev_policy import SelectedGate

    tools = tmp_path / "tools"
    tools.mkdir()
    host = (
        '[[host]]\nname = "{}"\nhostname = "h"\nuser = "u"\ntarget = '
        '"{}"\nos = "linux"\ngate_purposes = ["precheck"]\n'
    )
    (tools / "cross_hosts.toml").write_text(
        host.format("guest", "aarch64-unknown-linux-gnu")
        + host.format("gate", "x86_64-unknown-linux-gnu"),
        encoding="utf-8",
    )
    (tmp_path / ".python-version").write_text("3.12.16\n", encoding="utf-8")
    config = GateConfig.parse(
        """
always = ["true"]
[[matrix_cell]]
id = "x86-queue"
os = "linux"
arch = "x86_64"
python = "3.12"
profile = "portability"
[[matrix_cell]]
id = "arm-queue"
os = "linux"
arch = "aarch64"
python = "3.12"
profile = "portability"
""",
        "placement cells",
        root=tmp_path,
    )
    monkeypatch.delenv("PYTEST_CURRENT_TEST", raising=False)
    monkeypatch.delenv("MOLT_HOST_WORK_SLOT_HELD", raising=False)
    roomy = trunk_landing.FarmState(90 << 30, 32, 0, 64 << 30, 60 << 30, (), 0)
    tight = trunk_landing.FarmState(50 << 30, 8, 100, 32 << 30, 24 << 30, (), 0)
    # The guest would win on resources alone.
    states = {"guest": roomy, "gate": tight}
    monkeypatch.setattr(trunk_landing, "farm_state", lambda h: states[h.name])
    x86 = SelectedGate("pytest tests/x.py", ("python",), cells=("x86-queue",))
    arm = SelectedGate("pytest tests/a.py", ("python",), cells=("arm-queue",))
    anywhere = SelectedGate("pytest tests/u.py", ("python",))

    selected, report = trunk_landing.place_run(
        tmp_path, FarmPurpose.PRECHECK, [anywhere, x86], config=config
    )
    assert selected == "gate"
    assert "x86-queue" in report["candidates"]["guest"]["refused"]
    assert (
        trunk_landing.place_run(
            tmp_path, FarmPurpose.PRECHECK, [anywhere], config=config
        )[0]
        == "guest"
    )
    with pytest.raises(trunk_landing.DriverError, match="no reachable eligible"):
        trunk_landing.place_run(
            tmp_path, FarmPurpose.PRECHECK, [x86, arm], config=config
        )

    # 2026-12-25: the only x86_64 host left the network. Only two probes that
    # reach no machine make a host silent. SSH also exits 255 for a live host.
    def silent(
        *gates: SelectedGate, **faults: Exception | tuple[Exception, ...]
    ) -> tuple[str, ...]:
        left = {n: list(f) for n, f in faults.items() if isinstance(f, tuple)}

        def probe(h: Host) -> trunk_landing.FarmState:
            fault = left[h.name].pop(0) if left.get(h.name) else faults.get(h.name)
            if isinstance(fault, Exception):
                raise fault
            return states[h.name]

        with monkeypatch.context() as patch:
            patch.setattr(trunk_landing, "farm_state", probe)
            return trunk_landing.silent_hosts(
                tmp_path,
                FarmPurpose.PRECHECK,
                gates,
                config=config,
                sleep=lambda _: None,
            )

    def ssh_fault(stderr: str) -> Exception:
        with pytest.raises(HostUnreachable) as caught:
            refuse_lost_connection(
                "gate", subprocess.CompletedProcess(["ssh"], 255, "", stderr)
            )
        return caught.value

    gone = ssh_fault("ssh: Could not resolve hostname h: not known\r\n")
    assert silent(x86, gate=gone) == ("gate",)
    down = ssh_fault("ssh: connect to host h port 22: Operation timed out\r\n")
    assert silent(x86, gate=(gone, down)) == ("gate",)
    for alive in (
        "ssh: connect to host h port 22: Connection refused\r\n",
        "ssh: connect to host h port 22: Connection reset by peer\r\n",
        "ssh: connect to host h port 22: Can't assign requested address\r\n",
        "u@h: Permission denied (publickey).\r\n",
        "Host key verification failed.\r\n",
        "Connection timed out during banner exchange\r\n",
        "Read from remote host h: Connection reset by peer\r\n",
        "Wsl/Service/E_UNEXPECTED",
    ):
        assert silent(x86, gate=ssh_fault(alive)) == ()
    assert silent(x86) == ()
    assert silent(x86, gate=(gone,)) == ()
    assert silent(x86, gate=subprocess.TimeoutExpired("ssh", 1)) == ()
    assert silent(x86, gate=RuntimeError("the probe failed")) == ()
    assert silent(anywhere, gate=gone) == ()
    assert silent(x86, arm, gate=gone) == ()

    farm = trunk_landing.farm_platform(tmp_path, FarmPurpose.PRECHECK)
    assert farm == (
        ExecutionIdentity(HostOS.LINUX, "aarch64", "3.12"),
        ExecutionIdentity(HostOS.LINUX, "x86_64", "3.12"),
    )
    assert config.whole_share(farm, [x86, anywhere]) == ((x86, anywhere), ())
    # No host admits both cells: the share is what every executor admits,
    # and each cell-bound gate holds no verdict.
    assert config.whole_share(farm, [x86, arm, anywhere]) == ((anywhere,), (x86, arm))
    with pytest.raises(trunk_landing.DriverError, match="x86-queue"):
        trunk_landing.place_run(
            tmp_path, FarmPurpose.PRECHECK, [x86], config=config, replay_host="guest"
        )
    # A product that has won a slot but is still preparing its workspace
    # excludes a precheck before its first batch grant exists (landing 26).
    states["guest"] = replace(roomy, holders=(FarmPurpose.EXEC,))
    selected, report = trunk_landing.place_run(
        tmp_path, FarmPurpose.PRECHECK, [anywhere], config=config
    )
    assert selected == "gate"
    assert report["candidates"]["guest"]["wait_resources"]
    states["guest"] = roomy
    # Land38 waited outside the priority queue while products kept arriving.
    states["gate"] = replace(tight, busy_slots=(0,), holders=(FarmPurpose.EXEC,))
    selected, report = trunk_landing.place_when_free(
        tmp_path,
        FarmPurpose.PRECHECK,
        [x86],
        config=config,
        sleep=lambda _: pytest.fail("precheck must queue on the executor"),
    )
    assert selected == "gate"
    assert report["rank"] == 0
    assert report["candidates"]["gate"]["wait_target"]
    assert report["candidates"]["gate"]["wait_resources"]
    assert not report["candidates"]["gate"]["parallel_comparison"]
    assert "x86-queue" in report["candidates"]["guest"]["refused"]


def test_farm_placement_uses_live_resources_before_stable_ties(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from molt.host_capacity import Demand
    from tools import trunk_landing
    from tools.cross_run import ExecutionIdentity, FarmPurpose, HostOS
    from tools.molt_dev_policy import SelectedGate
    from dataclasses import replace

    tools = tmp_path / "tools"
    tools.mkdir()
    host = (
        '[[host]]\nname = "{}"\nhostname = "h"\nuser = "u"\ntarget = '
        '"x86_64-unknown-linux-gnu"\nos = "linux"\ngate_purposes = ["exec", "precheck", "landing"]\n'
    )
    (tools / "cross_hosts.toml").write_text(
        host.format("b") + host.format("a"), encoding="utf-8"
    )
    monkeypatch.delenv("PYTEST_CURRENT_TEST", raising=False)
    monkeypatch.delenv("MOLT_HOST_WORK_SLOT_HELD", raising=False)
    (tmp_path / ".python-version").write_text("3.12.16\n", encoding="utf-8")
    gate_host = (ExecutionIdentity(HostOS.LINUX, "x86_64", "3.12"),)
    assert trunk_landing.farm_platform(tmp_path, FarmPurpose.EXEC) == gate_host
    assert trunk_landing.farm_platform(tmp_path, FarmPurpose.LANDING) == gate_host
    assert trunk_landing.farm_platform(tmp_path, FarmPurpose.POSTSUBMIT) is None
    config = GateConfig.parse('always = ["true"]', "placement", root=tmp_path)
    room = trunk_landing.FarmState(50 << 30, 8, 100, 32 << 30, 24 << 30, (), 0)
    states = {"a": room, "b": room}
    monkeypatch.setattr(trunk_landing, "farm_state", lambda h: states[h.name])
    cargo = SelectedGate(("cargo", "check"), ("cargo",))
    python = SelectedGate(("python", "-V"), ("python",))

    def pick(gate: SelectedGate) -> str:
        return trunk_landing.place_run(
            tmp_path, FarmPurpose.EXEC, [gate], config=config
        )[0]

    # Only the publisher needs the integration lock.
    states["a"] = replace(room, integration_holder="farm landing busy")
    states["b"] = replace(room, busy_slots=(0,), holders=(FarmPurpose.EXEC,))
    for purpose, expected in ((FarmPurpose.PRECHECK, "a"), (FarmPurpose.LANDING, "b")):
        selected, report = trunk_landing.place_run(
            tmp_path, purpose, [python], config=config
        )
        assert selected == expected
        assert report["candidates"]["a"]["wait_integration"] == (expected == "b")
    assert pick(python) == "a"
    states["a"] = states["b"] = room
    assert pick(cargo) == "a"
    states["a"] = replace(room, busy_slots=(0,), queued=1)
    assert pick(cargo) == "b"
    # A freshly loaded candidate host must not lose its replay to an idle peer.
    selected, report = trunk_landing.place_when_free(
        tmp_path,
        FarmPurpose.PRECHECK,
        [cargo],
        config=config,
        replay_host="a",
        sleep=lambda _: pytest.fail("same-cell replay must queue on its host"),
    )
    assert selected == "a"
    assert report["candidates"]["a"]["wait_target"]
    with pytest.raises(trunk_landing.DriverError, match="replay host gone"):
        trunk_landing.place_run(
            tmp_path, FarmPurpose.PRECHECK, [cargo], config=config, replay_host="gone"
        )
    states["a"] = replace(room, load_milli=9000)
    assert (
        trunk_landing.place_run(
            tmp_path, FarmPurpose.PRECHECK, [cargo], config=config, replay_host="a"
        )[0]
        == "a"
    )
    states["a"] = replace(room, busy_slots=(0,), queued=1)
    assert pick(python) == "a"
    # b95c8829 cleared the floor on an idle slot, then a nested Cargo
    # check ran out of space. A queued host can absorb the same scratch.
    from molt.disk_capacity import minimum_headroom_bytes, scratch_budget_bytes

    floor = minimum_headroom_bytes({})
    scratch = scratch_budget_bytes({})
    # An occupied but viable peer must win over a launch that requires
    # hypothetical reclamation on the other guest.
    states["a"] = replace(room, free_bytes=floor - 1)
    states["b"] = replace(room, busy_slots=(0,), holders=(FarmPurpose.POSTSUBMIT,))
    with pytest.raises(trunk_landing.FarmHeld):
        pick(cargo)
    assert pick(python) == "a"
    states["b"] = states["a"]
    with pytest.raises(
        trunk_landing.DriverError, match="guest below build floor"
    ) as exc:
        pick(cargo)
    assert not isinstance(exc.value, trunk_landing.FarmHeld)
    states["b"] = replace(room, free_bytes=floor)
    assert pick(cargo) == "b"
    states["a"] = replace(room, free_bytes=floor + scratch - 1)
    states["b"] = replace(room, busy_slots=(0,), queued=1)
    assert pick(cargo) == "b"
    assert pick(python) == "a"
    states["a"] = replace(room, free_bytes=floor + scratch + (20 << 30))
    assert pick(cargo) == "a"
    states["b"] = room
    states["a"] = replace(room, free_bytes=10 << 30)
    assert pick(cargo) == "b"
    assert pick(python) == "a"
    states["a"] = replace(room, available_bytes=1 << 30)
    assert pick(python) == "b"
    # Live leases have committed the capacity even before their peak.
    from molt.host_capacity import Lease

    states["a"] = replace(room, leases=(Lease(room.cpus, 1 << 30, None),))
    assert pick(python) == "b"
    states["a"] = replace(room, leases=(Lease(1, 25 << 30, None),))
    assert pick(cargo) == "b"
    assert pick(python) == "b"
    # Both requests fit either host, but the larger one consumes a much
    # higher share on the CPU-rich host. The light one still benefits there.
    states["a"] = replace(room, cpus=24, memory_bytes=24 << 30)
    states["b"] = replace(
        room, cpus=12, memory_bytes=48 << 30, available_bytes=48 << 30
    )
    assert pick(cargo) == "b"
    assert pick(python) == "a"
    states["b"] = room
    # For exec placement, an older controller can still
    # own the service lock or an unlabelled slot on either host.
    states["a"] = replace(room, busy_slots=(0,), holders=(None,))
    assert pick(python) == "b"
    states["a"] = replace(room, busy_slots=(0,), holders=(FarmPurpose.EXEC,))
    assert pick(python) == "a"
    # A free slot beside a landing must not be charged a second build.
    states["b"] = replace(room, holders=(None,), busy_slots=(0,))
    for holder in (FarmPurpose.LANDING, FarmPurpose.PRECHECK):
        states["a"] = replace(
            room, free_bytes=floor + scratch, busy_slots=(0,), holders=(holder,)
        )
        assert pick(cargo) == "a"
        assert pick(python) == "a"
    states["b"] = room
    states["a"] = replace(room, holders=(FarmPurpose.POSTSUBMIT,))
    assert pick(python) == "b"
    states["a"] = replace(room, busy_slots=(0,), holders=(FarmPurpose.POSTSUBMIT,))
    assert pick(python) == "b"
    states["a"] = room
    assert pick(python) == "a"
    # A 42 GB observation on a shared disk blocked post-submit even
    # with a free slot and 85 GB available on 2026-12-14.
    host = replace(
        trunk_landing._pinned_hosts(tools / "cross_hosts.toml")[0], max_workers=2
    )
    score = trunk_landing.placement_score(
        host,
        replace(room, free_bytes=85_596_336_128, busy_slots=(0,)),
        numbered=True,
        purpose=trunk_landing.FarmPurpose.EXEC,
        floor=floor,
        scratch=scratch,
        memory=0,
        cpus=1,
        comparison=False,
        widest=Demand(1, 1),
    )
    assert score[4] == 0


def test_a_comparison_waits_for_the_host_that_can_hold_both_arms(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Landing 201, 2026-12-30: two worker leases held the 101 GB guest, so the
    idle 25 GB guest took a try whose two arms it can never overlap."""
    from molt.host_capacity import Lease
    from tools import trunk_landing
    from tools.cross_run import FarmPurpose
    from tools.molt_dev_policy import SelectedGate

    tools = tmp_path / "tools"
    tools.mkdir()
    host = (
        '[[host]]\nname = "{}"\nhostname = "h"\nuser = "u"\ntarget = '
        '"x86_64-unknown-linux-gnu"\nos = "linux"\nmax_workers = {}\n'
        'gate_purposes = ["precheck"]\n'
    )
    (tools / "cross_hosts.toml").write_text(
        host.format("small", 2) + host.format("large", 4), encoding="utf-8"
    )
    (tmp_path / ".python-version").write_text("3.12.16\n", encoding="utf-8")
    monkeypatch.delenv("PYTEST_CURRENT_TEST", raising=False)
    monkeypatch.delenv("MOLT_HOST_WORK_SLOT_HELD", raising=False)
    config = GateConfig.parse('always = ["true"]', "placement", root=tmp_path)
    held = (Lease(4, 8 << 30, None), Lease(6, 8 << 30, None))
    states = {
        "small": trunk_landing.FarmState(
            80_374_284_288, 24, 460, 25_198_288_896, 24_280_387_584, (), 0
        ),
        "large": trunk_landing.FarmState(
            73_520_185_344,
            12,
            4750,
            101_035_671_552,
            78_756_839_424,
            (),
            0,
            leases=held,
        ),
    }
    monkeypatch.setattr(trunk_landing, "farm_state", lambda h: states[h.name])

    def pick(gigabytes: float, *, comparison: bool) -> tuple[str, dict]:
        gate = SelectedGate(
            f"python -m pytest -q -n auto --molt-worker-memory-gb={gigabytes} "
            "tests/test_frontend_diagnostics.py",
            ("python",),
        )
        return trunk_landing.place_when_free(
            tmp_path,
            FarmPurpose.PRECHECK,
            [gate],
            config=config,
            comparison=comparison,
            sleep=lambda _: pytest.fail("a try queues on its executor"),
        )

    selected, report = pick(18.0, comparison=True)
    assert selected == "large"
    assert report["candidates"]["small"]["serial_comparison"]
    assert report["candidates"]["large"]["wait_resources"]
    # Both arms of a tool-only try fit the small host, and one arm needs no pair.
    assert pick(0.5, comparison=True)[0] == "small"
    assert pick(18.0, comparison=False)[0] == "small"


def test_a_lima_host_routes_through_lima_ssh_config(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A Lima host has no hostname: its route must come from Lima's config,
    never from a ``None@None`` destination."""
    from tools import cross_run

    monkeypatch.setenv("LIMA_HOME", str(tmp_path / "lima"))
    inventory = tmp_path / "cross_hosts.toml"
    lima = '[[host]]\nname = "vm"\ntarget = "aarch64-unknown-linux-gnu"\n'
    inventory.write_text(lima + 'lima_vm = "molt-linux"\n', encoding="utf-8")
    (host,) = cross_run.parse_inventory(inventory)
    argv = ["ssh", *cross_run.ssh_options(host), host.ssh_destination]
    assert argv[-3:] == [
        "-F",
        str(tmp_path / "lima" / "molt-linux" / "ssh.config"),
        "lima-molt-linux",
    ]
    for extra in ('lima_vm = ""', 'lima_vm = "../x"', 'lima_vm = "a/b"'):
        inventory.write_text(lima + extra + "\n", encoding="utf-8")
        with pytest.raises(ValueError, match="one Lima instance name"):
            cross_run.parse_inventory(inventory)
    inventory.write_text(
        lima + 'lima_vm = "molt-linux"\ntransport = "docker"\ncontainer = "c"\n',
        encoding="utf-8",
    )
    with pytest.raises(ValueError, match="one Lima instance name"):
        cross_run.parse_inventory(inventory)
    inventory.write_text(
        lima + 'lima_vm = "molt-linux"\nuser = "u"\n', encoding="utf-8"
    )
    with pytest.raises(ValueError, match="drop hostname, user"):
        cross_run.parse_inventory(inventory)


def test_a_keep_going_remote_failure_is_admitted_with_its_passed_subset() -> None:
    """Postsubmit asks the farm to keep going: a failing receipt is admitted
    (its logs carry the failures), while a landing's failing receipt stays a
    candidate failure and a receipt naming unsent gates is refused."""
    from tools import trunk_landing
    from tools.molt_dev_policy import GateConfig

    config = GateConfig.load(REPO_ROOT / "tools" / "proof_plan.toml")
    gates = [SelectedGate("echo a", ("python",)), SelectedGate("echo b", ("python",))]

    def receipt_for(request: dict, **changes: object) -> dict:
        return {
            "schema": trunk_landing.SCHEMA,
            "source_commit": request["commit"],
            "source_tree": request["tree"],
            "source_tree_state": "clean",
            "request_sha256": trunk_landing.request_digest(request),
            "status": "failure",
            "error": "gate 2 failed",
            "passed": [0],
            "seconds": [1.0, 2.0],
            "toolchains": {name: {} for name in request["toolchains"]},
            **changes,
        }

    postsubmit = trunk_landing.landing_request(
        "a" * 40,
        "b" * 40,
        gates,
        config=config,
        keep_going=True,
        purpose=trunk_landing.FarmPurpose.POSTSUBMIT,
    )
    trunk_landing.admit_result(
        receipt_for(postsubmit), postsubmit, config=_gate_config()
    )
    with pytest.raises(DriverError, match="not sent"):
        trunk_landing.admit_result(
            receipt_for(postsubmit, passed=[0, 5]), postsubmit, config=_gate_config()
        )
    landing = trunk_landing.landing_request(
        "a" * 40,
        "b" * 40,
        gates,
        config=config,
        keep_going=False,
        purpose=trunk_landing.FarmPurpose.LANDING,
    )
    with pytest.raises(CandidateFailure):
        trunk_landing.admit_result(receipt_for(landing), landing, config=_gate_config())


def test_a_deferred_gate_is_not_a_failure_on_a_red_main(tmp_path: Path) -> None:
    """A gate deferred to a cell no executor admits names its cell in the
    receipt and the report. It is no failure, and it is no pass either: it
    holds no verdict, so the run is undecided (2026-12-18 review, finding 1)."""
    from dataclasses import replace

    from tools.molt_dev_land_fast import _receipt_for
    from tools.molt_dev_policy import (
        Deferred,
        PrecheckBudget,
        Prerequisite,
        PrerequisiteKind,
    )
    from tools.molt_dev_gates import GateVerdict
    from tools.molt_dev_precheck import GateRun, PrecheckResult, keep_going_report
    from tools.molt_dev_try_run import TryRunClock
    from tools.proof_plan import CellId

    ran = SelectedGate("echo ran", ("python",))
    deferred = Deferred(
        SelectedGate("echo far", ("sdk",)),
        (Prerequisite(PrerequisiteKind.EXECUTION_CELL, "far-cell"),),
        CellId("far-cell"),
    )
    result = PrecheckResult(
        (ran,),
        None,
        PrecheckBudget(60.0),
        (GateRun("static", tmp_path, (ran,)),),
        clock=TryRunClock("try", 60.0),
        deferred=(deferred,),
        toolchain_root=tmp_path,
    )
    assert result.verdict is GateVerdict.REFUSED
    table, failed = keep_going_report(result)
    assert not failed
    assert "deferred | - | - | far-cell: echo far" in table

    def receipt(result: PrecheckResult) -> dict:
        return _receipt_for(
            result,
            base="b" * 40,
            tree="a" * 40,
            head="c" * 40,
            controller=None,
            started_at="t",
        )

    with pytest.raises(DriverError, match="unplaced"):
        receipt(result)
    # Silence of every host of the cell is the one deferral a landing may
    # carry, and the receipt names it. It excuses no other deferral.
    unanswered = replace(
        deferred, missing=(Prerequisite(PrerequisiteKind.EXECUTION_HOST, "far"),)
    )
    named = replace(result, deferred=(unanswered,))
    assert named.verdict is GateVerdict.PASSED
    assert receipt(named)["deferred"] == [
        "deferred: far-cell: echo far (unproven: no answer from far)"
    ]
    mixed = replace(result, deferred=(unanswered, deferred))
    assert mixed.verdict is GateVerdict.REFUSED
    with pytest.raises(DriverError, match="unplaced"):
        receipt(mixed)


def test_a_receipt_may_defer_gates_whose_toolchains_the_host_refused() -> None:
    """Capability routing: the farm admits each toolchain on its own and
    defers the gates whose closures it cannot admit; the receipt names them,
    and a passed gate can never also be deferred."""
    from tools import trunk_landing
    from tools.molt_dev_policy import GateConfig

    config = GateConfig.load(REPO_ROOT / "tools" / "proof_plan.toml")
    gates = [
        SelectedGate("echo python", ("python",)),
        SelectedGate("echo sdk", ("python", "llvm-sdk")),
    ]
    request = trunk_landing.landing_request(
        "a" * 40,
        "b" * 40,
        gates,
        config=config,
        keep_going=False,
        purpose=trunk_landing.FarmPurpose.LANDING,
    )
    refused = set(config.admitted_toolchain_names([gates[1]])) - set(
        config.admitted_toolchain_names([gates[0]])
    )
    assert "llvm-sdk" in refused
    receipt = {
        "schema": trunk_landing.SCHEMA,
        "source_commit": request["commit"],
        "source_tree": request["tree"],
        "source_tree_state": "clean",
        "request_sha256": trunk_landing.request_digest(request),
        "status": "success",
        "passed": [0],
        "deferred": [1],
        "seconds": [1.0],
        "toolchains": {
            name: {} for name in request["toolchains"] if name not in refused
        },
        "refused_toolchains": {name: "missing AArch64" for name in refused},
    }
    trunk_landing.admit_result(receipt, request, config=_gate_config())
    with pytest.raises(DriverError, match="names gates it was not sent"):
        trunk_landing.admit_result(
            {**receipt, "passed": [0, 1]}, request, config=_gate_config()
        )
    with pytest.raises(DriverError, match="omits selected gates"):
        trunk_landing.admit_result(
            {**receipt, "deferred": []}, request, config=_gate_config()
        )


def test_a_receipt_that_defers_every_gate_is_admitted() -> None:
    """A host that refuses one toolchain of a gate's closure defers that gate
    and fingerprints nothing for it (molt-gate without binaryen, 2026-11-30):
    the receipt names only the ran gates' closure, so admission compares it
    with that closure, not the whole request's, and a deferral is reported,
    not refused. A deferral the refusal does not explain is still refused."""
    from tools import trunk_landing

    config = _gate_config()
    gate = SelectedGate("echo wasm", ("python", "cargo", "wasm-opt"))
    request = trunk_landing.landing_request(
        "a" * 40,
        "b" * 40,
        [gate],
        config=config,
        keep_going=False,
        purpose=trunk_landing.FarmPurpose.LANDING,
    )
    assert {"git", "cargo", "wasm-opt"} <= set(request["toolchains"])
    receipt = {
        "schema": trunk_landing.SCHEMA,
        "source_commit": request["commit"],
        "source_tree": request["tree"],
        "source_tree_state": "clean",
        "request_sha256": trunk_landing.request_digest(request),
        "status": "success",
        "passed": [],
        "deferred": [0],
        "seconds": [],
        "toolchains": {},
        "refused_toolchains": {"wasm-opt": "binaryen is not provisioned"},
    }
    trunk_landing.admit_result(receipt, request, config=config)
    with pytest.raises(DriverError, match="omits admitted toolchains"):
        trunk_landing.admit_result(
            {**receipt, "toolchains": {"git": {}}}, request, config=config
        )
    with pytest.raises(DriverError, match="other than the refused ones"):
        trunk_landing.admit_result(
            {**receipt, "refused_toolchains": {}}, request, config=config
        )
    with pytest.raises(DriverError, match="refuses toolchains it was not sent"):
        trunk_landing.admit_result(
            {**receipt, "refused_toolchains": {"node": "absent"}},
            request,
            config=config,
        )


def test_the_executor_defers_gates_the_host_refused(tmp_path: Path) -> None:
    from tools import trunk_landing

    output = tmp_path / "landing"
    output.mkdir()
    (tmp_path / "provision.json").write_text(
        json.dumps({"admission": {"refused": {"llvm-sdk": "missing AArch64"}}}),
        encoding="utf-8",
    )
    assert trunk_landing._refused_toolchains(output) == frozenset({"llvm-sdk"})
    assert trunk_landing.refused_reasons(output) == {"llvm-sdk": "missing AArch64"}
    (tmp_path / "provision.json").unlink()
    assert trunk_landing._refused_toolchains(output) == frozenset()


def test_remote_landing_transport_failure_is_infrastructure(drv, tmp_path, monkeypatch):
    from tools import trunk_landing, trunk_loop

    monkeypatch.setattr(trunk_landing, "place_run", lambda *_, **__: ("molt-gate", {}))
    monkeypatch.setattr(trunk_loop, "checked", lambda *_a, **_k: "2" * 40)

    def failed(*_a, **_k):
        raise RuntimeError("SSH unavailable")

    monkeypatch.setattr(trunk_loop, "start", failed)
    with pytest.raises(
        DriverError, match="infrastructure failed.*SSH unavailable"
    ) as error:
        trunk_landing.run_remote(
            tmp_path,
            "1" * 40,
            [],
            config=GateConfig.load(REPO_ROOT / "tools" / "proof_plan.toml"),
            purpose=trunk_landing.FarmPurpose.LANDING,
        )
    assert not isinstance(error.value, CandidateFailure)

    # A collector can disconnect while its detached worker is still running.
    record = tmp_path / "run.json"
    record.write_text(json.dumps({"state": "launched"}), encoding="utf-8")
    monkeypatch.setattr(trunk_loop, "start", lambda *_a, **_k: record)
    monkeypatch.setattr(trunk_loop, "collect", failed)
    monkeypatch.setattr(
        trunk_loop,
        "cancel",
        lambda *_a, **_k: pytest.fail("transport failure cancelled the farm run"),
    )
    with pytest.raises(DriverError, match="SSH unavailable"):
        trunk_landing.run_remote(
            tmp_path,
            "1" * 40,
            [],
            config=GateConfig.load(REPO_ROOT / "tools" / "proof_plan.toml"),
            purpose=trunk_landing.FarmPurpose.LANDING,
        )
    assert json.loads(record.read_text(encoding="utf-8"))["state"] == "launched"


@pytest.mark.parametrize("farm_failure", [False, True])
def test_integrate_remote_gate_opt_in_keeps_mac_publication_boundary(
    drv, origin_and_clone, monkeypatch, farm_failure
):
    from tools import trunk_landing

    _, work = origin_and_clone
    commit = _commit_integration_policy(work, ["echo selected-on-mac"])
    upstream = _git(work, "rev-parse", "origin/main").stdout.strip()
    monkeypatch.setattr(trunk_landing, "farm_platform", lambda *_: _X86_LINUX_FARM)
    # The fake farm admits at once (molt_dev_precheck._farm_wait).
    monkeypatch.setattr(
        trunk_landing, "place_run", lambda *_, **__: ("f", {"candidates": {"f": {}}})
    )
    seen = []

    def remote(
        repo: Path,
        selected: str,
        gates: Sequence[SelectedGate],
        *,
        config: GateConfig,
        purpose: trunk_landing.FarmPurpose,
    ) -> trunk_landing.RemoteRun:
        assert repo == work and selected == commit
        assert [gate.command for gate in gates] == ["echo selected-on-mac"]
        seen.append(purpose)
        if farm_failure:
            raise DriverError("farm unavailable")
        return trunk_landing.RemoteRun([(1.0, "echo selected-on-mac")], work, None)

    monkeypatch.setattr(trunk_landing, "run_remote", remote)
    monkeypatch.setattr(
        drv,
        "run_selected_gates",
        lambda *_a, **_k: pytest.fail("local gate ran despite remote opt-in"),
    )
    if farm_failure:
        with pytest.raises(DriverError, match="farm unavailable"):
            drv.cmd_integrate(_integrate_ns(drv, repo=str(work)))
        expected = upstream
    else:
        assert drv.cmd_integrate(_integrate_ns(drv, repo=str(work))) == EXIT_OK
        expected = commit
    assert seen == [trunk_landing.FarmPurpose.LANDING]
    assert (
        _git(work, "ls-remote", "origin", "refs/heads/main").stdout.split()[0]
        == expected
    )


@pytest.mark.parametrize("remote", ["origin", "publication"])
@pytest.mark.parametrize("attributed", [False, True], ids=["clean", "rejected"])
def test_integrate_binds_the_fetched_upstream_for_every_change_gate(
    drv, origin_and_clone, remote, attributed, capfd, borrowed_gate_python
):
    """Real gates consume one full SHA despite unrelated and moving refs."""
    origin, work = origin_and_clone
    if remote != "origin":
        publication = origin.with_name("publication.git")
        shutil.copytree(origin, publication)
        _git(work, "remote", "add", remote, str(publication))
    expected = _git(work, "rev-parse", "origin/main").stdout.strip()
    message = "changed human Rust source"
    if attributed:
        message += "\n\nCo-Authored-By: Claude <noreply@anthropic.com>"
    feature = _commit_file(work, "feature.rs", "fn feature() {}\n", message)
    upstream = "{integration_upstream_commit}"
    # Always gates run concurrently, so each gate moves the selected tracking
    # ref itself after fetch. A ref spelling passed instead of the captured
    # commit would silently select no changes. The two gates update one ref at
    # once: core.filesRefLockTimeout makes Git wait for the other's ref lock
    # instead of failing with "cannot lock ref" (exit 128).
    imports = (
        "import sys, subprocess; from pathlib import Path; "
        f"sys.path[:0] = [{str(REPO_ROOT)!r}, {str(REPO_ROOT / 'src')!r}]; "
        "subprocess.run(['git', '-c', 'core.filesRefLockTimeout=60000', "
        f"'update-ref', 'refs/remotes/{remote}/main', 'HEAD'], check=True); "
    )
    selection_gate = (
        _integration_python(
            imports
            + "from tools import cargo_reach as reach, check_rustfmt as rustfmt; "
            + "reach.ROOT = rustfmt.ROOT = Path.cwd(); "
            + "assert reach.changed_paths('origin/main') == (); "
            + "assert rustfmt._changed_rust_paths('origin/main') == (); "
            + "assert set(reach.changed_paths(sys.argv[1])) == {'feature.rs', 'tools/proof_plan.toml'}; "
            + "assert rustfmt._changed_rust_paths(sys.argv[1]) == (Path('feature.rs'),); "
            + f"assert sys.argv[1] == {expected!r}; "
            + "print('selected-upstream-path' + '-gates-passed', flush=True)"
        )
        + f" {upstream}"
    )
    attribution_gate = (
        _integration_python(
            imports
            + "from tools import check_commit_attribution as attribution; "
            + "assert attribution.check_revisions(['origin/main..HEAD'], cwd=Path.cwd()) == []; "
            # This fixture proves both consumers. Wait for the scheduler's
            # closed, successful selection outcome before attribution may fail.
            + "import json, time\n"
            + "head = subprocess.check_output(['git', 'rev-parse', 'HEAD'], text=True).strip()\n"
            + "from molt.dx import storage_path\n"
            + "receipt = storage_path(Path.cwd(), 'integration-receipts') / (head + '.gates.json')\n"
            + "while True:\n"
            + "    rows = json.loads(receipt.read_text(encoding='utf-8'))['commands']\n"
            + "    if any(r['id'] == 'local.always.1' and r['status'] == 'success' for r in rows): break\n"
            + "    time.sleep(0.01)\n"
            + "raise SystemExit(attribution.main(['--range', sys.argv[1]]))"
        )
        + f" {upstream}..HEAD"
    )
    selected = _commit_integration_policy(work, [selection_gate, attribution_gate])
    if remote != "origin":
        # The source-sync remote may already contain this exact checkout.
        # Only the explicitly selected publication remote defines new changes.
        _git(origin, "fetch", "-q", str(work), "HEAD:refs/heads/main")
        _git(work, "fetch", "-q", "origin", "main:refs/remotes/origin/main")
    ns = _integrate_ns(
        drv, repo=str(work), remote=remote, expected_upstream=expected, no_push=True
    )
    if attributed:
        with pytest.raises(DriverError, match=r"gate failed \(exit 1\)"):
            drv.cmd_integrate(ns)
    else:
        assert drv.cmd_integrate(ns) == EXIT_OK
    output = capfd.readouterr()
    assert kept_gate_stdout(output.out)[0] == "selected-upstream-path-gates-passed\n"
    if attributed:
        assert feature[:12] in output.err
    assert _git(work, "rev-parse", f"{remote}/main").stdout.strip() == selected
    assert _git(work, "rev-parse", "HEAD").stdout.strip() == selected


def test_integrate_rejects_unknown_gate_binding_before_admission_or_spawn(
    drv, origin_and_clone, monkeypatch
):
    _, work = origin_and_clone
    _commit_integration_policy(work, ["echo {integration_upstream_ref}"])
    monkeypatch.setattr(
        GateConfig,
        "prepare",
        lambda *args, **kwargs: pytest.fail("invalid policy admitted"),
    )
    monkeypatch.setattr(
        drv,
        "run_captured_gate",
        _captured_gate(lambda *args: pytest.fail("invalid gate ran")),
    )
    with pytest.raises(DriverError, match="unknown local gate placeholder"):
        drv.cmd_integrate(_integrate_ns(drv, repo=str(work), no_push=True))


@pytest.mark.parametrize("detached", [False, True])
@pytest.mark.parametrize("kind", ["tracked", "staged", "untracked"])
def test_integration_source_observation_is_fresh_and_uses_one_status(
    drv, tmp_path, monkeypatch, detached, kind
):
    work = tmp_path / "source"
    _init_repo(work)
    commit = _commit_file(work, "tracked.txt", "original\n", "source")
    if detached:
        _git(work, "checkout", "--detach", "-q", commit)
    _git(work, "config", "status.showUntrackedFiles", "no")
    _git(work, "config", "diff.ignoreSubmodules", "all")
    commands = _record_driver_git_commands(drv, monkeypatch)
    git = drv.Git(work)
    clean = git.checkout_observation()
    assert clean.head == commit
    assert clean.dirty_records == ()
    expected = [
        "--no-optional-locks",
        "status",
        "--porcelain=v2",
        "-z",
        "--untracked-files=all",
        "--ignore-submodules=none",
        "--branch",
        "--no-ahead-behind",
    ]
    assert commands == [expected]

    path = work / ("untracked.txt" if kind == "untracked" else "tracked.txt")
    path.write_text("changed\n", encoding="utf-8")
    if kind == "staged":
        _git(work, "add", "--", path.name)
    with pytest.raises(DriverError, match="clean selected source"):
        drv._assert_integration_source(git, commit)
    assert commands == [expected, expected]
    assert clean.dirty_records == ()  # A prior observation never changes or refreshes.


@pytest.mark.parametrize(
    "original",
    [
        "# branch.oid " + "b" * 40,
        "# branch.head phantom",
        pytest.param(
            "line\nbreak\tname",
            marks=pytest.mark.host("non_windows", "POSIX filename controls"),
        ),
    ],
)
def test_integration_source_observation_keeps_rename_paths_opaque(
    drv, tmp_path, original
):
    work = tmp_path / "rename"
    _init_repo(work)
    commit = _commit_file(work, original, "rename contents\n", "source")
    _git(work, "config", "status.renames", "true")
    _git(work, "mv", "--", original, "renamed target")
    git = drv.Git(work)
    observed = git.checkout_observation()
    assert observed.head == commit
    assert len(observed.dirty_records) == 2
    assert observed.dirty_records[0].startswith("2 R.")
    assert observed.dirty_records[0].endswith(" renamed target")
    assert observed.dirty_records[1] == original
    with pytest.raises(DriverError, match="clean selected source"):
        drv._assert_integration_source(git, commit)


def test_integration_source_observation_reports_head_drift_before_dirt(
    drv, tmp_path, monkeypatch
):
    work = tmp_path / "head"
    _init_repo(work)
    before = _commit_file(work, "tracked.txt", "original\n", "source")
    _commit_file(work, "tracked.txt", "committed change\n", "new source")
    (work / "untracked.txt").write_text("dirty\n", encoding="utf-8")
    commands = _record_driver_git_commands(drv, monkeypatch)
    with pytest.raises(DriverError, match="source HEAD changed"):
        drv._assert_integration_source(drv.Git(work), before)
    assert len(commands) == 1
    assert "status" in commands[0]


@pytest.mark.parametrize(
    "output",
    [
        "",
        "# branch.oid " + "a" * 40,
        "# branch.head main\0",
        "# branch.oid (initial)\0",
        "# branch.oid short\0",
        "# branch.oid " + "A" * 40 + "\0",
        "# branch.oid " + "a" * 40 + " \0",
        "# branch.oid\0",
        "# branch.oid " + "a" * 40 + "\0# branch.oid " + "a" * 40 + "\0",
        "? dirty\0# branch.oid " + "a" * 40 + "\0",
    ],
)
def test_integration_source_observation_refuses_invalid_head_headers(
    drv, tmp_path, monkeypatch, output
):
    calls = []

    def status(self, args, **kwargs):
        calls.append(args)
        return subprocess.CompletedProcess(args, 0, output, "")

    monkeypatch.setattr(drv.Git, "_run", status)
    with pytest.raises(DriverError, match="integration source"):
        drv.Git(tmp_path).checkout_observation()
    assert len(calls) == 1


@pytest.mark.parametrize("oid_length", [40, 64])
def test_integration_source_observation_ignores_unknown_headers(
    drv, tmp_path, monkeypatch, oid_length
):
    head = "a" * oid_length
    output = (
        f"# future.extension arbitrary value\0# branch.head main\0# branch.oid {head}\0"
    )
    monkeypatch.setattr(
        drv.Git,
        "_run",
        lambda self, args, **kwargs: subprocess.CompletedProcess(args, 0, output, ""),
    )
    observed = drv.Git(tmp_path).checkout_observation()
    assert observed.head == head
    assert observed.dirty_records == ()


@pytest.mark.parametrize("kind", ["tracked", "staged", "untracked", "policy"])
def test_integrate_refuses_dirty_selected_source(drv, origin_and_clone, kind):
    _, work = origin_and_clone
    _commit_file(work, "feature.py", "value = 1\n", "feature")
    original = _git(work, "rev-parse", "origin/main").stdout.strip()
    path = (
        work
        / {
            "tracked": "feature.py",
            "staged": "feature.py",
            "untracked": "injected.py",
            "policy": "tools/proof_plan.toml",
        }[kind]
    )
    path.write_text(
        "always = []\n" if kind == "policy" else "uncommitted\n", encoding="utf-8"
    )
    if kind == "staged":
        _git(work, "add", path.name)
    _git(work, "config", "status.showUntrackedFiles", "no")
    with pytest.raises(DriverError, match="clean selected source"):
        drv.cmd_integrate(_integrate_ns(drv, repo=str(work)))
    assert path.read_text(encoding="utf-8").startswith(
        "always" if kind == "policy" else "uncommitted"
    )
    assert (
        _git(work, "ls-remote", "origin", "refs/heads/main").stdout.split()[0]
        == original
    )


@pytest.mark.host("non_windows", "POSIX shell quoting for adversarial gate")
@pytest.mark.parametrize("mutation", ["source", "head", "policy"])
def test_integrate_refuses_gate_source_or_head_drift(
    drv, origin_and_clone, mutation, borrowed_gate_python
):
    _, work = origin_and_clone
    if mutation == "head":
        command = "git -c user.name=Test -c user.email=test@example.test commit --allow-empty -qm changed"
    else:
        path = "README.md" if mutation == "source" else "tools/proof_plan.toml"
        command = _integration_python(
            f"from pathlib import Path; Path({path!r}).write_text('changed')"
        )
    _commit_integration_policy(work, [command])
    original = _git(work, "rev-parse", "origin/main").stdout.strip()
    with pytest.raises(DriverError, match="HEAD changed|clean selected source"):
        drv.cmd_integrate(_integrate_ns(drv, repo=str(work)))
    assert (
        _git(work, "ls-remote", "origin", "refs/heads/main").stdout.split()[0]
        == original
    )


@pytest.mark.host("non_windows", "POSIX shell quoting for adversarial gate")
def test_integrate_block_refuses_a_gate_that_dirties_the_source(
    drv, origin_and_clone, monkeypatch, borrowed_gate_python
):
    _, work = origin_and_clone
    dirty = _integration_python(
        "from pathlib import Path; Path('README.md').write_text('changed')"
    )
    _commit_integration_policy(work, [dirty, "echo clean"])
    monkeypatch.setattr(drv, "concurrent_gate_limit", lambda: 2)
    original = _git(work, "rev-parse", "origin/main").stdout.strip()
    with pytest.raises(DriverError, match="clean selected source") as exc:
        drv.cmd_integrate(_integrate_ns(drv, repo=str(work)))
    # A dirtied source has no single culprit; the queue must not bisect on it.
    assert not isinstance(exc.value, CandidateFailure)
    assert (
        _git(work, "ls-remote", "origin", "refs/heads/main").stdout.split()[0]
        == original
    )


def test_integrate_uses_original_policy_despite_replace_ref(drv, origin_and_clone):
    _, work = origin_and_clone
    failing = _commit_integration_policy(work, ["exit 19"])
    passing = _commit_integration_policy(work, ["echo replacement-must-not-run"])
    _git(work, "checkout", "--detach", failing)
    _git(work, "replace", failing, passing)
    with pytest.raises(DriverError, match="gate failed.*19"):
        drv.cmd_integrate(_integrate_ns(drv, repo=str(work)))
    # The replacement ref remains operator-owned; admission does not delete it.
    assert _git(work, "replace", "-l").stdout.strip() == failing


@pytest.mark.host("non_windows", "executable POSIX Git hook")
def test_integrate_preserves_foreign_hook_and_both_rejection_streams(
    drv, origin_and_clone, capsys
):
    _, work = origin_and_clone
    _commit_file(work, "feature.py", "value = 1\n", "feature")
    hook = work / ".git/hooks/pre-push"
    content = b"#!/bin/sh\necho foreign-stdout\necho foreign-stderr >&2\nexit 1\n"
    hook.write_bytes(content)
    hook.chmod(0o755)
    original = _git(work, "rev-parse", "origin/main").stdout.strip()
    with pytest.raises(DriverError, match="PUSH NOT CONFIRMED"):
        drv.cmd_integrate(_integrate_ns(drv, repo=str(work)))
    captured = capsys.readouterr()
    output = captured.out + captured.err
    assert "foreign-stdout" in output and "foreign-stderr" in output
    assert hook.read_bytes() == content and hook.stat().st_mode & 0o111
    assert (
        _git(work, "ls-remote", "origin", "refs/heads/main").stdout.split()[0]
        == original
    )


def test_integrate_claim_refuses_advanced_upstream_without_rebase(
    drv, origin_and_clone
):
    origin, work = origin_and_clone
    checked = _git(work, "rev-parse", "origin/main").stdout.strip()
    local = _commit_file(work, "claim.txt", "mine\n", "my claim")
    other = work.parent / "competing"
    _git(work.parent, "clone", "-q", str(origin), str(other))
    _git(other, "config", "user.email", "other@example.test")
    _git(other, "config", "user.name", "Other")
    winner = _commit_file(other, "claim.txt", "theirs\n", "competing claim")
    _git(other, "push", "origin", "main")
    with pytest.raises(DriverError, match="expected upstream changed"):
        drv.cmd_integrate(_integrate_ns(drv, repo=str(work), expected_upstream=checked))
    assert _git(work, "rev-parse", "HEAD").stdout.strip() == local
    assert (work / "claim.txt").read_text(encoding="utf-8") == "mine\n"
    assert (
        _git(work, "ls-remote", "origin", "refs/heads/main").stdout.split()[0] == winner
    )


def test_integrate_has_no_gate_bypass_cli(drv):
    for flag in ("--no-gates", "--gates-config"):
        with pytest.raises(SystemExit) as exc:
            drv.build_parser().parse_args(["integrate", flag])
        assert exc.value.code == 2


@pytest.mark.host("non_windows", "executable POSIX Git hook")
def test_integrate_pushes_captured_commit_when_foreign_hook_moves_head(
    drv, origin_and_clone
):
    _, work = origin_and_clone
    selected = _commit_file(work, "feature.py", "value = 1\n", "feature")
    hook = work / ".git/hooks/pre-push"
    hook.write_text(
        "#!/bin/sh\ngit -c user.name=Test -c user.email=test@example.test commit --allow-empty -qm hook-head\n",
        encoding="utf-8",
    )
    hook.chmod(0o755)
    assert drv.cmd_integrate(_integrate_ns(drv, repo=str(work))) == EXIT_OK
    assert _git(work, "rev-parse", "HEAD").stdout.strip() != selected
    assert (
        _git(work, "ls-remote", "origin", "refs/heads/main").stdout.split()[0]
        == selected
    )


@pytest.mark.host("non_windows", "POSIX shell quoting for adversarial gate")
def test_integrate_remote_race_after_gates_is_not_rebased_or_force_pushed(
    drv, origin_and_clone
):
    origin, work = origin_and_clone
    other = work.parent / "racing"
    _git(work.parent, "clone", "-q", str(origin), str(other))
    _git(other, "config", "user.email", "racer@example.test")
    _git(other, "config", "user.name", "Racer")
    winner = _commit_file(other, "winner.txt", "winner\n", "winner")
    policy = shlex.join(["git", "-C", str(other), "push", "origin", "main"])
    selected = _commit_integration_policy(work, [policy])
    with pytest.raises(DriverError, match="PUSH NOT CONFIRMED"):
        drv.cmd_integrate(_integrate_ns(drv, repo=str(work)))
    assert _git(work, "rev-parse", "HEAD").stdout.strip() == selected
    assert (
        _git(work, "ls-remote", "origin", "refs/heads/main").stdout.split()[0] == winner
    )


def test_queued_integrate_closes_stale_gate_and_retains_completed_evidence(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    monkeypatch: pytest.MonkeyPatch,
    borrowed_gate_python: None,
) -> None:
    from tools import landing_receipt, trunk_landing

    origin, work = origin_and_clone
    base = _git(work, "rev-parse", "origin/main").stdout.strip()
    other = work.parent / "competing"
    _git(work.parent, "clone", "-q", str(origin), str(other))
    _git(other, "config", "user.email", "other@example.test")
    _git(other, "config", "user.name", "Other")
    winner = _commit_file(other, "upstream.txt", "new\n", "move main")
    marker = hung_child_marker()
    watched = drv._watch_landing_base
    monkeypatch.setattr(
        drv,
        "_watch_landing_base",
        lambda probe, expected: watched(probe, expected, interval=0.05),
    )
    farm_gate = "echo completed-on-farm"

    def remote(
        repo: Path,
        commit: str,
        gates: Sequence[SelectedGate],
        *,
        config: GateConfig,
        purpose: trunk_landing.FarmPurpose,
    ) -> trunk_landing.RemoteRun:
        assert gates[0].command == farm_gate and len(gates) == 3
        return trunk_landing.RemoteRun([(1.5, farm_gate)], work, None, deferred=(1, 2))

    monkeypatch.setattr(trunk_landing, "farm_platform", lambda *_: _X86_LINUX_FARM)
    monkeypatch.setattr(trunk_landing, "run_remote", remote)
    selected = _commit_integration_policy(
        work,
        [
            farm_gate,
            _integration_python("print('completed on original base')"),
            shlex.join(
                [
                    sys.executable,
                    "-c",
                    "import subprocess, time\n"
                    f"subprocess.run(['git', '-C', {str(other)!r}, 'push', 'origin', 'main'], check=True)\n"
                    "time.sleep(10)\n"
                    "raise SystemExit(9)",
                    marker,
                ]
            ),
        ],
    )
    monkeypatch.setattr(drv, "concurrent_gate_limit", lambda: 1)
    try:
        with pytest.raises(drv.PublicationRace, match="advanced during gates") as race:
            drv.cmd_integrate(
                _integrate_ns(drv, repo=str(work), expected_upstream=base)
            )
        assert processes_carrying(marker) == []
    finally:
        stop_test_processes_carrying(marker)
    tree = _git(work, "rev-parse", f"{selected}^{{tree}}").stdout.strip()
    assert race.value.tested_tree == tree
    assert _git(work, "rev-parse", "HEAD").stdout.strip() == selected
    assert _remote_main(work) == winner
    assert landing_receipt.read_receipt(work / ".git", tree=tree, base=base) is None
    partial = landing_receipt.read_receipt(
        work / ".git", tree=tree, base=base, allow_interrupted=True
    )
    assert partial is not None
    assert partial["status"] == "interrupted"
    assert len(partial["gates"]) == 2
    assert partial["gates"][0]["command"] == farm_gate
    assert partial["gates"][0]["seconds"] == 1.5
    assert "completed on original base" in Path(partial["gates"][1]["log"]).read_text(
        encoding="utf-8"
    )
    assert landing_receipt.push_refusals(
        [f"HEAD {selected} refs/heads/main {base}"], cwd=work
    )


def test_queued_integrate_withholds_interrupted_receipt_when_custody_is_unresolved(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    monkeypatch: pytest.MonkeyPatch,
    borrowed_gate_python: None,
) -> None:
    from tools import landing_receipt

    _, work = origin_and_clone
    base = _remote_main(work)
    selected = _commit_integration_policy(
        work, [_integration_python("print('selected gate')")]
    )
    tree = _git(work, "rev-parse", f"{selected}^{{tree}}").stdout.strip()
    reason = molt_dev_gates.CancelReason.UPSTREAM_ADVANCED
    unresolved = ("changed-crate tests: incomplete Cargo interruption inventory",)

    def refuse(*_args: object, **_kwargs: object) -> None:
        raise molt_dev_gates.GateCancellation(reason, unresolved=unresolved)

    monkeypatch.setattr(drv, "run_selected_gates", refuse)
    with pytest.raises(molt_dev_gates.GateCancellation) as caught:
        drv.cmd_integrate(_integrate_ns(drv, repo=str(work), expected_upstream=base))
    assert caught.value.reason is reason
    assert caught.value.unresolved == unresolved
    assert _remote_main(work) == base
    assert (
        landing_receipt.read_receipt(
            work / ".git", tree=tree, base=base, allow_interrupted=True
        )
        is None
    )


def test_integrate_clean_rebase_runs_committed_policy(
    drv, origin_and_clone, monkeypatch, capsys
):
    origin, work = origin_and_clone
    source = _commit_file(work, "feature.py", "value = 1\n", "local")
    _git(work, "commit", "--allow-empty", "-qm", "intentional empty replay")
    empty = _git(work, "rev-parse", "HEAD").stdout.strip()
    other = work.parent / "upstream"
    _git(work.parent, "clone", "-q", str(origin), str(other))
    _git(other, "config", "user.email", "upstream@example.test")
    _git(other, "config", "user.name", "Upstream")
    upstream = _commit_file(other, "other.py", "other = 1\n", "upstream")
    _git(other, "push", "origin", "main")
    commands = _record_driver_git_commands(drv, monkeypatch)
    deadlines = _record_process_deadlines(monkeypatch)
    assert drv.cmd_integrate(_integrate_ns(drv, repo=str(work))) == EXIT_OK
    selected = _git(work, "rev-parse", "HEAD").stdout.strip()
    assert selected != source
    # A landing's Git plumbing waits out a host stall: a deadline on a 5 ms
    # read failed this test when the host stalled (2026-10-21 landing batch).
    git_deadlines = [deadline for argv, deadline in deadlines if argv[0] == "git"]
    assert len(git_deadlines) >= len(commands) > 0
    assert set(git_deadlines) == {None}
    replay = next(index for index, args in enumerate(commands) if args[0] == "rebase")
    assert ["diff-tree", "-p", "--no-color", source] in commands[:replay]
    assert ["diff-tree", "-p", "--no-color", selected] in commands[replay + 1 :]
    assert any(args[0] == "patch-id" for args in commands[:replay])
    assert any(args[0] == "patch-id" for args in commands[replay + 1 :])
    assert drv.Git(work).is_ancestor(upstream, selected)
    assert (
        _git(work, "ls-remote", "origin", "refs/heads/main").stdout.split()[0]
        == selected
    )
    assert (work / "feature.py").read_text(encoding="utf-8") == "value = 1\n"
    assert (
        _git(work, "log", "-1", "--format=%s").stdout.strip()
        == "intentional empty replay"
    )
    assert (
        _git(work, "rev-parse", "HEAD^{tree}").stdout
        == _git(work, "rev-parse", "HEAD~1^{tree}").stdout
    )
    output = capsys.readouterr()
    assert "empty diffs (no patch-id, not patch-tracked)" in output.out + output.err
    assert empty[:9] in output.out + output.err


def test_landing_local_git_reads_carry_no_wall_clock_deadline(
    drv, origin_and_clone, monkeypatch
):

    _, work = origin_and_clone
    deadlines = _record_process_deadlines(monkeypatch)
    head = drv.Git(work).rev_parse("HEAD")
    assert drv._git_common_directory(work) is not None
    assert controller_source._git_bytes(work, "rev-parse", "HEAD").strip() == (
        head.encode("ascii")
    )
    reads = [(argv, deadline) for argv, deadline in deadlines if argv[0] == "git"]
    assert {argv[-1] for argv, _ in reads} >= {"HEAD", "--git-common-dir"}
    assert len(reads) >= 3
    assert {deadline for _, deadline in reads} == {None}


class _SilentPeer:
    """A local TCP peer that accepts and never answers: a wedged remote the
    kernel keeps alive, which TCP keepalive never ends."""

    def __init__(self) -> None:
        import socket
        import threading

        self.server = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self.server.bind(("127.0.0.1", 0))
        self.server.listen(4)
        self.port = self.server.getsockname()[1]
        self.held: list[socket.socket] = []
        threading.Thread(target=self._serve, daemon=True).start()

    def _serve(self) -> None:
        while True:
            try:
                conn, _ = self.server.accept()
            except OSError:
                return
            self.held.append(conn)
            try:
                conn.recv(65536)
            except OSError:
                pass

    def close(self) -> None:
        self.server.close()
        for conn in self.held:
            conn.close()


class _Unauthorized:
    """A local HTTP remote that asks every request for credentials."""

    def __init__(self) -> None:
        import http.server
        import threading

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self) -> None:  # noqa: N802 - the stdlib's name
                self.send_response(401)
                self.send_header("WWW-Authenticate", 'Basic realm="molt"')
                self.send_header("Content-Length", "0")
                self.end_headers()

            def log_message(self, *_args) -> None:
                pass

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_port}/private.git"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def close(self) -> None:
        self.server.shutdown()
        self.server.server_close()


def _transfer_in_thread(drv, work, args):
    """Run a driver transfer on a thread; a hang guard only bounds the test."""
    import threading

    outcome: dict[str, object] = {}
    transfer = threading.Thread(
        target=lambda: outcome.update(proc=drv.Git(work)._run(args, check=False))
    )
    transfer.start()
    transfer.join(120)  # A hang guard only; the bounds end it within seconds.
    assert not transfer.is_alive(), "the transfer outlived its progress bound"
    return outcome["proc"]


@pytest.fixture
def isolated_git_identity(monkeypatch, tmp_path):
    """Keep the developer's own Git configuration out of transfer tests."""
    monkeypatch.setenv("GIT_CONFIG_GLOBAL", str(tmp_path / "gitconfig"))
    monkeypatch.setenv("GIT_CONFIG_NOSYSTEM", "1")
    (tmp_path / "gitconfig").write_text("", encoding="utf-8")
    return tmp_path / "gitconfig"


@pytest.mark.parametrize("scheme", ["http", "ssh"])
def test_git_transfer_ends_a_silent_peer_by_progress_not_wall_clock(
    drv, origin_and_clone, monkeypatch, isolated_git_identity, scheme
):
    """A peer that never answers ends by lack of progress, with no deadline.

    HTTP: curl's low-speed limit. ssh: ConnectTimeout, which covers the
    banner exchange; server-alive probes start only after it. The transfer
    is attended here, so only the transport's own bound can end it.
    """
    from tools import git_transfer

    if scheme == "ssh" and shutil.which("ssh") is None:
        pytest.skip("needs an OpenSSH client")
    _, work = origin_and_clone
    peer = _SilentPeer()
    monkeypatch.setattr(git_transfer, "TRANSFER_STALL_SECONDS", 2)
    monkeypatch.setattr(git_transfer, "prompt_reaches_a_person", lambda: True)
    deadlines = _record_process_deadlines(monkeypatch)
    url = (
        f"http://127.0.0.1:{peer.port}/silent.git"
        if scheme == "http"
        else f"ssh://git@127.0.0.1:{peer.port}/silent.git"
    )
    try:
        proc = _transfer_in_thread(drv, work, ["ls-remote", url])
    finally:
        peer.close()
    assert proc.returncode != 0
    if scheme == "http":
        assert "too slow" in proc.stderr.lower()
    else:
        assert "timed out during banner exchange" in proc.stderr.lower()
    transfer_deadlines = [deadline for argv, deadline in deadlines if url in argv]
    assert transfer_deadlines and set(transfer_deadlines) == {None}


def test_unattended_git_transfer_never_runs_an_inherited_askpass(
    drv, origin_and_clone, monkeypatch, isolated_git_identity, tmp_path
):
    from tools import git_transfer

    _, work = origin_and_clone
    asked = tmp_path / "asked"
    askpass = tmp_path / "askpass.sh"
    # Stands in for a desktop prompt nobody answers.
    askpass.write_text(
        f'#!/bin/sh\necho "$1" >> {shlex.quote(str(asked))}\nexec sleep 3600\n',
        encoding="utf-8",
    )
    askpass.chmod(0o755)
    monkeypatch.setenv("GIT_ASKPASS", str(askpass))
    monkeypatch.setenv("SSH_ASKPASS", str(askpass))
    monkeypatch.setattr(git_transfer, "prompt_reaches_a_person", lambda: False)
    remote = _Unauthorized()
    try:
        proc = _transfer_in_thread(drv, work, ["ls-remote", remote.url])
    finally:
        remote.close()
    assert proc.returncode not in (0, 124)
    assert not asked.exists(), asked.read_text(encoding="utf-8")


def test_unattended_git_transfer_ends_a_credential_helper_that_waits(
    drv, origin_and_clone, monkeypatch, isolated_git_identity, tmp_path
):
    """A helper that waits (a keychain prompt nobody sees) ends on silence."""
    from tools import git_transfer

    _, work = origin_and_clone
    marker = hung_child_marker()
    helper = tmp_path / "helper.py"
    helper.write_text(HUNG_CHILD_SOURCE, encoding="utf-8")
    isolated_git_identity.write_text(
        "[credential]\n\thelper = "
        f"!{shlex.quote(sys.executable)} {shlex.quote(str(helper))} {marker}\n",
        encoding="utf-8",
    )
    monkeypatch.setattr(git_transfer, "TRANSFER_STALL_SECONDS", 2)
    monkeypatch.setattr(git_transfer, "prompt_reaches_a_person", lambda: False)
    remote = _Unauthorized()
    try:
        proc = _transfer_in_thread(drv, work, ["ls-remote", remote.url])
    finally:
        remote.close()
        stop_test_processes_carrying(marker)
    assert proc.returncode == 124
    assert "no output for 2.00s" in proc.stderr
    assert not processes_carrying(marker)


def test_integrate_classifies_raw_paths_without_git_quote_escaping(
    drv, origin_and_clone
):
    _, work = origin_and_clone
    _commit_file(
        work,
        "tools/proof_plan.toml",
        'always = ["echo required"]\n[[rule]]\nname = "source"\nglobs = ["src/**"]\ngates = ["exit 23"]\n',
        "path policy",
    )
    _commit_file(work, 'src/a"b.py', "pass\n", "quoted source path")
    with pytest.raises(DriverError, match="gate failed.*23"):
        drv.cmd_integrate(_integrate_ns(drv, repo=str(work)))


def test_integrate_rename_runs_both_source_and_destination_rules(drv, origin_and_clone):
    _, work = origin_and_clone
    # Seed the source path upstream so this is a genuine cross-rule rename,
    # not an added file whose destination alone is sufficient.
    _commit_file(work, "native/owner.rs", "same body\n", "upstream owner")
    _git(work, "push", "origin", "main")
    _commit_file(
        work,
        "tools/proof_plan.toml",
        'always = ["echo always"]\n'
        '[[rule]]\nname = "destination"\nglobs = ["docs/**"]\ngates = ["echo destination-proof"]\n'
        '[[rule]]\nname = "source"\nglobs = ["native/**"]\ngates = ["exit 29"]\n',
        "rename policy",
    )
    (work / "docs").mkdir()
    _git(work, "mv", "native/owner.rs", "docs/owner.rs")
    _git(work, "commit", "-qm", "move across proof classes")
    assert _git(work, "diff", "--name-status", "origin/main..HEAD").stdout.startswith(
        "R100"
    )
    with pytest.raises(DriverError, match="gate failed.*29"):
        drv.cmd_integrate(_integrate_ns(drv, repo=str(work)))
    assert _git(work, "show", "origin/main:native/owner.rs").stdout == "same body\n"


def test_integrate_cli_starts_without_ambient_pythonpath(tmp_path):
    env = os.environ.copy()
    env.pop("PYTHONPATH", None)
    # Ignore guard PYTHONPATH and site-startup hooks that can preload another
    # checkout. Retain third-party dependencies without executing .pth files.
    bootstrap = (
        "import runpy, sys; "
        f"sys.path[:0] = {[str(TOOLS_ROOT), sysconfig.get_path('purelib'), sysconfig.get_path('platlib')]!r}; "
        f"sys.argv = {[str(SCRIPT_PATH), 'integrate', '--help']!r}; "
        f"runpy.run_path({str(SCRIPT_PATH)!r}, run_name='__main__')"
    )
    result = _run_fast_captured_command(
        # -E drops PYTHONDONTWRITEBYTECODE; -B keeps bytecode out of src/.
        [sys.executable, "-B", "-E", "-S", "-c", bootstrap],
        cwd=tmp_path,
        env=ProcessEnvironment(env),
    )
    assert result.returncode == 0, result.stderr
    assert "--expected-upstream" in result.stdout


def test_integrate_admission_aggregates_failures_before_any_gate(
    drv, origin_and_clone, monkeypatch
):
    from tools import proof_plan

    _origin, work = origin_and_clone
    policy = """
always = ["echo must-not-run"]
always_toolchains = ["one", "two"]
[[toolchain_policy]]
name = "one"
executable = "one"
version_pattern = '^ok$'
[[toolchain_policy]]
name = "two"
executable = "two"
version_pattern = '^ok$'
"""
    _commit_file(work, "tools/proof_plan.toml", policy, "selected prerequisites")

    def probe(policy, *, environment, python_executable):
        if policy.name == "one":
            raise OSError("first probe raised")
        return None

    monkeypatch.setattr(proof_plan, "_version_fingerprint", probe)
    monkeypatch.setattr(
        drv,
        "run_captured_gate",
        _captured_gate(lambda *args: pytest.fail("gate ran before admission")),
    )
    with pytest.raises(DriverError) as caught:
        drv.cmd_integrate(_integrate_ns(drv, repo=str(work), no_push=True))
    message = str(caught.value)
    for expected in ("one", "two", "OSError", "local.always.0", "executed=0"):
        assert expected in message


def _capacity_integration_policy(drv, work, monkeypatch):
    from tools.molt_dev_policy import Runnable

    _commit_file(
        work,
        "tools/proof_plan.toml",
        """
always = ["echo non-cargo-prefix"]
[[rule]]
name = "cargo-capability"
globs = ["**"]
gates = ["echo opaque-cargo-wrapper"]
toolchains = ["cargo"]
[[toolchain_policy]]
name = "cargo"
executable = "cargo"
version_pattern = '.*'
""",
        "selected Cargo capability",
    )
    # Tool installation/version projection is outside the capacity contract.
    # Selection, explicit capability, output resolution, and admission stay real.
    monkeypatch.setattr(
        GateConfig,
        "prepare",
        lambda self, gates, *, baseline, prepare_python: PreparedGates(
            {
                gate.toolchains: GateEnvironment(
                    ProcessEnvironment(baseline), None, False
                )
                for gate in gates
            },
            {},
            tuple(Runnable(gate) for gate in gates),
        ),
    )


def _capacity_measurement(monkeypatch, measure):
    from molt import disk_capacity

    # The measurement is the independent oracle on every host, including
    # Darwin's important-usage estimate when observed raw free is too small.
    monkeypatch.setattr(disk_capacity, "_default_measure_free_bytes", measure)
    monkeypatch.setattr(disk_capacity, "_darwin_important_usage_bytes", measure)


def test_integrate_selected_output_capacity_refuses_before_gate_prefix(
    drv, origin_and_clone, monkeypatch, tmp_path
):
    _origin, work = origin_and_clone
    _capacity_integration_policy(drv, work, monkeypatch)
    target = tmp_path / "selected-target"
    build = tmp_path / "selected-build"
    monkeypatch.setenv("CARGO_TARGET_DIR", str(target))
    monkeypatch.setenv("CARGO_BUILD_BUILD_DIR", str(build))
    monkeypatch.delenv("MOLT_DISK_GUARD_HIGH_WATER_GB", raising=False)
    _capacity_measurement(monkeypatch, lambda path: 25 * 1024**3 - 1)
    monkeypatch.setattr(
        drv,
        "run_captured_gate",
        _captured_gate(lambda *args: pytest.fail("expensive prefix started")),
    )
    with pytest.raises(DriverError, match="capacity failed; executed=0") as caught:
        drv.cmd_integrate(_integrate_ns(drv, repo=str(work), no_push=True))
    assert str(target) in str(caught.value)
    assert str(build) in str(caught.value)
    assert "26843545600" in str(caught.value)
    assert not target.exists() and not build.exists()


@pytest.mark.parametrize(
    ("volume", "recovery_succeeds", "measurement_fails"),
    [
        ("hot", True, False),
        ("hot", False, False),
        ("artifact", True, False),
        ("artifact", False, False),
        ("outside", False, False),
        ("hot", False, True),
        ("artifact", False, True),
    ],
)
def test_selected_output_capacity_reclaims_a_measured_shortfall_on_its_own_root(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    volume: str,
    recovery_succeeds: bool,
    measurement_fails: bool,
) -> None:
    """HF-1047: admission reclaims on whichever Molt-owned volume is short.

    A shortfall on the bound hot mirror reclaims that mirror; one on the
    artifact root reclaims the artifact volume; a path outside both, or a
    failed measurement, is refused without touching storage.
    """
    from molt.default_paths import HOT_STATE_RECORD, HOT_STATE_SCHEMA
    from molt.disk_capacity import DiskCapacityError, minimum_headroom_bytes
    from tools import disk_guard, molt_dev_gates
    from tools.molt_dev_policy import GateEnvironment

    artifact = tmp_path / "artifact"
    artifact.mkdir()
    hot = tmp_path / "hot"
    hot.mkdir()
    outside = tmp_path / "outside"
    outside.mkdir()
    (artifact / HOT_STATE_RECORD).write_text(
        json.dumps({"schema": HOT_STATE_SCHEMA, "root": str(hot), "budget_bytes": 1}),
        encoding="utf-8",
    )
    selected = {"hot": hot, "artifact": artifact, "outside": outside}[volume]
    environment = ProcessEnvironment({"MOLT_EXT_ROOT": str(artifact)})
    tools = ("cargo",)
    environments = {tools: GateEnvironment(environment, None, False)}
    outputs = {tools: (selected / "target",)}
    free = 0
    reclaim_calls: list[tuple[Path, Path | None]] = []
    blocking = {
        "marker": str(artifact / "guard.json"),
        "reason": "live lane build",
        "checkout": str(tmp_path / "lane"),
        "release_command": "molt_dev.py lane stop lane",
    }

    def measure(path: Path) -> int:
        if measurement_fails:
            raise OSError("unavailable volume measurement")
        return free

    def reclaim(
        minimum: float,
        *,
        root: Path,
        volume_root: Path | None,
        env: ProcessEnvironment,
        refusal_bytes: int | None,
    ) -> disk_guard.ReclaimResult:
        nonlocal free
        assert root == artifact.resolve()
        assert env == environment
        assert minimum > 0
        # A refused admission lends the collector its own floor.
        assert refusal_bytes is not None
        assert abs(refusal_bytes - minimum * disk_guard._GB) < 1
        reclaim_calls.append((root, volume_root))
        before = free
        if recovery_succeeds:
            free = 1 << 40
        return disk_guard.ReclaimResult(
            "pressure",
            str(volume_root or root),
            True,
            before,
            free,
            custody=[
                {
                    "records": [{**blocking, "state": "active", "paths": [], "x": 0}],
                    "next_step": blocking["release_command"],
                }
            ],
        )

    _capacity_measurement(monkeypatch, measure)
    monkeypatch.setattr(disk_guard, "ensure_free", reclaim)
    if recovery_succeeds:
        assert molt_dev_gates.admit_selected_output_capacity(outputs, environments) == {
            tools: minimum_headroom_bytes(environment)
        }
    else:
        with pytest.raises(DiskCapacityError) as refused:
            molt_dev_gates.admit_selected_output_capacity(outputs, environments)
        if reclaim_calls:
            # The refusal names what blocked the reclaim and how to release it.
            assert refused.value.diagnostic["reclaim"] == {
                "retired": 0,
                "free_before": 0,
                "free_after": 0,
                "blocking_records": [blocking],
                "errors": [],
            }
            assert "molt_dev.py lane stop lane" in str(refused.value)
        else:
            assert "reclaim" not in refused.value.diagnostic
    expected = {
        "hot": [(artifact.resolve(), hot.resolve())],
        "artifact": [(artifact.resolve(), None)],
        "outside": [],
    }[volume]
    assert reclaim_calls == ([] if measurement_fails else expected)


def test_a_cargo_build_under_a_test_reclaims_its_short_root(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """HF-1047: a tool's own Cargo build (the Rust IR verifier under a test)
    admits through the gate's reclaiming admission, not the bare floor."""
    from tools import disk_guard

    artifact = tmp_path / "artifact"
    target = artifact / "target" / "verifier"
    target.mkdir(parents=True)
    environment = ProcessEnvironment(
        {"MOLT_EXT_ROOT": str(artifact), "CARGO_TARGET_DIR": str(target)}
    )
    free = 0
    reclaimed: list[Path] = []

    def reclaim(
        minimum: float,
        *,
        root: Path,
        volume_root: Path | None,
        env: ProcessEnvironment,
        refusal_bytes: int | None,
    ) -> disk_guard.ReclaimResult:
        nonlocal free
        reclaimed.append(root)
        before, free = free, 1 << 40
        return disk_guard.ReclaimResult("pressure", str(root), True, before, free)

    _capacity_measurement(monkeypatch, lambda path: free)
    monkeypatch.setattr(disk_guard, "ensure_free", reclaim)
    receipt = disk_guard.admit_cargo_build_capacity(
        ["cargo", "build", "-p", "molt-ir"], cwd=tmp_path, env=environment
    )
    assert reclaimed == [artifact.resolve()]
    assert all(probe.free_bytes == 1 << 40 for probe in receipt.probes)


@pytest.mark.parametrize("gate_rc", [0, 19])
def test_integrate_capacity_observes_interval_without_campaign_guarantee(
    drv, origin_and_clone, monkeypatch, tmp_path, capsys, gate_rc
):
    _origin, work = origin_and_clone
    _capacity_integration_policy(drv, work, monkeypatch)
    target = tmp_path / "selected-target"
    monkeypatch.setenv("CARGO_TARGET_DIR", str(target))
    monkeypatch.delenv("CARGO_BUILD_BUILD_DIR", raising=False)
    monkeypatch.delenv("MOLT_DISK_GUARD_HIGH_WATER_GB", raising=False)
    available = 25 * 1024**3 + 426_721_280
    _capacity_measurement(monkeypatch, lambda path: available)
    ran = []

    def gate(command, repo, env):
        nonlocal available
        ran.append(command)
        if command == "echo opaque-cargo-wrapper":
            available -= 1_420_288_000
            return gate_rc
        return 0

    monkeypatch.setattr(drv, "run_captured_gate", _captured_gate(gate))
    if gate_rc:
        # A second launch would hit disk admission and hide the original failure.
        with pytest.raises(GateFailure, match="gate failed .*exit 19"):
            drv.cmd_integrate(_integrate_ns(drv, repo=str(work), no_push=True))
    else:
        assert drv.cmd_integrate(_integrate_ns(drv, repo=str(work), no_push=True)) == 0
    assert ran == ["echo non-cargo-prefix", "echo opaque-cargo-wrapper"]
    output = capsys.readouterr().err
    readiness = json.loads(
        next(
            line.split("selected output capacity: ", 1)[1]
            for line in output.splitlines()
            if "selected output capacity: " in line
        )
    )
    assert readiness["remaining_campaign_growth_bytes"] is None
    assert readiness["reserved_bytes"] == 0
    assert "remaining campaign growth unknown; capacity is not reserved" in output
    observations = [
        json.loads(line.split("gate capacity: ", 1)[1])
        for line in output.splitlines()
        if "gate capacity: " in line
    ]
    assert [row["phase"] for row in observations] == ["before", "after"]
    assert observations[1]["free_bytes_delta"] == {str(target): -1_420_288_000}
    assert observations[0]["probes"][0]["free_bytes"] == 27_270_266_880
    assert observations[1]["probes"][0]["free_bytes"] == 25_849_978_880
    for row in observations:
        assert row["gate"] == "echo opaque-cargo-wrapper"
        assert "not exclusive allocation" in row["scope"]
        assert row["probes"][0]["required_bytes"] == 26_843_545_600
        assert "measurement" in row["probes"][0]
        assert "available_bytes" in row["probes"][0]


def test_integrate_refuses_cargo_gate_after_capacity_drops_during_read_only_gate(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    from molt.disk_capacity import DiskCapacityError

    _origin, work = origin_and_clone
    _capacity_integration_policy(drv, work, monkeypatch)
    target = tmp_path / "selected-target"
    monkeypatch.setenv("CARGO_TARGET_DIR", str(target))
    monkeypatch.delenv("MOLT_DISK_GUARD_HIGH_WATER_GB", raising=False)
    available = 30 << 30
    _capacity_measurement(monkeypatch, lambda path: available)
    launched: list[str] = []

    def gate(command: str, _repo: Path, _env: ProcessEnvironment) -> int:
        nonlocal available
        launched.append(command)
        available = 20 << 30
        return 0

    monkeypatch.setattr(drv, "run_captured_gate", _captured_gate(gate))
    with pytest.raises(DriverError, match="gate output capacity refused") as refused:
        drv.cmd_integrate(_integrate_ns(drv, repo=str(work), no_push=True))
    cause = refused.value.__cause__
    assert isinstance(cause, DiskCapacityError)
    assert [(p.requested_path, p.available_bytes) for p in cause.rejected] == [
        (target, available)
    ]
    assert launched == ["echo non-cargo-prefix"]


@pytest.mark.parametrize("dry", [False, True])
def test_integrate_no_cargo_or_dry_run_has_no_new_capacity_requirement(
    drv, origin_and_clone, monkeypatch, dry
):
    from molt import disk_capacity

    _origin, work = origin_and_clone
    if dry:
        _capacity_integration_policy(drv, work, monkeypatch)
    else:
        _commit_file(work, "source.txt", "source\n", "non-Cargo change")

    def forbidden(*args, **kwargs):
        pytest.fail("non-build path acquired a capacity requirement")

    monkeypatch.setattr(disk_capacity, "require_build_capacity", forbidden)
    monkeypatch.setattr(disk_capacity, "probe_capacity", forbidden)
    monkeypatch.setattr(
        drv, "run_captured_gate", _captured_gate(forbidden if dry else lambda *args: 0)
    )
    assert (
        drv.cmd_integrate(_integrate_ns(drv, repo=str(work), no_push=True, dry_run=dry))
        == 0
    )


@pytest.mark.parametrize("gate_rc", [0, 19])
def test_integrate_capacity_observer_failure_preserves_gate_result(
    drv, origin_and_clone, monkeypatch, capsys, gate_rc
):
    from molt import disk_capacity

    _origin, work = origin_and_clone
    _capacity_integration_policy(drv, work, monkeypatch)
    _capacity_measurement(monkeypatch, lambda path: 30 * 1024**3)
    after = False
    probe = disk_capacity.probe_capacity

    def observe(*args, **kwargs):
        if after:
            raise RuntimeError("independent observer failure")
        return probe(*args, **kwargs)

    def gate(command, repo, env):
        nonlocal after
        if command == "echo opaque-cargo-wrapper":
            after = True
            return gate_rc
        return 0

    monkeypatch.setattr(disk_capacity, "probe_capacity", observe)
    monkeypatch.setattr(drv, "run_captured_gate", _captured_gate(gate))
    if gate_rc:
        with pytest.raises(DriverError, match="gate failed \\(exit 19\\)"):
            drv.cmd_integrate(_integrate_ns(drv, repo=str(work), no_push=True))
    else:
        assert drv.cmd_integrate(_integrate_ns(drv, repo=str(work), no_push=True)) == 0
    output = capsys.readouterr()
    assert "independent observer failure" in output.out + output.err


@pytest.mark.host("non_windows", "POSIX executable fixture")
def test_integrate_admission_projects_the_selected_checkout_into_real_gate(
    drv, origin_and_clone, tmp_path, monkeypatch
):
    from types import SimpleNamespace
    from molt import tool_releases

    _origin, work = origin_and_clone
    provider = tmp_path / "selected checkout tools"
    provider.mkdir()
    executable = provider / "cat"
    # Preserve both the native image and argv[0] utility selection across
    # macOS system-image restrictions and multicall coreutils implementations.
    executable.symlink_to("/bin/cat")
    observed_roots = []
    # Only the gates' baseline carries this key (gate_environment sets it), so
    # admission under the process environment would be seen.
    monkeypatch.delenv("PYTHONPYCACHEPREFIX", raising=False)

    def discover(name, root, *, environ, cwd):
        assert cwd is None
        assert name == "cat"
        assert root == work
        assert "PYTHONPYCACHEPREFIX" in environ
        observed_roots.append(root)
        return SimpleNamespace(executable=executable)

    monkeypatch.setattr(tool_releases, "discover_pinned_tool", discover)
    # Admission must not update this process; the restore only bounds a
    # regression to this test.
    monkeypatch.setenv("PATH", os.environ["PATH"])
    path_before = os.environ["PATH"]
    _commit_file(
        work, "tool-version.txt", "selected-checkout-tool\n", "owned tool version input"
    )
    gate = (
        f'test "$(command -v cat)" = {shlex.quote(str(executable))} && '
        'test "$(cat tool-version.txt)" = selected-checkout-tool'
    )
    _commit_file(
        work,
        "tools/proof_plan.toml",
        f"""
always = [{json.dumps(gate)}]
always_toolchains = ["cat"]
[[toolchain_policy]]
name = "cat"
projection = "tool-release"
executable = "cat"
version_args = ["tool-version.txt"]
version_pattern = '^selected-checkout-tool$'
""",
        "selected checkout tool projection",
    )
    assert (
        drv.cmd_integrate(_integrate_ns(drv, repo=str(work), no_push=True)) == EXIT_OK
    )
    # The gate itself proved the projection: it ran the selected checkout's
    # `cat`. Admission discovers the release once before projecting it (and
    # provisions only an absent one). The integrating process keeps its PATH.
    assert observed_roots == [work, work, work]
    assert os.environ["PATH"] == path_before


def test_selected_local_gate_does_not_materialize_unrelated_policy(
    drv, tmp_path, monkeypatch
):
    from tools import proof_plan

    cfg = GateConfig.parse(
        """
always = []
[[toolchain_policy]]
name = "unrelated"
node_package = "missing"
package_lock = "missing/lock"
[[rule]]
name = "simple"
globs = ["src/**"]
gates = ["echo selected"]
toolchains = []
[[rule]]
name = "browser"
globs = ["wasm/**"]
gates = ["echo unrelated"]
toolchains = ["unrelated"]
""",
        "selected fixture",
        root=tmp_path,
    )
    commands, matched = cfg.select(["src/one.py"])
    commands = [gate.command for gate in commands]
    assert commands == ["echo selected"]
    monkeypatch.setattr(
        proof_plan,
        "_version_fingerprint",
        lambda _, **_kw: pytest.fail("unrelated probe ran"),
    )
    # No selected gate declares a toolchain, so nothing is fingerprinted.
    selected, _ = cfg.select(["src/one.py"])
    prepared = cfg.prepare(
        selected,
        baseline=_gate_caller_env(tmp_path / "host"),
        prepare_python=lambda env, needed: drv.prepare_gate_environment(
            tmp_path, env, requires_python=needed
        ),
    )
    assert prepared.fingerprints == {}
    with pytest.raises(DriverError, match="lack declared prerequisite custody"):
        cfg.select(["src/one.py"], extra=["unknown executable"])


def test_integrate_missing_committer_refuses_before_rebase(
    drv, origin_and_clone, monkeypatch
):
    origin, work = origin_and_clone
    local = _commit_file(work, "feature.py", "value = 1\n", "local")
    other = work.parent / "upstream"
    _git(work.parent, "clone", "-q", str(origin), str(other))
    _git(other, "config", "user.email", "upstream@example.test")
    _git(other, "config", "user.name", "Upstream")
    _commit_file(other, "other.py", "other = 1\n", "upstream")
    _git(other, "push", "origin", "main")
    _git(work, "config", "--unset", "user.name")
    _git(work, "config", "--unset", "user.email")
    _git(work, "config", "user.useConfigOnly", "true")
    monkeypatch.setenv("GIT_CONFIG_NOSYSTEM", "1")
    monkeypatch.setenv("GIT_CONFIG_GLOBAL", str(work.parent / "absent-global-config"))
    monkeypatch.delenv("GIT_COMMITTER_NAME", raising=False)
    monkeypatch.delenv("GIT_COMMITTER_EMAIL", raising=False)
    calls = []
    real_run = drv.Git._run

    def run(self, args, **kwargs):
        calls.append(args)
        return real_run(self, args, **kwargs)

    monkeypatch.setattr(drv.Git, "_run", run)
    with pytest.raises(DriverError, match="configured Git committer"):
        drv.cmd_integrate(_integrate_ns(drv, repo=str(work), no_push=True))
    assert ["var", "GIT_COMMITTER_IDENT"] in calls
    assert not any(args and args[0] == "rebase" for args in calls)
    assert drv.Git(work).head_sha() == local


def test_selected_catalog_admission_preserves_imports_after_proof_plan_collection():
    # A sibling file may collect proof_plan before pytest puts the repository
    # root first. Command identity is still lazy at integration time, exactly
    # the lifecycle the original path/catalog isolation oracle must preserve.
    target = (
        "tests/test_molt_dev.py::"
        "test_integrate_uses_selected_committed_target_catalog_without_import_rebinding"
    )
    code = (
        "import sys\n"
        "from tools import proof_plan\n"
        "assert 'tools.proof_queue_pkg.command_identity' not in sys.modules\n"
        "import pytest\n"
        f"raise SystemExit(pytest.main(['-q', '-n', '0', {target!r}]))\n"
    )
    result = run_guarded_test_process(
        [sys.executable, "-c", code],
        cwd=REPO_ROOT,
        env=ProcessEnvironment(os.environ).updated(
            {
                "PYTHONPATH": os.pathsep.join((str(REPO_ROOT), str(REPO_ROOT / "src"))),
                "PYTEST_ADDOPTS": "",
            }
        ),
        timeout=60,
    )
    assert result.returncode == 0, result.stdout + result.stderr


def test_integrate_uses_selected_committed_target_catalog_without_import_rebinding(
    drv, origin_and_clone, monkeypatch, capsys
):
    from molt import target_python_policy
    from tools import proof_plan

    _, work = origin_and_clone
    _commit_file(work, "src/molt/__init__.py", "", "selected package")
    _commit_file(
        work,
        "src/molt/_selected_test_catalog.py",
        "VERSIONS = ('3.12', '3.15')\n",
        "selected catalog dependency",
    )
    _commit_file(
        work,
        "src/molt/target_python_policy.py",
        "from molt._selected_test_catalog import VERSIONS\nREQUIRED_TARGET_PYTHON_SHORT_VERSIONS = VERSIONS\n",
        "selected target catalog",
    )
    _commit_file(
        work,
        "tools/proof_plan.toml",
        """
always = ["echo must-not-run"]
always_toolchains = ["target-pythons"]
[[toolchain_policy]]
name = "uv"
executable = "uv"
version_pattern = '^ok$'
[[toolchain_policy]]
name = "target-pythons"
python_versions = "required-targets"
[[matrix_cell]]
id = "target-python-cell"
[[command]]
id = "target-python-command"
cell = "target-python-cell"
toolchains = ["target-pythons"]
""",
        "selected target prerequisites",
    )
    before_path = list(sys.path)
    before_catalog = target_python_policy.SUPPORTED_TARGET_PYTHON_SHORT_VERSIONS
    observed = []

    def probe(policy, *, environment, python_executable):
        observed.append(policy.name)
        if policy.name == "uv":
            return {
                "version": "ok",
                "launcher_sha256": "a" * 64,
                "executable_sha256": "b" * 64,
            }
        return None

    monkeypatch.setattr(proof_plan, "_version_fingerprint", probe)
    monkeypatch.setattr(
        drv,
        "run_captured_gate",
        _captured_gate(
            lambda *args: pytest.fail("gate began before selected catalog admission")
        ),
    )
    assert (
        drv.cmd_integrate(_integrate_ns(drv, repo=str(work), no_push=True)) == EXIT_OK
    )
    assert set(observed) == {"uv", "target-pythons.3.12", "target-pythons.3.15"}
    diagnostic = capsys.readouterr().err
    assert "deferred (unproven here): echo must-not-run" in diagnostic
    assert "toolchain target-pythons.3.12" in diagnostic
    assert "toolchain target-pythons.3.15" in diagnostic
    assert sys.path == before_path
    assert sys.modules["molt.target_python_policy"] is target_python_policy
    assert target_python_policy.SUPPORTED_TARGET_PYTHON_SHORT_VERSIONS is before_catalog


def test_gate_selection_preserves_tools_across_batching_dedup_and_extras(drv, tmp_path):
    (tmp_path / "tests").mkdir()
    for name in ("a", "b"):
        (tmp_path / "tests" / f"test_{name}.py").write_text("", encoding="utf-8")
    cfg = GateConfig.parse(
        """
always = ["shared"]
always_toolchains = ["base"]
[[rule]]
name = "first"
globs = ["src/**"]
gates = ["shared"]
pytest = ["tests/test_a.py"]
pytest_select = [{ k = "chosen", targets = ["tests/test_b.py"] }]
toolchains = ["first"]
[[rule]]
name = "second"
globs = ["src/**"]
gates = ["shared"]
pytest = ["tests/test_b.py"]
toolchains = ["second"]
[[rule]]
name = "sdk"
globs = ["src/**"]
gates = ["sdk-command"]
toolchains = ["sdk"]
[[rule]]
name = "compile-controls"
globs = ["src/**"]
gates = ["cargo test -p tiny", "python tools/check_changed_clippy.py"]
toolchains = ["rust"]
[[rule]]
name = "late-metadata"
globs = ["src/**"]
gates = ["python tools/perf_methodology.py --check", "shared"]
toolchains = ["python"]
[[rule]]
name = "unmatched"
globs = ["other/**"]
gates = ["explicit-extra"]
pytest = ["tests/test_b.py"]
toolchains = ["extra"]
""",
        "tool custody fixture",
        root=tmp_path,
    )
    gates, matched = cfg.select(["src/a.py"], extra=["explicit-extra", "shared"])
    prefix = (
        "python",
        "-m",
        "pytest",
        "-q",
        "-n",
        "auto",
        "--molt-worker-memory-gb=2.5",
    )
    assert [gate.command for gate in gates] == [
        "shared",
        "sdk-command",
        "cargo test -p tiny",
        "python tools/check_changed_clippy.py",
        "python tools/perf_methodology.py --check",
        "explicit-extra",
        (*prefix, "tests/test_a.py"),
        (*prefix, "tests/test_b.py"),
        (*prefix, "-k", "chosen", "tests/test_b.py"),
    ]
    assert len(gates) == len({gate.command for gate in gates}) == 9
    assert [rule.name for rule in matched] == [
        "first",
        "second",
        "sdk",
        "compile-controls",
        "late-metadata",
    ]
    assert next(gate.toolchains for gate in gates if gate.command == "shared") == (
        "base",
        "first",
        "second",
        "python",
    )
    assert next(
        gate.toolchains for gate in gates if gate.command == "explicit-extra"
    ) == ("extra",)
    cohorts = [
        gate
        for gate in gates
        if isinstance(gate.command, tuple) and "-k" not in gate.command
    ]
    assert [(gate.command[-1], gate.toolchains) for gate in cohorts] == [
        ("tests/test_a.py", ("first",)),
        ("tests/test_b.py", ("second",)),
    ]
    selected = next(
        gate
        for gate in gates
        if isinstance(gate.command, tuple) and "-k" in gate.command
    )
    assert selected.toolchains == ("first",)
    with pytest.raises(DriverError, match="lack declared prerequisite custody"):
        cfg.select(["src/a.py"], extra=["undeclared"])


@pytest.mark.parametrize("explicit_sdk_flags", [False, True])
def test_integrate_isolates_selected_toolchains_in_real_children(
    drv,
    origin_and_clone,
    tmp_path,
    monkeypatch,
    explicit_sdk_flags,
    borrowed_gate_python,
):
    from tools import proof_plan

    _, work = origin_and_clone
    flag_key = "CARGO_TARGET_WASM32_WASIP1_RUSTFLAGS"
    user_flags = "-C target-feature=-reference-types"
    if explicit_sdk_flags:
        monkeypatch.setenv(flag_key, user_flags)
    else:
        monkeypatch.delenv(flag_key, raising=False)
    monkeypatch.setenv("RUSTFLAGS", "-C debuginfo=1")
    outputs = [tmp_path / f"child-{index}.json" for index in range(3)]
    commands = []
    for index, output in enumerate(outputs):
        source = (
            "import json,os,sys; from pathlib import Path; "
            f"Path({str(output)!r}).write_text(json.dumps("
            f'[os.environ.get({flag_key!r}), os.environ["RUSTFLAGS"], sys.argv[1:]]), encoding="utf-8")'
        )
        commands.append(_integration_python(source) + " {integration_upstream_commit}")
    policy = f"""
always = [{json.dumps(commands[0])}]
always_toolchains = ["rust"]
[[toolchain_policy]]
name = "rust"
executable = "rust"
version_pattern = '^ok$'
[[toolchain_policy]]
name = "sdk"
executable = "sdk"
version_pattern = '^ok$'
[[rule]]
name = "sdk"
globs = ["tools/proof_plan.toml"]
gates = {json.dumps(commands[1:])}
toolchains = ["sdk"]
"""
    upstream = _git(work, "rev-parse", "origin/main").stdout.strip()
    _commit_file(work, "tools/proof_plan.toml", policy, "command scoped tools")
    calls = []

    def project(policies, names, *, environ, root, cwd=None):
        assert root == work
        assert environ.get(flag_key) == (user_flags if explicit_sdk_flags else None)
        calls.append(names)
        return proof_plan.ToolchainProjection(
            delta={flag_key: "-C link-self-contained=no"} if "sdk" in names else {},
            missing=(),
        )

    monkeypatch.setattr(proof_plan, "project_toolchains", project)
    monkeypatch.setattr(
        proof_plan,
        "_version_fingerprint",
        lambda policy, **_kw: {
            "version": "ok",
            "launcher_sha256": "a" * 64,
            "executable_sha256": "b" * 64,
        },
    )
    assert (
        drv.cmd_integrate(_integrate_ns(drv, repo=str(work), no_push=True)) == EXIT_OK
    )
    assert json.loads(outputs[0].read_text(encoding="utf-8")) == [
        user_flags if explicit_sdk_flags else None,
        "-C debuginfo=1",
        [upstream],
    ]
    for output in outputs[1:]:
        assert json.loads(output.read_text(encoding="utf-8")) == [
            "-C link-self-contained=no",
            "-C debuginfo=1",
            [upstream],
        ]
    # One union admission and one projection per distinct child selection.
    assert calls == [("rust", "sdk"), ("rust",), ("sdk",)]


def _detached_managed_environment(tmp_path):
    from molt.dx import checkout_component
    from molt.build_state_layout import build_state_root

    checkout = tmp_path / "project"
    checkout.mkdir()
    artifact = tmp_path / "artifacts"
    parent = artifact / "target" / "checkouts" / checkout_component(checkout)
    session = parent / "sessions" / "reader"
    environment = {
        **os.environ,
        "CARGO_TARGET_DIR": str(session),
        "MOLT_EXT_ROOT": str(artifact),
    }
    control = build_state_root(
        project_root=checkout, cargo_target=session, environment=environment
    )
    state = tmp_path / "detached-state"
    state.mkdir()
    return environment, (parent, session, control), state


def _assert_detached_retirement_binding(roots, available):
    from molt.checkout_state import checkout_state_retirement

    for root in roots:
        with checkout_state_retirement(root) as admitted:
            assert admitted is available, root


def test_detached_ack_holds_idle_managed_roots_through_actual_child(tmp_path):

    environment, roots, state = _detached_managed_environment(tmp_path)
    child_ready, release = tmp_path / "child-ready", tmp_path / "release"
    script = tmp_path / "child.py"
    script.write_text(
        "import pathlib,time\n"
        f"pathlib.Path({str(child_ready)!r}).touch()\n"
        f"release=pathlib.Path({str(release)!r})\n"
        f"deadline=time.monotonic()+{_HANG_BOUND_S}\n"
        "while not release.exists() and time.monotonic()<deadline: time.sleep(.02)\n"
        "assert release.exists(), 'test release deadline'\n",
        encoding="utf-8",
    )
    pid = detached_execution._detached_daemonize(
        state, [sys.executable, str(script)], tmp_path, environment
    )
    try:
        ready = json.loads((state / "state-use-ready.json").read_text(encoding="utf-8"))
        assert ready["pid"] == pid
        assert int((state / "pid").read_text(encoding="utf-8")) == ready["pid"]
        assert (state / "sid").read_text(encoding="utf-8") == (
            f"windows-process-group:{pid}" if os.name == "nt" else str(pid)
        )
        deadline = time.monotonic() + _HANG_BOUND_S
        while not child_ready.exists() and time.monotonic() < deadline:
            time.sleep(0.02)
        assert child_ready.exists(), (state / "run.log").read_text(encoding="utf-8")
        # A stale activity stamp cannot stand in for the actual lifetime hold.
        old = time.time() - 40 * 86400
        for root in roots:
            for path in (
                root,
                root / ".molt-last-use",
                root / ".molt-state-owner.json",
            ):
                if path.exists():
                    os.utime(path, (old, old))
        _assert_detached_retirement_binding(roots, False)
    finally:
        release.touch()
        deadline = time.monotonic() + _HANG_BOUND_S
        while not (state / "rc").exists() and time.monotonic() < deadline:
            time.sleep(0.02)
    assert (state / "rc").read_text(encoding="utf-8") == "0"
    # rc is written before the worker's outer use scope closes.
    deadline = time.monotonic() + _HANG_BOUND_S
    from molt.checkout_state import checkout_state_retirement

    while time.monotonic() < deadline:
        with checkout_state_retirement(roots[0]) as admitted:
            if admitted:
                break
        time.sleep(0.02)
    _assert_detached_retirement_binding(roots, True)


def test_detached_invalid_ack_retains_parent_use_after_exception_gc(
    tmp_path, monkeypatch
):
    import atexit
    import gc
    import weakref

    environment, roots, state = _detached_managed_environment(tmp_path)
    (state / "state-use-ready.json").write_text('{"stale": true}', encoding="utf-8")
    start = detached_execution._COMMANDS.start_owned
    process = None

    def child(self, command, **kwargs):
        nonlocal process
        process = start([sys.executable, "-c", HUNG_CHILD_SOURCE], env=environment)
        return process

    monkeypatch.setattr(type(detached_execution._COMMANDS), "start_owned", child)
    try:
        with pytest.raises(DriverError, match="invalid use handoff") as caught:
            detached_execution._detached_daemonize(
                state, ["unused"], tmp_path, environment
            )
        stack_ref = weakref.ref(caught.value.state_use)
        handoff = caught.value.state_owner
        assert caught.value.owned_process is process
        del caught
        gc.collect()
        assert stack_ref() is not None
        assert process is not None and process.poll() is None
        _assert_detached_retirement_binding(roots, False)
    finally:
        assert process is not None
        process.terminate()
        process.wait()
        atexit.unregister(handoff._close_at_exit)
        handoff._close_at_exit()
    _assert_detached_retirement_binding(roots, True)


def test_detached_spawn_failure_releases_prelaunch_use(tmp_path, monkeypatch):

    environment, roots, state = _detached_managed_environment(tmp_path)

    def refuse(self, command, **kwargs):
        _assert_detached_retirement_binding(roots, False)
        raise FileNotFoundError("independent detached launch refusal")

    monkeypatch.setattr(type(detached_execution._COMMANDS), "start_owned", refuse)
    with pytest.raises(FileNotFoundError, match="independent detached launch refusal"):
        detached_execution._detached_daemonize(state, ["unused"], tmp_path, environment)
    _assert_detached_retirement_binding(roots, True)


@pytest.mark.parametrize("completion", ["terminal", "acknowledged", "unknown"])
def test_detached_retry_preserves_unresolved_birth_and_requires_worker_disposition(
    drv, tmp_path, capsys, monkeypatch, completion
):
    from types import SimpleNamespace
    from tools import molt_dev_detached as detached

    state_root = tmp_path / "detached"
    state = state_root / "retry"
    release = tmp_path / "release-worker"
    children = []
    owner = None
    start = detached_execution._COMMANDS.start_owned
    command = [sys.executable, "-c", "print('replacement completed')"]
    args = _dr_ns(drv, "retry", state_root, command)

    def launch(argv, **kwargs):
        if children:
            process = start(argv, **kwargs)
        else:
            script = (
                "import json,os,pathlib,sys,time\n"
                "payload=pathlib.Path(sys.argv[1]); state=payload.parent\n"
                "token=json.loads(payload.read_text())['use_token']\n"
                "ready=state/'state-use-ready.json'\n"
                "pending=state/'ready.tmp'; pending.write_text('null'); os.replace(pending,ready)\n"
                f"release=pathlib.Path(sys.argv[2]); deadline=time.monotonic()+{_HANG_BOUND_S}\n"
                "while not release.exists() and time.monotonic()<deadline: time.sleep(.01)\n"
                "assert release.exists(), 'test release deadline'\n"
                "mode=sys.argv[3]\n"
                "if mode=='terminal': (state/'rc').write_text('0')\n"
                "if mode=='acknowledged': ready.write_text(json.dumps({'schema_version':1,'pid':os.getpid(),'use_token':token}))\n"
            )
            process = start(
                [
                    sys.executable,
                    "-I",
                    "-S",
                    "-c",
                    script,
                    str(state / "worker.json"),
                    str(release),
                    completion,
                ],
                **kwargs,
            )
        children.append(process)
        return process

    monkeypatch.setattr(
        detached_execution, "_COMMANDS", SimpleNamespace(start_owned=launch)
    )
    try:
        with pytest.raises(DriverError, match="invalid use handoff") as caught:
            detached.cmd_detached_run(args)
        owner = caught.value.state_owner
        assert caught.value.owned_process is children[0]
        assert children[0].poll() is None
        del caught
        assert not (state / "pid").exists()
        preserved = {
            path.name: path.read_bytes() for path in state.iterdir() if path.is_file()
        }
        for replace in (False, True):
            with pytest.raises(DriverError, match="INCOMPLETE"):
                detached.cmd_detached_run(
                    _dr_ns(drv, "retry", state_root, command, replace=replace)
                )
            assert len(children) == 1 and children[0].poll() is None
            assert {
                path.name: path.read_bytes()
                for path in state.iterdir()
                if path.is_file()
            } == preserved
        release.touch()
        assert children[0].wait(timeout=_HANG_BOUND_S) == 0
        owner._close_at_exit()
        if completion == "unknown":
            # A dead launcher record does not establish the actual worker's
            # identity or death (Windows may delegate to a different PID).
            (state / "pid").write_text(str(children[0].pid), encoding="utf-8")
            for replace in (False, True):
                with pytest.raises(DriverError, match="INCOMPLETE"):
                    detached.cmd_detached_run(
                        _dr_ns(drv, "retry", state_root, command, replace=replace)
                    )
            assert len(children) == 1
        else:
            with pytest.raises(DriverError, match="--replace"):
                detached.cmd_detached_run(args)
            assert (
                detached.cmd_detached_run(
                    _dr_ns(drv, "retry", state_root, command, replace=True)
                )
                == EXIT_OK
            )
            ready = json.loads(
                (state / "state-use-ready.json").read_text(encoding="utf-8")
            )
            assert int((state / "pid").read_text(encoding="utf-8")) == ready["pid"]
            assert _wait_done(drv, capsys, "retry", state_root)["rc"] == 0
            assert "replacement completed" in (state / "run.log").read_text(
                encoding="utf-8"
            )
    finally:
        release.touch()
        for process in children:
            try:
                process.wait(timeout=5)
            except BaseException:
                if process.poll() is None:
                    process.kill()
                process.wait(timeout=5)
                raise
        if owner is not None:
            owner._close_at_exit()


def test_probe_unknown_never_admits_replacement_or_reports_death(
    drv, tmp_path, capsys, monkeypatch
):
    from molt import process_model
    from tools import molt_dev_detached as detached, molt_dev_probe as probe

    def unknown(*args):
        raise OSError("independent process query unavailable")

    # Only this thread's queries fail; the session sentinel keeps real ones.
    install_thread_module_view(
        monkeypatch, "process_model", process_model, probe, pid_alive=unknown
    )
    pid = os.getpid()
    result = probe.probe_pid(pid)
    assert result["alive"] is None and "unavailable" in result["detail"]
    ns = _ns(drv, file=None, pid=[pid], json=True)
    assert drv.cmd_probe(ns) == EXIT_FAIL
    assert json.loads(capsys.readouterr().out)[0]["alive"] is None
    ns.json = False
    assert drv.cmd_probe(ns) == EXIT_FAIL
    assert "alive=unknown" in capsys.readouterr().err

    state_root = tmp_path / "detached"
    state = state_root / "unknown"
    state.mkdir(parents=True)
    token = "b" * 32
    (state / "pid").write_text(str(pid), encoding="utf-8")
    (state / "worker.json").write_text(
        json.dumps({"use_token": token}), encoding="utf-8"
    )
    (state / "state-use-ready.json").write_text(
        json.dumps({"schema_version": 1, "pid": pid, "use_token": token}),
        encoding="utf-8",
    )
    before = {p.name: p.read_bytes() for p in state.iterdir()}
    rc, verdict = _verify_json(drv, capsys, _dv_ns(drv, "unknown", state_root))
    assert rc == EXIT_FAIL and verdict["status"] == "unknown"
    assert "unavailable" in verdict["detail"]
    with pytest.raises(DriverError, match="INCOMPLETE"):
        detached.cmd_detached_run(
            _dr_ns(drv, "unknown", state_root, ["must-not-launch"], replace=True)
        )
    assert {p.name: p.read_bytes() for p in state.iterdir()} == before


@pytest.mark.parametrize("cleanup_fails", [False, True])
def test_detached_terminal_publication_follows_actual_child_and_owner_cleanup(
    tmp_path, monkeypatch, cleanup_fails
):
    from contextlib import contextmanager

    state = tmp_path / "worker"
    state.mkdir()
    marker = tmp_path / "command-finished"
    payload = state / "worker.json"
    payload.write_text(
        json.dumps(
            {
                "argv": [
                    sys.executable,
                    "-B",
                    "-c",
                    "from pathlib import Path; import sys; Path(sys.argv[1]).write_text('finished')",
                    str(marker),
                ],
                "cwd": str(Path.cwd()),
                "use_token": "c" * 32,
            }
        ),
        encoding="utf-8",
    )
    real_use = detached_execution.detached_command_use
    observations = []

    @contextmanager
    def closing_use(*args, **kwargs):
        with real_use(*args, **kwargs):
            yield
        # A parseable terminal record authorizes another caller to replace the
        # directory. Observe its absence at the actual owner's final cleanup.
        observations.append(
            (marker.read_text(encoding="utf-8"), (state / "rc").exists())
        )
        if cleanup_fails:
            raise OSError("independent owner cleanup failure")

    monkeypatch.setattr(detached_execution, "detached_command_use", closing_use)
    assert detached_execution._detached_worker_main(payload) == 0
    assert observations == [("finished", False)]
    assert (state / "rc").read_text(encoding="utf-8") == (
        "126" if cleanup_fails else "0"
    )
    log = (state / "run.log").read_text(encoding="utf-8")
    assert ("independent owner cleanup failure" in log) is cleanup_fails


def test_pinned_controller_environment_reads_gate_pytest_arguments(
    tmp_path, driver_seed
):
    """The `--no-dev` controller closure runs postsubmit's pytest reader (HF-655).

    Postsubmit selection reads each pytest gate's targets with pytest's own
    parser inside the pinned controller. A runner died there with
    `No module named '_pytest'` after a landing. The development image has
    pytest, so this probe runs the reader under the controller's interpreter
    and isolated startup. `--testrunuid` is an xdist option: its separate value
    names an existing directory, which reads as a target without xdist.
    """
    from molt.dx import RunContext
    from tools import molt_dev_controller
    from tools.venv_exec import venv_python

    cache = tmp_path / "controller"
    copy_driver_trees(cache, seed=driver_seed)
    molt_dev_controller._sync_environment(
        cache, environment=RunContext(REPO_ROOT).canonical_env(os.environ)
    )
    probe = f"""
import sys
from pathlib import Path
sys.path[:0] = [{str(cache / "src")!r}, {str(cache)!r}]
from tools.proof_command_argv import pytest_run_selections
print(pytest_run_selections(
    ("-q", "-n", "auto", "--testrunuid", "tests", "tests/test_molt_dev.py"),
    root=Path({str(REPO_ROOT)!r}),
))
"""
    completed = run_guarded_test_process(
        [
            str(venv_python(cache / molt_dev_controller.ENVIRONMENT_NAME)),
            "-I",
            "-B",
            "-c",
            probe,
        ],
        cwd=tmp_path,
        env=ProcessEnvironment(os.environ),
        timeout=PYTHON_IDENTITY_PROBE_TIMEOUT_S,
    )
    assert completed.returncode == 0, completed.stdout + completed.stderr
    assert completed.stdout.strip() == "('tests/test_molt_dev.py',)"


@pytest.mark.parametrize("outcome", [0, 1])
def test_windows_pinned_controller_preserves_logical_context_and_releases_owned_cwd(
    origin_and_clone, tmp_path, driver_seed, outcome
):
    """The actual new pinned consumer resumes context; supervisors stay outside."""
    from tools import molt_dev_controller
    from tools.venv_exec import venv_python

    _origin, main = origin_and_clone
    wt = _worktree_off(main, "wt_controller_cwd")
    (wt / "relative-tmp").mkdir()
    if outcome:
        (wt / "README.md").write_text("independent tracked edit\n", encoding="utf-8")
    key = "c" * 32
    cache = controller_source.controllers_root(main / ".git") / key
    copy_driver_trees(cache, seed=driver_seed)
    # Use the controller's interpreter, without the proof environment's
    # editable-install startup hooks binding Molt to a different source tree.
    from molt.dx import RunContext

    molt_dev_controller._sync_environment(
        cache, environment=RunContext(main).canonical_env(os.environ)
    )
    (cache / ".molt-controller.json").write_text(
        json.dumps(
            {
                "schema": controller_source.SCHEMA,
                "key": key,
                "commit": "1" * 40,
                "common_dir": str(main / ".git"),
                "state": "ready",
            }
        ),
        encoding="utf-8",
    )
    report = tmp_path / "controller-context.json"
    state = tmp_path / "preserved-state"
    state.write_bytes(b"independent state")
    driver = cache / "tools" / "molt_dev.py"
    probe = f"""
import json, os, sys, tempfile
from pathlib import Path
sys.path[:0] = [{str(cache / "src")!r}, {str(cache)!r}]
from tools import molt_dev as actual
from tools import controller_source, molt_dev_controller as controller
from tools import molt_dev_retire

assert Path(actual.__file__).resolve() == Path(__file__).resolve()
args = actual.build_parser().parse_args(sys.argv[1:])
physical_cwd = Path.cwd()
controller.resume_controller_cwd(args, driver_file=__file__)
repo = Path(args.repo)
assert Path.cwd() == repo
assert args.controller_cwd is None
assert args.marker == ["exists:unchanged-relative"]
assert os.environ["CARGO_TARGET_DIR"] == "relative-target"
assert os.environ["CARGO_HOME"] == "relative-cargo-home"
assert os.environ["TMPDIR"] == "relative-tmp"
assert os.environ["TMP"] == "relative-tmp"
assert os.environ["TEMP"] == "relative-tmp"
selected_temp = Path(tempfile.gettempdir())
assert selected_temp == repo / "relative-tmp"
assert not (Path(__file__).resolve().parents[1] / "relative-tmp").exists()
temporary_fd = os.open(Path(os.environ["TMPDIR"]) / "selected-child", os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
try:
    os.write(temporary_fd, b"logical temporary output")
finally:
    os.close(temporary_fd)
temporary_bytes = (selected_temp / "selected-child").read_bytes()
# Cleanup refuses an untracked file it would destroy; the probe's own
# temporary output goes before the retirement it exercises.
(selected_temp / "selected-child").unlink()
# Check repository association only after the original environment context is
# restored; this is the same existing identity owner used by command dispatch.
common = actual._git_common_directory(repo)
assert common is not None
controller.verify_pinned_controller(args.pinned_controller, driver_file=__file__, common_dir=common)
result = molt_dev_retire.cleanup_worktree(actual.Git(repo), repo, "origin/main", actual.DEFAULT_IGNORE_GLOBS, force_sha=None)
Path({str(report)!r}).write_text(json.dumps({{
    "physical_cwd": str(physical_cwd), "logical_cwd": str(repo),
    "argv": sys.argv[1:], "remaining_context": args.controller_cwd,
    "selected_temp": str(selected_temp), "temporary_bytes": temporary_bytes.decode("ascii"),
    "result": result, "repo_exists": repo.exists(),
}}), encoding="utf-8")
raise SystemExit(result)
"""
    # Give every imported consumer the same fixture-owned pinned source tree.
    # Replace only the script entrypoint; tools.molt_dev still imports its real
    # implementation, and all source-derived launch directories remain local.
    original_driver = driver.read_text(encoding="utf-8")
    entrypoint = "    raise SystemExit(main(sys.argv[1:]))"
    assert original_driver.count(entrypoint) == 1
    driver.write_text(
        original_driver.replace(entrypoint, textwrap.indent(probe, "    ")),
        encoding="utf-8",
    )
    # Isolate the process-wide cwd transition from pytest's guard threads.
    code = f"""
import os, sys
from pathlib import Path
from types import SimpleNamespace
sys.path[:0] = [{str(cache / "src")!r}, {str(cache)!r}]
from tools import controller_source, molt_dev_controller as controller
os.chdir({str(wt)!r})
assert Path.cwd() == Path({str(wt)!r})
os.environ.update(CARGO_TARGET_DIR="relative-target", CARGO_HOME="relative-cargo-home", TMPDIR="relative-tmp", TMP="relative-tmp", TEMP="relative-tmp")
os.environ["MOLT_SOURCE_ROOT"] = os.path.relpath({str(cache)!r}, Path.cwd())
real_os = controller.os
controller.os = SimpleNamespace(**{{key: getattr(real_os, key) for key in dir(real_os) if key != "name"}}, name="nt")
rc = controller.run_controller(controller_source.Controller({key!r}, Path({str(cache)!r})),
    ["integrate", "--repo", ".", "--marker", "exists:unchanged-relative", "--no-push"], repo=Path("."))
assert Path.cwd() == Path({str(cache)!r})
assert rc == {outcome}
raise SystemExit(0)
"""
    completed = run_guarded_test_process(
        [
            str(venv_python(cache / ".venv")),
            *readonly_bytecode_arguments(cache / ".venv"),
            "-I",
            "-c",
            code,
        ],
        cwd=tmp_path,
        env=ProcessEnvironment(os.environ),
        timeout=PYTHON_IDENTITY_PROBE_TIMEOUT_S,
    )
    assert completed.returncode == 0, completed.stdout + completed.stderr
    observed = json.loads(report.read_text(encoding="utf-8"))
    assert Path(observed["physical_cwd"]) == cache
    assert Path(observed["logical_cwd"]) == wt
    assert observed["remaining_context"] is None
    assert Path(observed["selected_temp"]) == wt / "relative-tmp"
    assert observed["temporary_bytes"] == "logical temporary output"
    assert observed["result"] == outcome
    assert observed["repo_exists"] is (outcome != 0)
    assert wt.exists() is (outcome != 0)
    assert state.read_bytes() == b"independent state"
    # Imported implementation sources supply code, not this fixture's output
    # cwd. Relative selections must never materialize in the proof checkout.
    assert not (REPO_ROOT / "relative-tmp").exists()


@pytest.mark.parametrize("command", [["integrate"], ["queue", "run"]])
@pytest.mark.parametrize(
    "bad",
    [
        "unpinned",
        "relative",
        "missing",
        "missing-field",
        "nonexistent",
        "wrong-driver",
        "relative-repo",
    ],
)
def test_pinned_controller_context_rejects_before_command_selection(
    tmp_path, monkeypatch, command, bad
):
    from tools import molt_dev_controller as controller

    def forbidden(*_args, **_kwargs):
        raise AssertionError("selected command or Git before admitting context")

    monkeypatch.setattr(controller, "runs_from_pinned_controller", forbidden)
    monkeypatch.setattr(molt_dev, "_git_common_directory", forbidden)
    install_module_os_view(monkeypatch, controller, name="nt")
    before = Path.cwd()
    args = [*command, "--repo", "." if bad == "relative-repo" else str(tmp_path)]
    if bad != "unpinned":
        args.extend(["--pinned-controller", "c" * 32])
    if bad != "missing-field":
        args.append("--controller-cwd")
    if bad not in {"missing", "missing-field"}:
        args.append(
            "relative"
            if bad == "relative"
            else str(tmp_path / "absent")
            if bad == "nonexistent"
            else str(tmp_path)
        )
    if bad == "missing":
        with pytest.raises(SystemExit) as caught:
            molt_dev.main(args)
        assert caught.value.code == 2
    else:
        assert molt_dev.main(args) != 0
    assert Path.cwd() == before


def test_controller_parser_defers_temporary_state_selection_until_command_use(tmp_path):
    code = f"""
import sys, tempfile
from pathlib import Path
sys.path[:0] = [{str(REPO_ROOT / "src")!r}, {str(REPO_ROOT)!r}]
def forbidden():
    raise AssertionError("temporary selection before controller context")
tempfile.gettempdir = forbidden
from tools import molt_dev
from tools import molt_dev_detached
parser = molt_dev.build_parser()
parser.parse_args(["difftest", "sample.py"])
parser.parse_args(["integrate", "--repo", {str(tmp_path)!r}, "--dry-run"])
parser.parse_args(["queue", "run", "--repo", {str(tmp_path)!r}])
tempfile.gettempdir = lambda: {str(tmp_path)!r}
assert molt_dev_detached._detached_state_dir("lazy", None) == Path({str(tmp_path)!r}) / "molt_dev_detached" / "lazy"
print("lazy-temporary-state")
"""
    completed = run_guarded_test_process(
        [
            sys.executable,
            *readonly_bytecode_arguments(Path(sys.prefix)),
            "-I",
            "-c",
            code,
        ],
        cwd=tmp_path,
        timeout=60,
    )
    assert completed.returncode == 0, completed.stdout + completed.stderr
    assert completed.stdout.strip() == "lazy-temporary-state"


@pytest.mark.host("posix", "direct POSIX interpreter startup")
def test_detached_observed_pre_ack_death_publishes_failure_before_replacement(
    tmp_path, monkeypatch
):
    from tools.command_execution import CommandExecutor

    original = CommandExecutor.start_owned
    children = []

    def exit_before_ack(self, command, **kwargs):
        child = original(
            self, [sys.executable, "-I", "-S", "-c", "raise SystemExit(17)"], **kwargs
        )
        children.append(child)
        return child

    monkeypatch.setattr(CommandExecutor, "start_owned", exit_before_ack)
    state = tmp_path / "startup-state"
    state.mkdir()
    with pytest.raises(DriverError, match="worker exited 17"):
        detached_execution._detached_daemonize(
            state, [sys.executable, "-c", "pass"], tmp_path, dict(os.environ)
        )
    assert len(children) == 1 and children[0].poll() == 17
    assert (state / "pid").read_text(encoding="utf-8") == str(children[0].pid)
    assert (state / "rc").read_text(encoding="utf-8") == "17"
    with detached_execution._detached_launch_admission(state, replace=True):
        assert list(state.iterdir()) == []


def test_queue_withdraw_closes_pending_requests_only_between_batches(
    drv, origin_and_clone, monkeypatch
):
    from tools import molt_dev_queue as queue

    _origin, work = origin_and_clone
    # A `land` that probed the lock while withdraw held it started no runner,
    # so withdraw starts one while requests remain. Record it; never spawn.
    started = []
    monkeypatch.setattr(
        queue,
        "_start_queue_runner",
        lambda paths, repo, args: started.append(
            (paths, repo, args.remote, args.branch)
        ),
    )
    paths = queue.queue_paths(work)
    first, second, third = (
        queue.enqueue(
            paths, head=f"{index:040x}", worktree=work, branch=f"lane/{index}"
        )
        for index in range(1, 4)
    )
    # A bisection plan from an earlier runner still names the second request.
    queue._write_plan(paths, [[first.id, second.id], [third.id]])

    def withdraw(*request_ids: str) -> int:
        args = drv.build_parser().parse_args(
            ["queue", "withdraw", "--repo", str(work), *request_ids,
             "--reason", "review found defects"]
        )  # fmt: skip
        return args.func(args)

    assert withdraw(second.id, second.id) == EXIT_OK
    assert started == [(paths, work.resolve(), "origin", "main")]
    result = queue.read_result(paths, second.id)
    assert result["status"] == queue.LandingStatus.WITHDRAWN
    assert result["detail"] == "review found defects"
    assert queue.pending(paths) == [first, third]
    assert queue.next_batch(
        paths, queue.pending(paths), order=_code_order([first, third])
    ) == [first]
    assert [row["request"]["id"] for row in queue.queue_activity(paths).recent] == [
        second.id
    ]
    # All or nothing: one unknown id withdraws nothing.
    with pytest.raises(DriverError, match="no-such-request"):
        withdraw(third.id, "no-such-request")
    assert queue.read_result(paths, third.id) is None
    # A runner holds the lock for each batch; nothing is withdrawn under it.
    monkeypatch.setattr(queue, "RUNNER_LOCK_WAIT_S", 0.1)
    handle = drv._try_acquire_file_lock(paths.runner_lock)
    assert handle is not None
    try:
        assert withdraw(third.id) == EXIT_FAIL
    finally:
        drv._release_file_lock(handle)
    assert queue.pending(paths) == [first, third]
    # The last pending requests close; no runner starts for an empty queue.
    started.clear()
    assert withdraw(first.id, third.id) == EXIT_OK
    assert queue.pending(paths) == [] and started == []


def test_a_probe_never_sends_a_runner_away(
    drv: ModuleType, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    import molt.file_locks as file_locks
    from tools import molt_dev_queue as queue

    paths = queue.QueuePaths(tmp_path, tmp_path, tmp_path)
    args = drv.build_parser().parse_args(["queue", "run", "--repo", str(tmp_path)])
    spawned = []
    monkeypatch.setattr(drv, "cmd_detached_run", spawned.append)
    lock = paths.runner_lock
    probe = drv._try_acquire_file_lock(lock, shared=True)
    assert probe is not None
    queue._start_queue_runner(paths, tmp_path, args)
    assert len(spawned) == 1
    real_try = file_locks._try_acquire_file_lock
    attempts = []

    def probe_ends_after_the_first_try(path, **kwargs):
        handle = real_try(path, **kwargs)
        # The patch is process-global: count only the runner lock, so another
        # thread's unrelated lock in this worker cannot add an attempt.
        if Path(path) == lock:
            attempts.append(handle is not None)
            if len(attempts) == 1:
                drv._release_file_lock(probe)
        return handle

    monkeypatch.setattr(
        file_locks, "_try_acquire_file_lock", probe_ends_after_the_first_try
    )
    handle = queue._take_runner_lock(lock)
    assert handle is not None and attempts == [False, True]
    drv._release_file_lock(handle)
    monkeypatch.setattr(file_locks, "_try_acquire_file_lock", real_try)
    # A runner holds it for the whole wait: the next one stands aside.
    monkeypatch.setattr(queue, "RUNNER_LOCK_WAIT_S", 0.1)
    runner = drv._try_acquire_file_lock(lock)
    assert runner is not None
    try:
        queue._start_queue_runner(paths, tmp_path, args)
        assert len(spawned) == 1
        assert queue._take_runner_lock(lock) is None
    finally:
        drv._release_file_lock(runner)


def test_queue_results_read_in_the_order_they_closed(tmp_path, monkeypatch):
    from tools import molt_dev_queue as queue

    paths = queue.QueuePaths(
        tmp_path / "landing-queue", tmp_path / "sandbox", tmp_path / "data/evidence"
    )
    stamps = iter(f"2026-10-21T12:00:0{second}+00:00" for second in (0, 1, 2, 3, 4, 5))
    monkeypatch.setattr(queue, "_now", lambda: next(stamps))
    early, late = (
        queue.enqueue(paths, head=f"{index:040x}", worktree=tmp_path, branch=None)
        for index in (1, 2)
    )
    # A bisected batch closes the later request first.
    queue.record_result(paths, late, status=queue.LandingStatus.LANDED, detail="")
    queue.record_result(paths, early, status=queue.LandingStatus.FAILED, detail="")
    closed = [row["request"]["id"] for row in queue.queue_activity(paths).recent]
    assert closed == [late.id, early.id]
    assert [
        row["request"]["id"] for row in queue.queue_activity(paths, limit=1).recent
    ] == [early.id]


def test_queue_refuses_old_requests_without_removing_them(tmp_path):
    from tools import molt_dev_queue as queue

    paths = queue.QueuePaths(tmp_path, tmp_path / "sandbox", tmp_path / "data/evidence")
    request = queue.enqueue(paths, head="1" * 40, worktree=tmp_path, branch=None)
    path = paths.requests / f"{request.id}.json"
    record = json.loads(path.read_text(encoding="utf-8"))
    assert record["schema"] == "molt.landing-request.v2"
    assert "retire" not in record
    record.update(schema="molt.landing-request.v1", retire=False)
    path.write_text(json.dumps(record), encoding="utf-8")
    before = path.read_bytes()
    with pytest.raises(ValueError, match="preserve it.*runner lock"):
        queue.pending(paths)
    assert path.read_bytes() == before
    assert not paths.results.exists()


def test_land_has_no_optional_retirement_flag(drv):
    with pytest.raises(SystemExit) as error:
        drv.build_parser().parse_args(["land", "--retire"])
    assert error.value.code == 2


@pytest.mark.parametrize(
    "case",
    [
        "missing",
        "missing_parameter",
        "import_error",
        "named",
        "parameter",
        "body_failure",
    ],
)
def test_selected_pytest_nodes_collect_before_build_and_still_execute(
    drv,
    tmp_path,
    case,
):
    from dataclasses import replace

    (tmp_path / "tests").mkdir()
    # This is a real isolated checkout: admit the same repository custody and
    # memory-capacity plugins, rather than faking the canonical pytest option.
    (tmp_path / "pytest.ini").write_text(
        "[pytest]\naddopts = -p molt.pytest_memory_guard_config_plugin "
        "-p molt.pytest_capacity_plugin\nmarkers = excluded: selector control\n",
        encoding="utf-8",
    )
    test_file = tmp_path / "tests/test_selected.py"
    executed = tmp_path / "executed.txt"
    if case == "import_error":
        source = "raise RuntimeError('independent collection import failure')\n"
    else:
        source = (
            "import pytest\nfrom pathlib import Path\n"
            "@pytest.mark.parametrize('value', [1], ids=['space & quote'])\n"
            "def test_one(value):\n"
            f"    Path({str(executed)!r}).write_text('executed', encoding='utf-8')\n"
            f"    assert {case != 'body_failure'!r}\n"
        )
    test_file.write_text(source, encoding="utf-8")
    suffix = {
        "missing": "test_missing",
        "missing_parameter": "test_one[missing]",
        "parameter": "test_one[space & quote]",
    }.get(case, "test_one")
    target = "tests/test_selected.py::" + suffix
    selection = 'm = "not excluded"' if case == "named" else 'k = "one or missing"'
    policy = (
        'always = []\n[[rule]]\nname = "selected"\nglobs = ["source.py"]\n'
        'gates = ["mock-rust-build"]\ntoolchains = ["python"]\n'
        + "pytest_select = [{targets = ["
        + json.dumps(target)
        + "], "
        + selection
        + "}]\n"
    )
    config = GateConfig.parse(policy, "real collection boundary", root=tmp_path)
    gates, _ = config.select(["source.py"])
    assert gates[0].command == "mock-rust-build"
    cohort = next(gate for gate in gates if gate.pytest)
    assert cohort.collection_command is not None
    expected = list(cohort.command)
    expected[expected.index("-n") + 1] = "0"
    expected.append("--collect-only")
    assert list(cohort.collection_command) == expected

    observed = []
    progress = []

    class Progress:
        def emit(self, event, **details):
            progress.append((event, details))

    def execute(command, repo, env, cancelled, streams=None):
        observed.append(command)
        if command == "mock-rust-build":
            assert not executed.exists(), "collection executed test bodies"
            return _gate_outcome(0, "mock Rust completed", "", None)
        # Use real selected Python, pytest and canonical guard. No fake collector
        # verdict, shell parsing, host env mutation, or actual Rust compilation.
        return drv.run_captured_gate(command, repo, env, cancelled, streams)

    runtime = replace(
        _gate_runtime_fixture(
            molt_dev_gates, tmp_path, {}, output_dir=tmp_path / "logs"
        ),
        environments={
            ("python",): GateEnvironment(
                ProcessEnvironment(os.environ).updated(
                    {
                        "MOLT_VENV": sys.prefix,
                        "PYTEST_XDIST_AUTO_NUM_WORKERS": "1",
                        "PYTHONPATH": os.pathsep.join(
                            (str(REPO_ROOT / "src"), str(REPO_ROOT))
                        ),
                    }
                ),
                Path(sys.prefix),
                False,
            )
        },
        run_captured_gate=execute,
        progress=Progress(),
    )
    timings = []
    succeeds = case in {"named", "parameter"}
    if succeeds:
        molt_dev_gates.run_selected_gates(gates, runtime, timings, host_limit=lambda: 1)
    else:
        with pytest.raises(GateFailure):
            molt_dev_gates.run_selected_gates(
                gates, runtime, timings, host_limit=lambda: 1
            )
    assert observed[0] == cohort.collection_command
    collection_failure = case in {"missing", "missing_parameter", "import_error"}
    if collection_failure:
        assert observed == [cohort.collection_command]
        assert not executed.exists() and not timings
        output = "\n".join(
            path.read_text(encoding="utf-8")
            for path in (tmp_path / "logs/collection").glob("*.log")
        )
        assert (
            "independent collection import failure"
            if case == "import_error"
            else "not found"
        ) in output
    else:
        assert observed[:2] == [cohort.collection_command, "mock-rust-build"]
        # The cohort runs as selected, with the executor's explicit worker
        # count. A failing test reruns alone exactly once, serially and by the
        # node ID the real plugin wrote into the real JUnit; a passing cohort
        # runs once.
        launches = observed[2:]
        assert len(launches) == (2 if case == "body_failure" else 1)
        first = _without_report_options(launches[0])
        assert first[:-2] == tuple(cohort.command)
        assert first[-2] == "-n" and int(first[-1]) > 0
        if case == "body_failure":
            retry = _without_report_options(launches[1])
            assert retry[: len(cohort.command)] == tuple(cohort.command)
            assert retry[-2:] == ("-n", "0")
            listed = next(
                part[len("--molt-run-nodes=") :]
                for part in retry
                if part.startswith("--molt-run-nodes=")
            )
            assert json.loads(Path(listed).read_text(encoding="utf-8")) == [
                "tests/test_selected.py::test_one[space & quote]"
            ]
        assert executed.read_text(encoding="utf-8") == "executed"
        # Each run reports its own time, the rerun included.
        assert len(timings) == len(gates) + len(launches) - 1
        assert any(event == "collection_finished" for event, _ in progress)
        assert any(event == "gate_finished" for event, _ in progress)
    # A passing collection cannot conceal the later real assertion failure.
    if case == "body_failure":
        assert progress[-1][1]["returncode"] != 0


def test_file_only_pytest_cohort_keeps_single_execution_without_collection(
    drv, tmp_path
):
    (tmp_path / "tests").mkdir()
    (tmp_path / "tests/test_file.py").write_text(
        "def test_one(): pass\n", encoding="utf-8"
    )
    config = GateConfig.parse(
        'always=[]\n[[rule]]\nname="file"\nglobs=["source.py"]\ngates=[]\n'
        'pytest=["tests/test_file.py"]\ntoolchains=["python"]\n',
        "file-only",
        root=tmp_path,
    )
    gates, _ = config.select(["source.py"])
    assert len(gates) == 1 and gates[0].pytest
    assert gates[0].collection_command is None


def test_merged_pytest_collection_admits_only_explicit_nodes(drv, tmp_path):
    # Synthetic 52-target cohort: 47 whole files and five nodes across two files.
    # Whole-file imports can be expensive or have side effects; they belong only
    # to the later mandatory run, not to named-node admission.
    (tmp_path / "tests").mkdir()
    files = [f"tests/test_file_{index}.py" for index in range(47)]
    nodes = [
        f"tests/test_nodes_{index % 2}.py::test_case_{index}" for index in range(5)
    ]
    for target in [*files, *nodes]:
        (tmp_path / target.split("::", 1)[0]).touch()
    policy = (
        'always=[]\n[[rule]]\nname="merged"\nglobs=["source.py"]\ngates=[]\n'
        + "pytest="
        + json.dumps([*files, *nodes])
        + '\ntoolchains=["python"]\n'
    )
    config = GateConfig.parse(policy, "synthetic mixed cohort", root=tmp_path)
    gates, _ = config.select(["source.py"])
    assert len(gates) == 1
    gate = gates[0]
    assert gate.pytest and gate.toolchains == ("python",)
    assert isinstance(gate.command, tuple)
    assert gate.command[-52:] == tuple([*files, *nodes])
    assert gate.command[:6] == ("python", "-m", "pytest", "-q", "-n", "auto")
    admission = gate.collection_command
    assert admission is not None
    assert admission[:6] == ("python", "-m", "pytest", "-q", "-n", "0")
    assert admission[-6:] == (*nodes, "--collect-only")
    assert not set(files).intersection(admission)
    assert len(admission) == len(gate.command) - len(files) + 1


def test_filtered_pytest_collection_retains_whole_selected_envelope(drv, tmp_path):
    # A selector applies to its whole cohort. Keep this declared envelope intact
    # rather than silently narrowing -k/-m to just its explicit-node members.
    (tmp_path / "tests").mkdir()
    for name in ("tests/test_file.py", "tests/test_nodes.py"):
        (tmp_path / name).touch()
    config = GateConfig.parse(
        'always=[]\n[[rule]]\nname="filtered"\nglobs=["source.py"]\ngates=[]\n'
        'pytest_select=[{targets=["tests/test_file.py", "tests/test_nodes.py::test_one"], '
        'k="one or another"}]\ntoolchains=["python"]\n',
        "filtered mixed cohort",
        root=tmp_path,
    )
    gates, _ = config.select(["source.py"])
    assert len(gates) == 1
    gate = gates[0]
    expected = list(gate.command)
    expected[expected.index("-n") + 1] = "0"
    expected.append("--collect-only")
    assert gate.collection_command == tuple(expected)
    assert tuple(expected[-5:]) == (
        "-k",
        "one or another",
        "tests/test_file.py",
        "tests/test_nodes.py::test_one",
        "--collect-only",
    )


@pytest.mark.parametrize("selector", ["MOLT_VENV", "UV_PROJECT_ENVIRONMENT"])
def test_empty_gate_demand_preserves_explicit_selection_refusal(
    drv, tmp_path, selector
):
    repo = tmp_path / "project"
    repo.mkdir()
    marker = repo / "launched.txt"
    config = GateConfig.parse(
        'always = ["echo forbidden > launched.txt"]\n', "empty demand", root=repo
    )
    gates, _ = config.select(["source.py"])
    environment = _gate_caller_env(tmp_path / "host")
    environment[selector] = str(tmp_path / "missing explicit image")
    with pytest.raises(DriverError):
        config.prepare(
            gates,
            baseline=environment,
            prepare_python=lambda env, needed: drv.prepare_gate_environment(
                repo, env, requires_python=needed
            ),
        )
    assert not marker.exists()
    assert not (repo / ".venv").exists()


def test_transitive_gate_environment_binds_fingerprint_and_rechecks_image(
    drv, tmp_path
):
    from tests.uv_environment_test_support import shared_environment
    from tools.venv_exec import venv_python

    repo = tmp_path / "source"
    repo.mkdir()
    artifacts = tmp_path / "artifacts"
    shared = shared_environment(tmp_path, repo, artifacts)
    environment = _gate_caller_env(tmp_path / "host")
    environment["MOLT_EXT_ROOT"] = str(artifacts)
    policy = """
always = ["python -c pass"]
always_toolchains = ["transitive"]
[[toolchain_policy]]
name = "transitive"
members = ["source-interpreter"]
[[toolchain_policy]]
name = "source-interpreter"
executable = "{python}"
version_args = ["--version"]
version_pattern = '^Python 3\\.'
"""
    config = GateConfig.parse(policy, "transitive environment", root=repo)
    gates, _ = config.select(["source.py"])
    prepared = config.prepare(
        gates,
        baseline=environment,
        prepare_python=lambda env, needed: drv.prepare_gate_environment(
            repo, env, requires_python=needed
        ),
    )
    context = prepared.environments[("transitive",)]
    assert context.python_root == shared and context.managed is True
    expected = venv_python(shared)
    assert prepared.fingerprints["source-interpreter"]["path"] == str(expected)
    assert prepared.fingerprints["source-interpreter"]["path"] != str(
        Path(sys.executable)
    )
    output = tmp_path / "observed.json"
    command = (
        "python",
        "-c",
        "import json,sys;from pathlib import Path;Path(sys.argv[1]).write_text(json.dumps([sys.prefix,sys.pycache_prefix]),encoding='utf-8')",
        str(output),
    )
    assert drv.run_gate(command, repo, context) == 0
    assert json.loads(output.read_text(encoding="utf-8")) == [
        str(shared),
        str(shared.parent / ".bytecode"),
    ]
    # The context is a plan. Remove the environment's interpreter after
    # preparation: the next child must refuse before overwriting output. The
    # environment's directories are sealed; open its scripts directory first.
    mode = expected.parent.stat().st_mode
    expected.parent.chmod(mode | 0o200)
    expected.unlink()
    expected.parent.chmod(mode)
    output.write_text("must survive", encoding="utf-8")
    with pytest.raises(DriverError, match="environment Python not found"):
        drv.run_gate(command, repo, context)
    assert output.read_text(encoding="utf-8") == "must survive"


def test_runtime_only_gate_demand_keeps_target_failure_without_source_image(
    drv, tmp_path, monkeypatch
):
    from tools import proof_plan

    # The target catalog/capture itself has separate real runtime controls.
    # Keep its role literal here so this oracle challenges source-image demand,
    # including a runtime whose name looks like the default Python tool.
    runtime = proof_plan.ToolchainPolicy(
        "python",
        {
            "name": "python",
            "executable": "target-python",
            "python_identity_role": "runtime",
            "version_args": ["--version"],
            "version_pattern": "^ok$",
        },
        tmp_path,
    )
    config = GateConfig.parse(
        'always = ["echo runtime-only"]\nalways_toolchains = ["python"]\n',
        "runtime demand",
        root=tmp_path,
    )
    gates, _ = config.select(["source.py"])
    monkeypatch.setattr(
        proof_plan, "load_toolchain_policies", lambda *args, **kwargs: (runtime,)
    )

    def probe(policy, *, environment, python_executable):
        assert policy.python_identity_role == "runtime"
        assert python_executable is None
        raise OSError("independent target runtime probe failure")

    monkeypatch.setattr(proof_plan, "_version_fingerprint", probe)
    monkeypatch.setattr(
        drv,
        "_resolve_repo_venv",
        lambda *args: pytest.fail("source image selected for target runtime"),
    )
    with pytest.raises(DriverError, match="independent target runtime probe failure"):
        config.prepare(
            gates,
            baseline=_gate_caller_env(tmp_path / "host"),
            prepare_python=lambda env, needed: drv.prepare_gate_environment(
                tmp_path, env, requires_python=needed
            ),
        )
    assert not (tmp_path / ".venv").exists()


@pytest.mark.slow  # 91 s on an 18-core host (2026-11-13)
@pytest.mark.host("posix", "same-PID exec source and image custody")
def test_controller_repins_release_previous_sources(tmp_path: Path) -> None:
    from molt.checkout_state import record_checkout_owner
    from molt.dx import cargo_target_dir_for_artifact_root
    from tests.process_guard_common import run_custody_subject_process

    selected = [
        _controller_source_fixture(tmp_path / "common", key=str(index) * 32)
        for index in range(1, 4)
    ]
    target_owner = tmp_path / "target-owner"
    target_owner.mkdir()
    target = cargo_target_dir_for_artifact_root(
        tmp_path / "artifacts", None, source_root=target_owner
    )
    target.mkdir(parents=True)
    record_checkout_owner(target, owner=target_owner, kind="cargo-target")
    report = tmp_path / "stages.jsonl"
    roots = [str(item.root) for item in selected]
    # Shared Python environments are not checkout state; each stage execs the
    # test interpreter and only controller sources and the target carry custody.
    interpreters = [sys.executable] * 3
    script = f"""
import argparse, json, os, sys, time
from pathlib import Path
sys.path[:0] = [{str(REPO_ROOT / "src")!r}, {str(REPO_ROOT)!r}]
from tools import controller_source, molt_dev_controller as controller
from tools import molt_dev_storage as storage
from molt.checkout_state import checkout_state_retirement
roots = [Path(item) for item in {roots!r}]
interpreters = {interpreters!r}
parser = argparse.ArgumentParser()
parser.add_argument('stage', type=int)
parser.add_argument('--repo')
controller.add_pinned_controller_arguments(parser)
args = parser.parse_args()
packet = args.controller_state_handoff
assert packet is not None
controller.resume_controller_cwd(args, driver_file=__file__)
assert all(not os.get_inheritable(item.fd) for item in packet.descriptors)
assert os.getpid() == int(os.environ['EXPECTED_CONTROLLER_PID'])
with open({str(report)!r}, 'a') as output:
    output.write(json.dumps({{'stage': args.stage, 'pid': os.getpid()}}) + '\\n')
if args.stage < 3:
    next_root = roots[args.stage]
    controller.venv_python = lambda _: Path(interpreters[args.stage])
    controller.run_controller(controller_source.Controller(next_root.name, next_root),
                              [str(args.stage + 1)], repo=Path(args.repo))
    raise AssertionError('POSIX exec returned')
# An independent exclusive admission catches a lost declared input even when
# source locks alone would look correct.
with checkout_state_retirement(Path({str(target)!r})) as available:
    assert not available, 'declared input custody lost'

storage.CONTROLLER_KEEP = 1
storage.CONTROLLER_IDLE_S = 0
storage.retire_idle_controllers(roots[0].parent, current=Path({str(tmp_path)!r}),
                        now=time.time() + 10)
assert not roots[0].exists(), 'controller 1 still retained after two execs'
assert not roots[1].exists(), 'controller 2 still retained after next exec'
assert roots[2].exists(), 'active controller source retired'
"""
    for item in selected:
        item.driver.parent.mkdir()
        item.driver.write_text(script, encoding="utf-8")
    launch = f"""
import os, sys
from pathlib import Path
from tools import controller_source, molt_dev_controller as controller
os.environ['EXPECTED_CONTROLLER_PID'] = str(os.getpid())
controller.venv_python = lambda _: Path({interpreters[0]!r})
controller.run_controller(controller_source.Controller({selected[0].key!r}, Path({roots[0]!r})),
                          ['1'], repo=Path({str(target_owner)!r}))
"""
    env = dict(os.environ)
    env.update(
        CARGO_TARGET_DIR=str(target),
        MOLT_EXT_ROOT=str(tmp_path / "common/artifacts"),
    )
    result = run_custody_subject_process(
        [sys.executable, "-B", "-c", launch],
        cwd=REPO_ROOT,
        env=env,
        capture_output=True,
        text=True,
        timeout=30,
    )
    assert result.returncode == 0, result.stdout + result.stderr
    stages = [
        json.loads(line) for line in report.read_text(encoding="utf-8").splitlines()
    ]
    assert [item["stage"] for item in stages] == [1, 2, 3]
    assert len({item["pid"] for item in stages}) == 1


def test_detached_missing_published_entry_refuses_before_state_mutation(
    tmp_path, monkeypatch
):
    selected = _controller_source_fixture(tmp_path)
    state = tmp_path / "missing-entry-state"
    monkeypatch.setattr(
        type(detached_execution._COMMANDS),
        "start_owned",
        lambda *args, **kwargs: pytest.fail(
            "missing immutable entry launched a process"
        ),
    )
    before = set(tmp_path.rglob("*"))
    with pytest.raises(DriverError, match="detached_execution"):
        detached_execution.launch_detached(
            state,
            ["must-not-run"],
            cwd=selected.root,
            environment=dict(os.environ),
            controller=selected,
        )
    assert not state.exists()
    assert set(tmp_path.rglob("*")) == before, "refusal created state or a launch lock"


@pytest.mark.usefixtures("ample_host_memory")
@pytest.mark.parametrize("cancel", [False, True], ids=["overlap", "cancel"])
def test_cargo_effects_overlap_private_work_and_preserve_writer_exclusion(
    tmp_path, cancel
):
    import threading
    from tools.proof_plan import CargoTargetAccess

    writer_started = threading.Event()
    private_started = threading.Event()
    completed = []
    lease = tmp_path / "shared-target-owner"
    # One rule's writers keep their declared order (a later gate may consume
    # an earlier one's build); isolated work overlaps them.
    gates = [
        SelectedGate(("writer", "first"), ("python", "cargo"), rules=("rule",)),
        SelectedGate(
            ("pytest", "private"),
            ("python", "cargo"),
            pytest=True,
            cargo_target_access=CargoTargetAccess.ISOLATED,
        ),
        SelectedGate(("writer", "last"), ("python", "cargo"), rules=("rule",)),
    ]

    private_runs: list[int] = []

    def run(command, repo, environment, cancelled, streams=None):
        if command[:2] == ("pytest", "private"):
            command = _without_report_options(command)
            assert command[-2] == "-n" and int(command[-1]) > 0
            private_runs.append(1)
            if len(private_runs) > 1:
                # The landing's retry runs the failed gate alone.
                return _gate_outcome(6 if cancel else 0, "", "", None)
            assert writer_started.wait(_HANG_BOUND_S)
            assert lease.exists(), "isolated work waited for shared-target release"
            private_started.set()
            return _gate_outcome(6 if cancel else 0, "", "", None)
        # Exclusive filesystem ownership independently catches overlapping writers.
        with lease.open("x", encoding="utf-8"):
            if command[1] == "first":
                writer_started.set()
                assert private_started.wait(_HANG_BOUND_S)
                if cancel:
                    deadline = time.monotonic() + _HANG_BOUND_S
                    while not cancelled() and time.monotonic() < deadline:
                        threading.Event().wait(0.01)
                    assert cancelled(), (
                        "private failure did not cancel the active writer"
                    )
            completed.append(command[1])
        lease.unlink()
        return _gate_outcome(137 if cancel else 0, "", "", None, cancelled=cancel)

    runtime = _heavy_runtime(molt_dev_gates, tmp_path, gates, run)
    if cancel:
        with pytest.raises(GateFailure, match="exit 6"):
            molt_dev_gates.run_selected_gates(gates, runtime, [], host_limit=lambda: 4)
    else:
        molt_dev_gates.run_selected_gates(gates, runtime, [], host_limit=lambda: 4)
    receipt = json.loads((tmp_path / "receipt.heavy.json").read_text(encoding="utf-8"))
    assert [row["cargo_target_access"] for row in receipt["commands"]] == [
        "shared",
        "isolated",
        "shared",
    ]
    assert [row["dependencies"] for row in receipt["commands"]] == [
        [],
        [],
        ["local.gate.1"],
    ]
    assert completed == (["first"] if cancel else ["first", "last"])
    assert not lease.exists()
    if cancel:
        assert [row["status"] for row in receipt["commands"]] == [
            "cancelled",
            "failure",
            "skipped",
        ]


def test_only_selected_shared_target_effects_admit_shared_output_capacity(tmp_path):
    from tools.proof_plan import CargoTargetAccess

    config = GateConfig.parse("always=[]\n", "effects", root=tmp_path)
    private = SelectedGate(
        ("pytest", "private"),
        ("python", "cargo"),
        pytest=True,
        cargo_target_access=CargoTargetAccess.ISOLATED,
    )
    context = GateEnvironment(
        ProcessEnvironment({"CARGO_TARGET_DIR": str(tmp_path / "shared")}), None, False
    )
    environments = {private.toolchains: context}
    selector = SelectedGate(
        ("python", "tools/check_changed_crate_tests.py"),
        private.toolchains,
        cargo_target_access=CargoTargetAccess.SHARED_CHILD,
    )
    assert selector.shares_cargo_target
    assert config.cargo_outputs(environments, [private, selector]) == {}
    writer = SelectedGate(("cargo", "build"), private.toolchains)
    assert config.cargo_outputs(environments, [private, writer])


@pytest.fixture
def _storage_legacy_roots(tmp_path, monkeypatch):
    monkeypatch.setenv("HOME", str(tmp_path / "home"))
    monkeypatch.setenv("USERPROFILE", str(tmp_path / "home"))
    monkeypatch.setenv("MOLT_TARGET_ROOT", str(tmp_path / "target-root"))


@pytest.mark.usefixtures("developer_host_context", "_storage_legacy_roots")
class TestStorageAuthority:
    def test_unbound_sdk_cache_and_typed_location_share_one_selector(
        self, tmp_path: Path, unbound_checkout_family: None
    ) -> None:
        from molt.default_paths import _default_molt_cache
        from molt.dx import storage_location

        repo, home = tmp_path / "source", tmp_path / "user"
        repo.mkdir()
        _storage_git(repo, "init", "-q")
        environment = {"HOME": str(home), "USERPROFILE": str(home)}
        selected = storage_location(repo, "compile-cache", environment)
        assert selected.rule.volume == "checkout"
        assert selected.path == _default_molt_cache(environ=environment, cwd=repo)
        assert not selected.path.exists()

    def test_artifact_binding_changes_cache_without_moving_installation_home(
        self, tmp_path
    ):
        from molt.default_paths import _default_molt_cache, _default_molt_home
        from molt.dx import set_artifact_root_binding, storage_location

        repo, artifact = tmp_path / "source", tmp_path / "data"
        repo.mkdir()
        artifact.mkdir()
        _storage_git(repo, "init", "-q")
        environment = {
            "HOME": str(tmp_path / "user"),
            "USERPROFILE": str(tmp_path / "user"),
        }
        home = _default_molt_home(environ=environment, cwd=repo)
        home.mkdir(parents=True)
        (home / "installed-signal").write_bytes(b"existing installation")
        set_artifact_root_binding(repo, artifact, environment)
        selected = storage_location(repo, "compile-cache", environment)
        assert selected.rule.volume == "artifact"
        assert selected.path == artifact / ".molt_cache"
        assert selected.path == _default_molt_cache(environ=environment, cwd=repo)
        assert _default_molt_home(environ=environment, cwd=repo) == home
        assert storage_path(repo, "installation", environment) == home
        assert (home / "installed-signal").read_bytes() == b"existing installation"

    def test_materialization_uses_admitted_snapshot_and_preserves_image(
        self, tmp_path, monkeypatch
    ):
        from molt.dx import RunContext

        repo, artifact, image = (
            tmp_path / "source",
            tmp_path / "data",
            tmp_path / "image",
        )
        for root in (repo, artifact, image):
            root.mkdir()
        context = RunContext(repo)
        selected = dict(
            context.canonical_env({"MOLT_EXT_ROOT": str(artifact)}, create_dirs=False)
        )
        selected["UV_PROJECT_ENVIRONMENT"] = str(image)
        selected["PYTHONPYCACHEPREFIX"] = str(image / "bytecode")
        before = dict(selected)
        monkeypatch.setattr(
            RunContext,
            "canonical_env",
            lambda *_a, **_k: pytest.fail("reselected admitted context"),
        )
        context.materialize_environment(selected, protected_python_root=image)
        assert selected == before
        assert not Path(selected["CARGO_TARGET_DIR"]).exists()
        assert not Path(selected["MOLT_DIFF_CARGO_TARGET_DIR"]).exists()
        assert Path(selected["RUFF_CACHE_DIR"]).is_dir()
        assert not (image / "bytecode").exists()
        unused_target = Path(selected["CARGO_TARGET_DIR"])
        unused_target.mkdir(parents=True)
        context.materialize_environment(selected, protected_python_root=image)
        assert not list(unused_target.iterdir())

    def test_retirement_archives_ignored_signal_and_keeps_a_surviving_index(
        self, tmp_path, monkeypatch
    ):
        from tests.tools.test_disk_guard import _registered_worktree_scope
        from tools import molt_dev_retire

        _scope, main, linked = _registered_worktree_scope(tmp_path)
        artifact = tmp_path / "data"
        artifact.mkdir()
        monkeypatch.setenv("MOLT_EXT_ROOT", str(artifact))
        monkeypatch.setattr(molt_dev_retire, "_release_guest_caches", lambda *_: None)
        payload = bytes(range(256)) * 4096
        (linked / "logs/storage").mkdir(parents=True)
        (linked / "logs/storage/proof.bin").write_bytes(payload)
        with checkout_state_use(((linked / "logs/agents", None),), publish=False):
            with pytest.raises(molt_dev.DriverError, match="live state"):
                with molt_dev_retire.prepare_checkout_retirement(linked):
                    pytest.fail("retirement ignored a held registry lease")
        with molt_dev_retire.prepare_checkout_retirement(linked) as finish:
            assert (linked / "logs/storage/proof.bin").read_bytes() == payload
            _storage_git(main, "worktree", "remove", "--force", str(linked))
            finish()
        index = next((main / ".git/molt/retired-evidence").glob("*.json"))
        manifest = json.loads(
            Path(
                json.loads(index.read_text(encoding="utf-8"))["archive_index"]
            ).read_text(encoding="utf-8")
        )
        with tarfile.open(manifest["archive"]) as archive:
            assert archive.extractfile("logs/storage/proof.bin").read() == payload
        assert not linked.exists()

    def test_checkout_retirement_acquires_colliding_package_stripes_once(
        self, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
    ) -> None:
        from molt import checkout_state
        from tests.tools.test_disk_guard import _registered_worktree_scope
        from tools import molt_dev_retire

        _scope, _main, linked = _registered_worktree_scope(tmp_path)
        artifact = tmp_path / "data"
        artifact.mkdir()
        monkeypatch.setenv("MOLT_EXT_ROOT", str(artifact))
        monkeypatch.setattr(checkout_state, "lock_stripe", lambda _key: "abc")
        browser = linked.joinpath(*storage_rule("browser-environment").relative)
        edgebox = linked.joinpath(*storage_rule("edgebox-environment").relative)
        assert checkout_state.checkout_state_lock_paths(browser) == (
            checkout_state.checkout_state_lock_paths(edgebox)
        )

        with checkout_state_use(
            ((browser, None), (edgebox, None)), publish=False
        ) as held:
            assert len(held) == 1
            with pytest.raises(molt_dev.DriverError, match="live state"):
                with molt_dev_retire.prepare_checkout_retirement(linked):
                    pytest.fail("retirement ignored a held package stripe")

        with molt_dev_retire.prepare_checkout_retirement(linked):
            assert linked.is_dir()

    def test_every_class_has_volume_owner_and_closed_retention(self, tmp_path):
        from molt.custody_layout import ExternalProviderRetention

        assert len(set(storage_classes())) == len(storage_classes())
        for kind in storage_classes():
            rule = storage_rule(kind)
            assert rule.owner and rule.volume
            if isinstance(rule.retention, Regenerable):
                assert rule.retention.max_idle_s > 0
                assert rule.retention.max_bytes is None or rule.retention.max_bytes > 0
            else:
                assert isinstance(
                    rule.retention, (DurableEvidence, ExternalProviderRetention)
                )
        with pytest.raises(AssertionError):
            storage_rule("unregistered-state")  # type: ignore[invalid-argument-type]

    def test_supervisor_storage_ignores_guest_cargo_and_declares_retention(
        self, tmp_path
    ):
        from molt.dx import checkout_component, storage_location

        source, guest = tmp_path / "implementation", tmp_path / "guest"
        artifact = tmp_path / "artifact"
        source.mkdir()
        artifact.mkdir()
        environment = {
            "MOLT_EXT_ROOT": str(artifact),
            "CARGO_TARGET_DIR": str(guest / "target"),
        }
        selected = storage_location(source, "proof-supervisor", environment)
        assert selected.path == artifact / "proof-supervisor"
        store = selected.path / checkout_component(source)
        assert selected.rule.volume == "artifact"
        assert selected.rule.retention == Regenerable(30 * 86400.0, None)
        assert not selected.path.exists() and not guest.exists()
        with storage_write_check(source, environment, molt_only=False):
            (store / "custody-cas").mkdir(parents=True)
            (store / "provision.lock").touch()

    def test_shared_provider_inventory_preserves_inputs_and_uses_provider_configuration(
        self, tmp_path, monkeypatch
    ):
        from molt.custody_layout import ExternalProviderRetention

        repo, artifact, home = tmp_path / "repo", tmp_path / "data", tmp_path / "home"
        repo.mkdir()
        artifact.mkdir()
        _storage_git(repo, "init", "-q")
        for name in (".cargo", ".rustup", "npm-custom"):
            (home / name).mkdir(parents=True)
            (home / name / "signal").write_bytes(b"provider-owned input")
        (home / ".npmrc").write_text(f"cache={home / 'npm-custom'}\n", encoding="utf-8")
        monkeypatch.setenv("MOLT_EXT_ROOT", str(artifact))
        monkeypatch.delenv("CARGO_HOME", raising=False)
        monkeypatch.delenv("RUSTUP_HOME", raising=False)
        environment = dict(os.environ)
        row = next(
            row
            for row in molt_dev_storage.inventory(repo, environment)
            if row["class"] == "external-provider"
        )
        assert row["volume"] == "user-home" and row["owner"] == "provider"
        assert isinstance(
            storage_rule("external-provider").retention, ExternalProviderRetention
        )
        providers = {item["provider"]: item for item in row["providers"]}
        assert providers["cargo"]["path"] == str(home / ".cargo")
        assert providers["rustup"]["path"] == str(home / ".rustup")
        if shutil.which("npm"):
            assert providers["npm"]["path"] == str(home / "npm-custom")
        else:
            assert providers["npm"]["status"] == "provider-unavailable"
        for name in (".cargo", ".rustup", "npm-custom"):
            assert (home / name / "signal").read_bytes() == b"provider-owned input"
        selected = RunContext(repo).canonical_env(environment, create_dirs=False)
        assert "CARGO_HOME" not in selected and "RUSTUP_HOME" not in selected
        assert environment == dict(os.environ)
        assert row["bytes"] > 0
        with pytest.raises(StorageWriteError, match="outside the storage authority"):
            with storage_write_check(repo, environment, molt_only=False):
                storage_path(repo, "external-provider", environment)
                (home / "new-molt-owned-file").write_bytes(b"unadmitted")

    def test_write_check_refuses_a_new_unregistered_root_even_on_artifact_volume(
        self, tmp_path
    ):
        repo, artifact = tmp_path / "repo", tmp_path / "data"
        repo.mkdir()
        artifact.mkdir()
        with pytest.raises(StorageWriteError, match="outside the storage authority"):
            with storage_write_check(
                repo, {"MOLT_EXT_ROOT": str(artifact)}, molt_only=False
            ):
                storage_path(
                    repo, "compile-cache", {"MOLT_EXT_ROOT": str(artifact)}
                ).mkdir()
                (artifact / "new-private-cache").mkdir()
        assert not (artifact / "new-private-cache").exists()
        from molt.exact_json import write_exact

        # A scratch override over the real checkout is refused before any
        # write (its durable kinds disagree with the binding), so the atomic
        # writer is checked against the scratch repository.
        with pytest.raises(StorageWriteError, match="outside the storage authority"):
            with storage_write_check(
                repo, {"MOLT_EXT_ROOT": str(artifact)}, molt_only=False
            ):
                write_exact(
                    artifact / "new-private-cache" / "value.json", {"new": "state"}
                )
        # Optional cache handlers cannot swallow a violation and make the gate
        # pass: the bounded first violation also fails at scope closure.
        with pytest.raises(StorageWriteError, match="outside the storage authority"):
            with storage_write_check(
                repo, {"MOLT_EXT_ROOT": str(artifact)}, molt_only=False
            ):
                try:
                    (artifact / "new-private-cache").mkdir()
                except StorageWriteError:
                    pass
        assert not (artifact / "new-private-cache").exists()

    def test_namespace_cleanup_does_not_follow_a_symlink_target(self, tmp_path):
        from molt.dx import StorageWriteClaim

        repo, artifact = tmp_path / "source", tmp_path / "data"
        repo.mkdir()
        artifact.mkdir()
        environment = {"MOLT_EXT_ROOT": str(artifact)}
        admitted = tmp_path / "admitted"
        admitted.mkdir()
        external = tmp_path / "external"
        external.write_bytes(b"host interpreter stand-in")
        link = admitted / "python"
        link.symlink_to(external)
        claim = StorageWriteClaim("scratch", admitted)
        with storage_write_check(repo, environment, molt_only=False, outputs=(claim,)):
            renamed = admitted / "python3"
            link.rename(renamed)
            renamed.unlink()
        assert external.read_bytes() == b"host interpreter stand-in"
        link.symlink_to(external)
        with pytest.raises(StorageWriteError, match="outside the storage authority"):
            with storage_write_check(
                repo, environment, molt_only=False, outputs=(claim,)
            ):
                link.write_bytes(b"must be refused")
        assert external.read_bytes() == b"host interpreter stand-in"

    def test_relative_open_admits_its_dir_fd_base_while_the_checkout_is_cwd(
        self, tmp_path, monkeypatch
    ):
        from molt.dx import StorageWriteClaim

        if os.open not in os.supports_dir_fd:
            pytest.skip("os.open takes no dir_fd on this platform")
        repo, artifact = tmp_path / "source", tmp_path / "data"
        admitted, outside = tmp_path / "admitted", tmp_path / "outside"
        for directory in (repo, artifact, admitted, outside):
            directory.mkdir()
        environment = {"MOLT_EXT_ROOT": str(artifact)}
        claim = StorageWriteClaim("scratch", admitted)
        create = os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW
        directory_flags = os.O_RDONLY | os.O_DIRECTORY
        # The open audit event reports only the relative name. The checkout as
        # cwd must not be mistaken for the descriptor's directory.
        monkeypatch.chdir(REPO_ROOT)
        base = os.open(admitted, directory_flags)
        try:
            with storage_write_check(
                repo, environment, molt_only=False, outputs=(claim,)
            ):
                os.close(os.open("00", create, 0o644, dir_fd=base))
                with open(
                    "01",
                    "w",
                    encoding="utf-8",
                    opener=lambda name, flags: os.open(name, flags, dir_fd=base),
                ) as stream:
                    stream.write("admitted")
        finally:
            os.close(base)
        assert sorted(path.name for path in admitted.iterdir()) == ["00", "01"]
        assert not (REPO_ROOT / "00").exists() and not (REPO_ROOT / "01").exists()

        # A descriptor into an unadmitted directory places the name outside
        # every possible base: refused before the file exists.
        foreign = os.open(outside, directory_flags)
        try:
            with pytest.raises(
                StorageWriteError, match="outside the storage authority"
            ):
                with storage_write_check(
                    repo, environment, molt_only=False, outputs=(claim,)
                ):
                    os.close(os.open("00", create, 0o644, dir_fd=foreign))
            # Events that report their dir_fd keep exact attribution, even
            # while an admitted directory is open as a possible base.
            base = os.open(admitted, directory_flags)
            try:
                with pytest.raises(
                    StorageWriteError, match="outside the storage authority"
                ):
                    with storage_write_check(
                        repo, environment, molt_only=False, outputs=(claim,)
                    ):
                        os.mkdir("made", dir_fd=foreign)
            finally:
                os.close(base)
        finally:
            os.close(foreign)
        assert list(outside.iterdir()) == []

        # A cwd-relative write stays attributed to the cwd.
        monkeypatch.chdir(outside)
        with pytest.raises(StorageWriteError, match="outside the storage authority"):
            with storage_write_check(
                repo, environment, molt_only=False, outputs=(claim,)
            ):
                Path("stray").write_text("refused", encoding="utf-8")
        assert list(outside.iterdir()) == []

    def test_a_grant_extends_the_active_check_for_its_scope_only(self, tmp_path):
        from molt.dx import StorageWriteClaim, grant_storage_writes

        repo, artifact, fixture = (
            tmp_path / "source",
            tmp_path / "data",
            tmp_path / "fixture",
        )
        for directory in (repo, artifact, fixture):
            directory.mkdir()
        environment = {"MOLT_EXT_ROOT": str(artifact)}
        with pytest.raises(StorageWriteError, match="outside the storage authority"):
            with storage_write_check(repo, environment, molt_only=False):
                with grant_storage_writes(StorageWriteClaim("temporary", fixture)):
                    (fixture / "granted").write_text("ok", encoding="utf-8")
                    with pytest.raises(StorageWriteError):
                        (tmp_path / "beside").write_text("x", encoding="utf-8")
                (fixture / "after-scope").write_text("x", encoding="utf-8")
        assert sorted(path.name for path in fixture.iterdir()) == ["granted"]
        assert not (tmp_path / "beside").exists()

    def test_heavy_repository_state_projects_to_artifact_volume(self, tmp_path):
        repo, artifact = tmp_path / "molt-src", tmp_path / "data"
        repo.mkdir()
        artifact.mkdir()
        _storage_git(repo, "init", "-q")
        env = {"MOLT_EXT_ROOT": str(artifact)}
        for kind in (
            "controllers",
            "landing-sandbox",
            "lane-evidence",
            "integration-receipts",
        ):
            assert storage_path(repo, kind, env).is_relative_to(artifact)
            assert not storage_path(repo, kind, env).is_relative_to(repo)
        assert storage_path(repo, "coordination", env) == repo / "logs/agents"

    def test_durable_state_ignores_no_binding_but_refuses_a_disagreeing_override(
        self, tmp_path: Path
    ) -> None:
        # 2026-11-04: a sandbox's MOLT_EXT_ROOT moved 240 lane-evidence
        # archives into a scratch tree that was later deleted.
        from molt.dx import DxConfigError, set_artifact_root_binding

        repo, bound, scratch = (
            tmp_path / "molt-src",
            tmp_path / "data",
            tmp_path / "scratch-ext",
        )
        for directory in (repo, bound, scratch):
            directory.mkdir()
        _storage_git(repo, "init", "-q")
        set_artifact_root_binding(repo, bound, {})
        durable = (
            "controllers",
            "landing-sandbox",
            "lane-evidence",
            "integration-receipts",
        )
        for kind in durable:
            assert storage_path(repo, kind, {}).is_relative_to(bound)
            assert storage_path(
                repo, kind, {"MOLT_EXT_ROOT": str(bound)}
            ).is_relative_to(bound)
            with pytest.raises(DxConfigError, match="disagrees with the repository's"):
                storage_path(repo, kind, {"MOLT_EXT_ROOT": str(scratch)})
        # Regenerable scratch still follows the process override.
        assert storage_path(
            repo, "scratch", {"MOLT_EXT_ROOT": str(scratch)}
        ).is_relative_to(scratch)

    def test_controller_placement_uses_common_git_binding_with_separate_git_metadata(
        self,
        tmp_path,
    ):
        from molt.dx import artifact_root, set_artifact_root_binding
        from tools.controller_source import RECORD_NAME, controllers_root

        repo, common, artifact = (
            tmp_path / "source",
            tmp_path / "metadata/git",
            tmp_path / "data",
        )
        repo.mkdir()
        common.parent.mkdir()
        artifact.mkdir()
        _storage_git(repo, "init", "-q", "--separate-git-dir", str(common))
        set_artifact_root_binding(repo, artifact, {})
        root = controllers_root(common)
        assert root.is_relative_to(artifact)
        # Every launch of the archive reads its repository's binding, before
        # the environment's list (2026-12-25: 31 s for each guarded command).
        controller = root / ("a" * 32)
        controller.mkdir(parents=True)
        (controller / RECORD_NAME).write_text(
            json.dumps({"common_dir": str(common)}), encoding="utf-8"
        )
        listed = tmp_path / "listed"
        listed.mkdir()
        env = {"MOLT_EXTERNAL_ARTIFACT_ROOTS": str(listed)}
        assert artifact_root(controller, env, prefer_external=True) == artifact

    def test_isolated_linked_coordination_locks_stay_inside_common_git(self, tmp_path):
        from molt.checkout_state import checkout_state_lock_paths

        repo, common, linked = (
            tmp_path / "source",
            tmp_path / "metadata/git",
            tmp_path / "linked",
        )
        repo.mkdir()
        common.parent.mkdir()
        _storage_git(repo, "init", "-q", "--separate-git-dir", str(common))
        _storage_git(
            repo,
            "-c",
            "user.name=Storage",
            "-c",
            "user.email=storage@example.invalid",
            "commit",
            "--allow-empty",
            "-qm",
            "initial",
        )
        _storage_git(repo, "worktree", "add", "-qb", "linked", str(linked))
        registry = linked / "logs/agents"
        locks = checkout_state_lock_paths(registry)
        assert locks and all(path.is_relative_to(common / "molt") for path in locks)
        with checkout_state_use(((registry, None),), publish=False):
            assert all(path.is_file() for path in locks)
        assert not (common.parent / "target").exists()
        assert not (linked / "target").exists()

    def test_compaction_preserves_binary_signal_and_an_independent_recovery_index(
        self, tmp_path
    ):
        source = tmp_path / "root-volume" / "lane"
        source.mkdir(parents=True)
        payload = bytes(range(256)) * 8192
        (source / "binary.bin").write_bytes(payload)
        (source / "coordination.json").write_text('{"status":"done"}', encoding="utf-8")
        archive = compact_evidence(
            source,
            tmp_path / "data" / "evidence",
            kind="lane-evidence",
            keep=[Path("coordination.json")],
        )
        assert (source / "coordination.json").read_text(
            encoding="utf-8"
        ) == '{"status":"done"}'
        assert not (source / "binary.bin").exists()
        index = json.loads((source / "storage-index.json").read_text(encoding="utf-8"))
        assert (
            index["archive_sha256"] == hashlib.sha256(archive.read_bytes()).hexdigest()
        )
        with tarfile.open(archive) as stream:
            assert stream.extractfile("binary.bin").read() == payload
        assert archive.with_suffix(".index.json").is_file()
        (source / "new-signal").write_bytes(b"second compaction")
        newer = compact_evidence(
            source, tmp_path / "data/evidence", kind="lane-evidence"
        )
        latest = json.loads(
            newer.with_suffix(".index.json").read_text(encoding="utf-8")
        )
        assert latest["previous_index"] == str(archive.with_suffix(".index.json"))
        with tarfile.open(archive) as stream:
            assert stream.extractfile("binary.bin").read() == payload
        with pytest.raises(ValueError, match="durable"):
            molt_dev_storage.retire_regenerable(
                [source], kind="lane-evidence", now=time.time(), apply=True
            )

    @pytest.mark.host("posix", "POSIX directory seals")
    def test_archival_unseals_only_owned_directories_and_keeps_recovery_indices(
        self, tmp_path
    ):
        source = tmp_path / "source"
        sealed = source / "sealed"
        sealed.mkdir(parents=True)
        external = tmp_path / "external"
        external.write_bytes(b"shared sealed input")
        external.chmod(0o444)
        os.link(external, sealed / "hardlink")
        (sealed / "symlink").symlink_to(external)
        sealed.chmod(0o555)
        archive = compact_evidence(source, tmp_path / "archives", kind="diagnostics")
        assert not sealed.exists()
        assert external.read_bytes() == b"shared sealed input"
        assert external.stat().st_mode & 0o777 == 0o444
        with tarfile.open(archive) as stream:
            assert (
                stream.extractfile("sealed/hardlink").read() == b"shared sealed input"
            )
            assert stream.getmember("sealed/symlink").linkname == str(external)
        index = source / "storage-index.json"
        original = index.read_bytes()
        with pytest.raises(ValueError, match="recovery index"):
            compact_evidence(index, tmp_path / "archives", kind="diagnostics")
        assert index.read_bytes() == original

    @pytest.mark.parametrize("kind", ["scratch-evidence"])
    def test_failure_evidence_cannot_enter_regenerable_retirement(self, tmp_path, kind):
        payload = tmp_path / "provider-failure"
        payload.mkdir()
        signal = payload / "crash.bin"
        signal.write_bytes(b"unique crash signal")
        with pytest.raises(ValueError, match="durable"):
            molt_dev_storage.retire_regenerable(
                [payload], kind=kind, now=time.time(), apply=True
            )
        assert signal.read_bytes() == b"unique crash signal"

    def test_last_use_budget_never_retires_a_held_cache(self, tmp_path):
        from molt.checkout_state import materialize_provider_cache, _state_metadata_root

        root = tmp_path / ".ruff-cache"
        materialize_provider_cache(root, kind="ruff-cache")
        (root / "entry").write_bytes(b"cache")
        old = time.time() - 40 * 86400
        for path in [root, root / "entry", *_state_metadata_root(root).iterdir()]:
            os.utime(path, (old, old))
        with checkout_state_use(((root, None),), publish=False):
            result = molt_dev_storage.retire_regenerable(
                [root], kind="ruff-cache", now=time.time(), apply=True
            )
            assert result[0]["action"] == "state-in-use"
            assert (root / "entry").read_bytes() == b"cache"
        result = molt_dev_storage.retire_regenerable(
            [root], kind="ruff-cache", now=time.time(), apply=True
        )
        assert result[0]["action"] == "retire" and not root.exists()

    def test_read_use_keeps_old_cache_without_a_payload_write(self, tmp_path):
        from molt.checkout_state import materialize_provider_cache, _state_metadata_root

        root = tmp_path / ".ruff-cache"
        materialize_provider_cache(root, kind="ruff-cache")
        (root / "entry").write_bytes(b"cache")
        old = time.time() - 40 * 86400
        os.utime(root / "entry", (old, old))
        os.utime(root, (old, old))
        for path in _state_metadata_root(root).iterdir():
            os.utime(path, (old, old))
        with checkout_state_use(((root, None),)):
            pass
        result = molt_dev_storage.retire_regenerable(
            [root], kind="ruff-cache", now=time.time(), apply=True
        )
        assert result[0]["action"] == "within-budget" and root.exists()

    def test_byte_budget_discards_least_recent_use_first(self, tmp_path, monkeypatch):
        from molt.checkout_state import materialize_provider_cache, _state_metadata_root

        roots = [tmp_path / str(index) / ".ruff-cache" for index in range(3)]
        now = time.time()
        for index, root in enumerate(roots):
            materialize_provider_cache(root, kind="ruff-cache")
            (root / "entry").write_bytes(b"cache" * 2048)
            for path in [root, root / "entry", *_state_metadata_root(root).iterdir()]:
                os.utime(path, (now - (index + 1) * 86400,) * 2)
        one = sum(
            getattr(path.stat(), "st_blocks", path.stat().st_size // 512) * 512
            for path in [roots[0], roots[0] / "entry"]
        )
        monkeypatch.setattr(
            molt_dev_storage,
            "storage_rule",
            lambda _: StorageRule(
                "artifact",
                "ruff",
                (".ruff-cache",),
                Regenerable(30 * 86400, 2 * one, 1),
                admission="build-headroom",
            ),
        )
        rows = molt_dev_storage.retire_regenerable(
            [*roots, roots[0]], kind="ruff-cache", now=now, apply=True
        )
        assert len(rows) == len(roots)
        assert roots[0].is_dir() and roots[1].is_dir() and not roots[2].exists()
        assert [row["path"] for row in rows if row["action"] == "retire"] == [
            str(roots[2])
        ]

    def test_cache_materialization_never_adopts_unknown_preimage(self, tmp_path):
        from molt.checkout_state import materialize_provider_cache, read_checkout_owner

        root = tmp_path / ".ruff-cache"
        root.mkdir()
        (root / "unknown").write_bytes(b"preserve signal")
        materialize_provider_cache(root, kind="ruff-cache")
        assert read_checkout_owner(root) is None
        rows = molt_dev_storage.retire_regenerable(
            [root], kind="ruff-cache", now=time.time() + 40 * 86400, apply=True
        )
        assert rows[0]["action"] == "unproven-preimage"
        assert (root / "unknown").read_bytes() == b"preserve signal"

    @pytest.mark.parametrize("cross_volume", [False, True])
    def test_registered_clean_sandbox_relocation_preserves_git_and_bytes(
        self, tmp_path, monkeypatch, cross_volume
    ):
        # This case observes relocation, not unbound host placement. Its real
        # native Git children must retain fixture artifact custody after the
        # class's developer-host fixture clears the session environment.
        command_artifacts = tmp_path / "command-artifacts"
        command_artifacts.mkdir()
        monkeypatch.setenv("MOLT_EXT_ROOT", str(command_artifacts))
        repo, source, destination = (
            tmp_path / "repo",
            tmp_path / "sandbox",
            tmp_path / "data/sandbox",
        )
        repo.mkdir()
        _storage_git(repo, "init", "-q")
        _storage_git(repo, "config", "user.email", "fixture@example.invalid")
        _storage_git(repo, "config", "user.name", "Fixture")
        payload = bytes(range(256)) * 4096
        (repo / "tracked").write_bytes(payload)
        _storage_git(repo, "add", "--", "tracked")
        _storage_git(repo, "commit", "-qm", "sandbox source")
        _storage_git(repo, "worktree", "add", "--detach", str(source))
        if cross_volume:
            original_stat = Path.stat

            def different_device(path, *args, **kwargs):
                result = original_stat(path, *args, **kwargs)
                if path == source and kwargs.get("follow_symlinks", True):
                    fields = list(result)
                    fields[2] += 1
                    return os.stat_result(fields)
                return result

            monkeypatch.setattr(Path, "stat", different_device)
        assert molt_dev_storage._move_sandbox(repo, source, destination) == (
            "moved-across-volumes" if cross_volume else "moved"
        )
        assert not source.exists() and (destination / "tracked").read_bytes() == payload
        assert _storage_git(destination, "status", "--porcelain").strip() == ""
        assert str(destination) in _storage_git(repo, "worktree", "list", "--porcelain")
        if cross_volume:
            index = json.loads(
                source.with_name(source.name + ".storage-index.json").read_text(
                    encoding="utf-8"
                )
            )
            assert index["files"]["tracked"][2] == hashlib.sha256(payload).hexdigest()

    def test_uv_use_metadata_does_not_modify_provider_cache(self, tmp_path):
        root = tmp_path / ".uv-cache"
        root.mkdir()
        (root / "CACHEDIR.TAG").write_text("provider-owned", encoding="utf-8")
        before = {path.name: path.read_bytes() for path in root.iterdir()}
        with checkout_state_use(((root, None),)):
            pass
        assert {path.name: path.read_bytes() for path in root.iterdir()} == before

    def test_evidence_admission_failure_keeps_all_source_bytes(
        self, tmp_path, monkeypatch
    ):
        from molt import disk_capacity

        source = tmp_path / "evidence"
        source.mkdir()
        (source / "payload").write_bytes(b"irreplaceable signal")
        monkeypatch.setattr(disk_capacity, "_default_measure_free_bytes", lambda _: 0)
        monkeypatch.setattr(disk_capacity, "_darwin_important_usage_bytes", lambda _: 0)
        with pytest.raises(disk_capacity.DiskCapacityError):
            compact_evidence(source, tmp_path / "data/archive", kind="lane-evidence")
        assert (source / "payload").read_bytes() == b"irreplaceable signal"
        assert not (source / "storage-index.json").exists()

    @pytest.mark.parametrize("apply", [False, True])
    def test_live_landing_blocks_sandbox_migration_and_dry_run_is_read_only(
        self, tmp_path, monkeypatch, apply
    ):
        repo, artifact = tmp_path / "molt-src", tmp_path / "data"
        repo.mkdir()
        artifact.mkdir()
        _storage_git(repo, "init", "-q")
        sandbox = repo / ".git/molt/landing-sandbox"
        sandbox.mkdir(parents=True)
        (sandbox / "signal").write_bytes(b"live landing")
        monkeypatch.setenv("MOLT_EXT_ROOT", str(artifact))
        lock_path = repo / ".git/molt/landing-queue/runner.lock"
        lock = _try_acquire_file_lock(lock_path)
        assert lock is not None
        try:
            rows = molt_dev_storage.migrate(repo, os.environ, apply=apply)
            row = next(row for row in rows if row["source"] == str(sandbox))
            assert row["status"] == "live-lock"
            assert (sandbox / "signal").read_bytes() == b"live landing"
            assert not storage_path(repo, "landing-sandbox").exists()
        finally:
            _release_file_lock(lock)

    def test_default_cache_uses_the_family_binding_without_an_environment_override(
        self,
        tmp_path: Path,
        unbound_checkout_family: None,
    ) -> None:
        from molt.default_paths import _default_molt_cache
        from molt.dx import set_artifact_root_binding, DxConfigError

        repo, artifact = tmp_path / "repo", tmp_path / "data"
        repo.mkdir()
        artifact.mkdir()
        _storage_git(repo, "init", "-q")
        env = {"HOME": str(tmp_path / "home")}
        assert (
            _default_molt_cache(environ=env, cwd=repo / "src")
            == tmp_path / "home/.cache/molt"
        )
        set_artifact_root_binding(repo, artifact, env)
        assert (
            _default_molt_cache(environ=env, cwd=repo / "src")
            == artifact / ".molt_cache"
        )
        # A missing selected volume fails instead of redirecting new writes home.
        artifact.rmdir()
        from molt.default_paths import _default_user_state_cached

        _default_user_state_cached.cache_clear()
        with pytest.raises(DxConfigError, match="artifact"):
            _default_molt_cache(environ=env, cwd=repo / "src")

    def test_auxiliary_retention_shares_daily_admission(self, tmp_path, monkeypatch):
        from tools import disk_guard

        calls = []
        monkeypatch.setattr(disk_guard, "collect", lambda **_: [])
        for _ in range(2):
            disk_guard.collect_due(root=tmp_path, env={}, auxiliary=calls.append)
        assert calls == [frozenset()]

    @pytest.mark.parametrize("ambient_temp", [False, True])
    def test_landing_gate_environment_carries_the_canonical_run_context(
        self, tmp_path, monkeypatch, ambient_temp
    ):
        repo, artifact = tmp_path / "molt-src", tmp_path / "data"
        repo.mkdir()
        artifact.mkdir()
        _storage_git(repo, "init", "-q")
        for key in (
            "UV_CACHE_DIR",
            "MOLT_CACHE",
            "PIP_CACHE_DIR",
            "RUFF_CACHE_DIR",
            "TMPDIR",
            "TMP",
            "TEMP",
            "UV_PROJECT_ENVIRONMENT",
            "MOLT_VENV",
        ):
            monkeypatch.delenv(key, raising=False)
        monkeypatch.setenv("MOLT_EXT_ROOT", str(artifact))
        if ambient_temp:
            old_temp = tmp_path / "system-temp"
            old_temp.mkdir()
            for key in ("TMPDIR", "TMP", "TEMP"):
                monkeypatch.setenv(key, str(old_temp))
        expected = RunContext(repo).canonical_env(
            os.environ, create_dirs=False, force_default_keys=("TMPDIR", "TMP", "TEMP")
        )
        dry = molt_dev.gate_environment(
            repo, session_id="storage-proof", create_dirs=False
        )
        assert not Path(dry["RUFF_CACHE_DIR"]).exists()
        actual = molt_dev.gate_environment(repo, session_id="storage-proof")
        from molt.checkout_state import read_checkout_owner

        assert read_checkout_owner(Path(actual["RUFF_CACHE_DIR"])).kind == "ruff-cache"
        for key in (
            "UV_CACHE_DIR",
            "MOLT_CACHE",
            "PIP_CACHE_DIR",
            "RUFF_CACHE_DIR",
            "TMPDIR",
            "TMP",
            "TEMP",
        ):
            assert actual[key] == expected[key]
            assert Path(actual[key]).is_relative_to(artifact)
        result = run_guarded_test_process(
            [
                sys.executable,
                "-B",
                "-c",
                "import tempfile; print(tempfile.gettempdir())",
            ],
            cwd=REPO_ROOT,
            env=actual,
        )
        assert result.returncode == 0, result.stderr
        assert result.stdout.strip() == actual["TMPDIR"]

    def test_already_moved_integrator_payload_is_accepted_without_rearchiving(
        self, tmp_path, monkeypatch
    ):
        repo, artifact = tmp_path / "molt-src", tmp_path / "data"
        repo.mkdir()
        artifact.mkdir()
        _storage_git(repo, "init", "-q")
        monkeypatch.setenv("MOLT_EXT_ROOT", str(artifact))
        task = repo / "logs/agents/old-task"
        task.mkdir(parents=True)
        moved = artifact / "evidence/lanes/molt-src/old-task"
        moved.mkdir(parents=True)
        (moved / "payload").write_bytes(b"previously moved")
        (task / "MOVED.txt").write_text(
            f"2026-10-29 integrator: payload moved off the root volume\n{moved}\nfollowing HF-582's lane-payload placement; records and reports stay here.\n  payload\n",
            encoding="utf-8",
        )
        rows = molt_dev_storage.migrate(repo, os.environ, apply=True)
        row = next(row for row in rows if row["source"] == str(task))
        assert row["status"] == "already-moved" and row["destination"] == str(moved)
        assert (moved / "payload").read_bytes() == b"previously moved"
        assert not (task / "storage-index.json").exists()
        (moved / "payload").unlink()
        row = next(
            row
            for row in molt_dev_storage.migrate(repo, os.environ, apply=False)
            if row["source"] == str(task)
        )
        assert (
            row["status"] == "kept" and row["reason"] == "incomplete MOVED.txt payload"
        )

    def test_legacy_temp_retention_archives_idle_signal_and_preserves_read_use_and_locks(
        self, tmp_path, monkeypatch
    ):
        repo, artifact, temporary = (
            tmp_path / "molt-src",
            tmp_path / "data",
            tmp_path / "host-temp",
        )
        for path in (repo, artifact, temporary):
            path.mkdir()
        _storage_git(repo, "init", "-q")
        monkeypatch.setenv("MOLT_EXT_ROOT", str(artifact))
        old = time.time() - 2 * 86400
        for name in ("idle", "read", "locked", "empty"):
            root = temporary / f"molt-cache-test-{name}"
            root.mkdir()
            (root / "payload").write_bytes(b"legacy signal")
            for path in (root / "payload", root):
                os.utime(path, (old, old))
        empty = temporary / "molt-cache-test-empty"
        (empty / "payload").unlink()
        os.utime(empty, (old, old))
        read = temporary / "molt-cache-test-read/payload"
        os.utime(read, (time.time(), old))
        locked = temporary / "molt-cache-test-locked"
        lock = _try_acquire_file_lock(locked / "writer.lock")
        assert lock is not None
        for path in (locked / "writer.lock", locked):
            os.utime(path, (old, old))
        try:
            rows = molt_dev_storage.migrate(
                repo, os.environ, apply=True, legacy_temp=temporary
            )
        finally:
            _release_file_lock(lock)
        by_name = {Path(row["source"]).name: row for row in rows}
        retired = by_name["molt-cache-test-idle"]
        assert (
            retired["kind"] == "replaced-temporary" and retired["status"] == "compacted"
        )
        with tarfile.open(retired["archive"]) as archive:
            assert archive.extractfile("payload").read() == b"legacy signal"
        assert Path(retired["index"]).is_file()
        assert not (temporary / "molt-cache-test-idle").exists()
        assert by_name["molt-cache-test-empty"]["status"] == "compacted"
        assert not empty.exists()
        assert by_name["molt-cache-test-read"]["status"] == "kept"
        assert by_name["molt-cache-test-locked"]["status"] == "kept"
        assert (
            read.read_bytes() == (locked / "payload").read_bytes() == b"legacy signal"
        )
        again = molt_dev_storage.migrate(
            repo, os.environ, apply=False, legacy_temp=temporary
        )
        assert not any(
            Path(row["source"]).name == "molt-cache-test-idle" for row in again
        )

    @pytest.mark.parametrize("late_signal", [False, True])
    def test_replaced_sandbox_retires_registration_only_after_recoverable_archive(
        self, tmp_path, monkeypatch, late_signal
    ):
        repo, artifact = tmp_path / "molt-src", tmp_path / "data"
        repo.mkdir()
        artifact.mkdir()
        _storage_git(repo, "init", "-q")
        _storage_git(
            repo,
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--allow-empty",
            "-qm",
            "initial",
        )
        source = repo / ".git/molt/landing-sandbox"
        _storage_git(repo, "worktree", "add", "--detach", str(source))
        (source / "proof-receipts").mkdir()
        (source / "proof-receipts/proof.bin").write_bytes(b"preserved landing proof")
        exclude = repo / ".git/info/exclude"
        exclude.write_text("proof-receipts/\n", encoding="utf-8")
        monkeypatch.setenv("MOLT_EXT_ROOT", str(artifact))
        old = time.time() - 2 * 86400
        for path in [*source.rglob("*"), source]:
            os.utime(path, (old, old))
        if late_signal:
            compact = molt_dev_storage.compact_evidence

            def write_after_archival(*args, **kwargs):
                archive = compact(*args, **kwargs)
                (source / "proof-receipts/late.bin").write_bytes(
                    b"new signal after archive"
                )
                return archive

            monkeypatch.setattr(
                molt_dev_storage, "compact_evidence", write_after_archival
            )
            with pytest.raises(DriverError, match="sandbox changed after archival"):
                molt_dev_storage.migrate(repo, os.environ, apply=True)
            assert (
                source / "proof-receipts/late.bin"
            ).read_bytes() == b"new signal after archive"
            assert str(source) in _storage_git(repo, "worktree", "list", "--porcelain")
            return
        rows = molt_dev_storage.migrate(repo, os.environ, apply=True)
        row = next(row for row in rows if row["source"] == str(source))
        assert (
            row["kind"] == "replaced-git-landing-sandbox"
            and row["status"] == "archived-and-retired-worktree"
        )
        assert not source.exists()
        assert str(source) not in _storage_git(repo, "worktree", "list", "--porcelain")
        index = next((repo / ".git/molt/retired-evidence").glob("*.json"))
        manifest = json.loads(
            Path(
                json.loads(index.read_text(encoding="utf-8"))["archive_index"]
            ).read_text(encoding="utf-8")
        )
        with tarfile.open(manifest["archive"]) as archive:
            assert (
                archive.extractfile("proof-receipts/proof.bin").read()
                == b"preserved landing proof"
            )

    @pytest.mark.parametrize("directory_target", [False, True])
    def test_ignored_provider_link_is_archived_as_a_namespace_entry(
        self, tmp_path, monkeypatch, directory_target
    ):
        from tools import molt_dev_lanes

        repo, artifact, provider = (
            tmp_path / "molt-src",
            tmp_path / "data",
            tmp_path / "shared-provider",
        )
        for path in (repo, artifact, provider):
            path.mkdir()
        _storage_git(repo, "init", "-q")
        (repo / ".git/info/exclude").write_text("provider-alias\n", encoding="utf-8")
        credential = provider / "credential"
        credential.write_bytes(b"provider owned secret")
        target = provider if directory_target else credential
        link = repo / "provider-alias"
        try:
            link.symlink_to(target, target_is_directory=directory_target)
        except OSError as exc:
            pytest.skip(f"host cannot create the selected symlink: {exc}")
        monkeypatch.setenv("MOLT_EXT_ROOT", str(artifact))
        with pytest.raises(ValueError, match="link or junction"):
            compact_evidence(link, artifact / "must-not-adopt", kind="lane-evidence")
        rows = molt_dev_storage.harvest_lane_payload(
            repo, "lane-storage", ["provider-alias"], os.environ
        )
        assert len(rows) == 1
        with tarfile.open(rows[0]["archive"]) as archive:
            member = archive.getmember("provider-alias")
            assert member.issym() and member.linkname == str(target)
        assert not os.path.lexists(link)
        assert credential.read_bytes() == b"provider owned secret"
        assert set(provider.iterdir()) == {credential}
        index = json.loads(Path(rows[0]["index"]).read_text(encoding="utf-8"))
        assert index["source"] == str(link)
        assert not molt_dev_lanes._unharvested_ignored_paths(molt_dev.Git(repo))[1]
        assert _storage_git(repo, "status", "--porcelain") == ""

    def test_migration_keeps_a_provider_link_at_an_old_molt_cache_coordinate(
        self, tmp_path, monkeypatch
    ):
        repo, artifact, provider = (
            tmp_path / "molt-src",
            tmp_path / "data",
            tmp_path / "home/.cargo",
        )
        for path in (repo, artifact, provider):
            path.mkdir(parents=True)
        _storage_git(repo, "init", "-q")
        credential = provider / "credential"
        credential.write_bytes(b"provider input")
        old_cache = tmp_path / "home/.cache/molt"
        old_cache.parent.mkdir()
        old_cache.symlink_to(provider, target_is_directory=True)
        monkeypatch.setenv("MOLT_EXT_ROOT", str(artifact))
        rows = molt_dev_storage.migrate(repo, os.environ, apply=True)
        row = next(row for row in rows if row["source"] == str(old_cache))
        assert (
            row["status"] == "kept"
            and row["reason"] == "indirect preimage; target custody preserved"
        )
        assert old_cache.is_symlink()
        assert credential.read_bytes() == b"provider input"
        assert set(provider.iterdir()) == {credential}
        with pytest.raises(StorageWriteError, match="outside the storage authority"):
            with storage_write_check(repo, os.environ, molt_only=False):
                storage_path(repo, "replaced-compile-cache", os.environ)
                (provider / "unadmitted-output").write_bytes(b"not a cache grant")

    @pytest.mark.parametrize("family", [False, True])
    def test_replaced_family_sandbox_inventory_and_migration_share_the_old_producer(
        self, tmp_path, monkeypatch, family
    ):
        from molt.custody_layout import repository_storage_key

        repo = tmp_path / "family/molt-src" if family else tmp_path / "plain-clone"
        repo.mkdir(parents=True)
        artifact = tmp_path / "data"
        artifact.mkdir()
        _storage_git(repo, "init", "-q")
        monkeypatch.setenv("MOLT_EXT_ROOT", str(artifact))
        # The former producer kept a sandbox outside a standalone clone as
        # well as outside a family's molt-src checkout. Build that real input.
        old = (
            repo.parent
            / "worktrees"
            / f"landing-sandbox-{repository_storage_key(repo / '.git')}"
        )
        old.mkdir(parents=True)
        assert storage_path(repo, "replaced-family-landing-sandbox", os.environ) == old
        rows = molt_dev_storage.migration_plan(repo, os.environ)
        row = next(row for row in rows if row.kind == "replaced-family-landing-sandbox")
        assert row.source == old
        assert row.action == "keep" and row.reason == "within last-use retention window"


def test_shell_pytest_gate_cannot_bypass_executor_worker_budget():
    gate = SelectedGate(
        "python -m pytest -n 18 tests/test_molt_dev.py && echo bypass",
        ("python",),
    )
    with pytest.raises(DriverError, match="simple argv"):
        molt_dev_gates._local_command(1, gate, "local", repo=REPO_ROOT)


def test_queue_request_closes_exactly_once_across_an_interrupted_close(
    tmp_path, monkeypatch
):
    """docs/design/state_machines.md, landing request: PENDING -> CLOSED once.

    record_result publishes the result, then removes the request. A runner
    stopped between the two left a request that was pending and closed at
    once; the next batch tested it again and replaced its result.
    """
    from tools import molt_dev_queue as queue

    paths = queue.QueuePaths(tmp_path / "queue", tmp_path / "sandbox", tmp_path / "ev")
    first = queue.enqueue(paths, head="a" * 40, worktree=tmp_path, branch="lane/a")
    second = queue.enqueue(paths, head="b" * 40, worktree=tmp_path, branch="lane/b")

    real_unlink = Path.unlink

    def stopped(self, *args, **kwargs):
        if self.parent == paths.requests and self.stem == first.id:
            raise KeyboardInterrupt("runner stopped between result and removal")
        return real_unlink(self, *args, **kwargs)

    monkeypatch.setattr(Path, "unlink", stopped)
    with pytest.raises(KeyboardInterrupt):
        queue.record_result(
            paths, first, status=queue.LandingStatus.FAILED, detail="gate failed"
        )
    monkeypatch.setattr(Path, "unlink", real_unlink)
    assert (paths.requests / f"{first.id}.json").is_file()

    # Closed wins: the next batch never sees the request again.
    assert [request.id for request in queue.pending(paths)] == [second.id]
    # A second close cannot replace the recorded result.
    with pytest.raises(DriverError, match="already closed"):
        queue.record_result(
            paths, first, status=queue.LandingStatus.LANDED, detail="retested"
        )
    recorded = queue.read_result(paths, first.id)
    assert queue.LandingStatus(recorded["status"]) is queue.LandingStatus.FAILED
    # The runner, holding its lock, finishes the interrupted close.
    assert queue.finish_interrupted_closes(paths) == [first.id]
    assert not (paths.requests / f"{first.id}.json").exists()
    assert queue.finish_interrupted_closes(paths) == []
    queue.record_result(
        paths, second, status=queue.LandingStatus.LANDED, detail="ok", landed="c" * 40
    )
    assert queue.pending(paths) == []


@pytest.mark.parametrize(
    "state", ["clean", "detached", "dirty", "ahead", "other-branch"]
)
def test_land_fast_keeps_the_main_checkout_a_mirror_of_main(tmp_path, state):
    """After main advances, a clean primary checkout on main or on a detached
    HEAD fast-forwards to it; a dirty, ahead or switched checkout is reported
    and left alone (destroying its work is the defect)."""
    from tools import molt_dev as drv
    from tools.molt_dev_queue import follow_main

    main = tmp_path / "main"
    _init_repo(main)
    base = _commit_file(main, "a.txt", "1\n", "base")
    lane = tmp_path / "lane"
    _git(main, "worktree", "add", "-q", "-b", "lane/x", str(lane))
    published = _commit_file(lane, "a.txt", "2\n", "landed")
    if state == "dirty":
        (main / "a.txt").write_text("local edit\n", encoding="utf-8")
    elif state == "other-branch":
        _git(main, "switch", "-q", "-c", "elsewhere")
    elif state == "detached":
        _git(main, "switch", "-q", "--detach")
    elif state == "ahead":
        base = _commit_file(main, "b.txt", "local\n", "local commit")

    follow_main(drv.Git(lane), published, remote="origin", branch="main")

    head = _git(main, "rev-parse", "HEAD").stdout.strip()
    assert head == (published if state in {"clean", "detached"} else base)
    if state in {"clean", "detached"}:
        # Two landings follow main in any order; the older one moves nothing back.
        newer = _commit_file(lane, "a.txt", "3\n", "landed later")
        _git(main, "update-ref", "refs/remotes/origin/main", newer)
        for target in (newer, published):
            follow_main(drv.Git(lane), target, remote="origin", branch="main")
            assert _git(main, "rev-parse", "HEAD").stdout.strip() == newer
    if state == "dirty":
        assert (main / "a.txt").read_text(encoding="utf-8") == "local edit\n"


@pytest.mark.parametrize(
    ("mode", "target"), [("presubmit", "native"), ("postsubmit", "llvm")]
)
def test_landings_run_added_and_changed_differential_programs(
    mode: str, target: str
) -> None:
    """A changed differential program runs before the push on native (the
    Cranelift-only backend build) as a try-run gate, and in postsubmit on
    LLVM; a deleted one and other paths do not (2026-11-30: a lane landed a
    new differential that failed on every backend)."""
    from tools import molt_dev_policy
    from tools.molt_dev_policy import LandingMode

    present = {
        "tests/differential/basic/new_case.py",
        "tests/differential/stdlib/changed_case.py",
    }
    touched = [
        "tests/differential/basic/new_case.py",
        "tests/differential/stdlib/changed_case.py",
        "tests/differential/basic/deleted_case.py",
        "tests/differential/basic/README.md",
        "tests/test_other.py",
        "src/molt/frontend/lowering.py",
    ]
    programs = molt_dev_policy.changed_differential_programs(
        touched, present.__contains__
    )
    assert programs == (
        "tests/differential/basic/new_case.py",
        "tests/differential/stdlib/changed_case.py",
    )
    gate = molt_dev_policy.changed_differential_gate(programs, LandingMode(mode))
    assert gate.try_run == (mode == "presubmit")
    assert gate.command[:2] == ("python", "tests/molt_diff.py")
    assert gate.command[gate.command.index("--target") + 1] == target
    assert gate.command[-2:] == programs
    assert set(molt_dev_policy.DIFFERENTIAL_TOOLCHAINS) <= set(gate.toolchains)
    assert molt_dev_policy.changed_differential_programs(["tools/x.py"], bool) == ()


def test_a_red_main_blocks_a_landing_that_does_not_run_its_failures() -> None:
    """Stop the line: each red test must be named by a gate the precheck ran,
    by node or by file, and each failed gate must be a gate it ran; anything
    else is reported as uncovered."""
    from tools import molt_dev_policy

    cargo = failed_gate(
        molt_dev_policy.SelectedGate("cargo test -p a --lib", ("cargo",))
    )
    clippy = failed_gate(molt_dev_policy.SelectedGate("cargo clippy -p a", ("cargo",)))
    red = (
        *(
            MainFailure(FailureKind.TEST, test)
            for test in (
                "tests/test_a.py::test_one",
                "tests/test_b.py::test_two",
                "tests/test_c.py::test_three[param]",
            )
        ),
        cargo,
        clippy,
    )
    gates = [
        molt_dev_policy.SelectedGate(
            command=("python", "-m", "pytest", "tests/test_a.py::test_one"),
            toolchains=("python",),
            pytest=True,
            try_run=True,
        ),
        molt_dev_policy.SelectedGate(
            command=("python", "-m", "pytest", "-q", "tests/test_b.py"),
            toolchains=("python",),
            pytest=True,
            try_run=True,
        ),
        molt_dev_policy.SelectedGate(
            command=("python", "-m", "pytest", "tests/test_c.py"),
            toolchains=("python",),
            pytest=True,
        ),
        molt_dev_policy.SelectedGate(command="python tools/check.py", toolchains=()),
        cargo.gate,
    ]
    assert molt_dev_policy.uncovered_red_failures(red, gates) == (red[2], clippy)
    assert molt_dev_policy.uncovered_red_failures((), gates) == ()


def test_a_red_main_runs_its_uncovered_failing_tests_in_the_try_run() -> None:
    """2026-11-30: a docs-only landing was refused because main was red on
    tests it does not select, while the repair that turned main green needed
    the same tests to run. The selection now adds them as one try-run pytest
    gate, so the landing runs them instead of being refused."""
    from tools import molt_dev_policy

    red = tuple(
        molt_dev_policy.MainFailure(molt_dev_policy.FailureKind.TEST, test)
        for test in ("tests/test_a.py::test_one", "tests/test_c.py::test_three[param]")
    )
    (gate,) = molt_dev_policy.red_test_gates(
        [failure.name for failure in molt_dev_policy.uncovered_red_failures(red, [])],
        GateConfig.load(REPO_ROOT / "tools/proof_plan.toml"),
    )
    assert gate.try_run and gate.pytest
    assert molt_dev_policy.uncovered_red_failures(red, [gate]) == ()


def test_a_red_record_names_failed_gates_that_named_no_test() -> None:
    """2026-12-01: two postsubmit runs went RED on a failed cargo cell with
    `failing_tests: []`, so no landing stopped and no culprit search ran."""
    from tools.molt_dev_policy import main_failures

    cargo = SelectedGate(("cargo", "test", "-p", "a"), ("cargo",))
    pytest_gate = SelectedGate("python -m pytest tests/test_a.py", ("python",))
    node = "tests/test_a.py::test_one"

    def runs_pytest(gate: SelectedGate) -> bool:
        return gate is pytest_gate

    named = main_failures([node], [cargo, pytest_gate], runs_pytest=runs_pytest)
    assert [(failure.kind, failure.name) for failure in named] == [
        (FailureKind.TEST, node),
        (FailureKind.GATE, "cargo test -p a"),
    ]
    assert named[1].gate is not None and named[1].gate.try_run
    assert [MainFailure.load(failure.record()) for failure in named] == list(named)
    # A pytest gate that crashed before any report is named itself.
    (crash,) = main_failures([], [pytest_gate], runs_pytest=runs_pytest)
    assert crash.kind is FailureKind.GATE
    assert crash.name == "python -m pytest tests/test_a.py"


def test_a_gate_failure_carries_every_failing_name_and_the_first_report() -> None:
    """A 20-line tail per stream lost two failures' names on 2026-12-13: the
    run printed more after its summary. The failure message keeps them."""
    from types import SimpleNamespace

    stdout = "\n".join(
        [
            "____ test_one ____",
            "    assert 1 == 2",
            "E   AssertionError",
            "____ test_two ____",
            "E   KeyError",
            "==== short test summary info ====",
            "FAILED tests/test_a.py::test_one - AssertionError",
            "FAILED tests/test_a.py::test_two - KeyError",
            *(f"teardown line {index}" for index in range(60)),
        ]
    )
    failure = molt_dev_gates.gate_failure(
        1, 1.0, "pytest", [], None, SimpleNamespace(stdout=stdout, stderr="")
    )
    text = str(failure)
    assert "FAILED tests/test_a.py::test_one" in text
    assert "FAILED tests/test_a.py::test_two" in text
    assert "E   AssertionError" in text and "E   KeyError" not in text
    assert "teardown line" not in text


def test_only_a_decisive_postsubmit_verdict_changes_main_health(tmp_path: Path) -> None:
    import json
    from types import SimpleNamespace

    from tools import molt_dev_queue as queue

    evidence = tmp_path / "evidence"
    evidence.mkdir()
    paths = SimpleNamespace(evidence=evidence)

    def record(
        name: str,
        status: str,
        finished: str,
        failing: list[str],
        gates: tuple[MainFailure, ...] = (),
        **fields: object,
    ) -> None:
        (evidence / f"{name}.postsubmit-result.json").write_text(
            json.dumps(
                {
                    "schema": queue.POSTSUBMIT_SCHEMA,
                    "status": status,
                    "finished_at": finished,
                    "commit": name,
                    "failures": [
                        *({"kind": "test", "name": test} for test in failing),
                        *(failure.record() for failure in gates),
                    ],
                    **fields,
                }
            ),
            encoding="utf-8",
        )

    assert queue.main_red_failures(paths) == ()

    # No red verdict names no test red: every candidate pass can settle.
    def red_tests() -> frozenset[str] | None:
        return queue.main_red_tests(paths, repo=tmp_path)

    assert red_tests() == frozenset()
    record("a", "red", "2026-11-30T01:00:00+00:00", ["tests/test_x.py::test_y"])
    assert red_tests() == {"tests/test_x.py::test_y"}
    record("cancelled", "cancelled", "2026-11-30T01:10:00+00:00", ["other::observed"])
    record("inconclusive", "inconclusive", "2026-11-30T01:20:00+00:00", [])
    assert queue.main_red_failures(paths) == (
        MainFailure(FailureKind.TEST, "tests/test_x.py::test_y"),
    )
    assert "RED at a" in (queue.main_health_report(paths) or "")
    # A verdict is a fact about its commit: a landing that passed its
    # failures and reached main discharges it before its own post-submit.
    verdict = queue.main_red_verdict(paths)
    queue.record_red_repair(paths, verdict._replace(failures=()), repair="r")
    assert queue.main_red_failures(paths)
    queue.record_red_repair(paths, verdict, repair="r")
    assert queue.main_red_failures(paths) == ()
    assert queue.main_health_report(paths) is None
    record("c", "red", "2026-11-30T01:30:00+00:00", ["tests/test_x.py::test_z"])
    assert queue.main_health_report(paths) is not None
    # A verdict that may hide a red test names none green: one that stopped
    # before it found every failure, one that deferred a gate, and one that
    # names a gate that runs pytest without its tests, however the gate
    # spells the command. None lets a base close without a run.
    record(
        "partial",
        "red",
        "2026-11-30T01:40:00+00:00",
        ["tests/test_x.py::test_z"],
        failures_complete=False,
    )
    assert red_tests() is None
    record(
        "deferred",
        "red",
        "2026-11-30T01:45:00+00:00",
        ["tests/test_x.py::test_z"],
        deferred=[{"gate": "one deferred gate"}],
    )
    assert red_tests() is None
    command = ("python", "-m", "pytest", "tests/test_x.py")
    for minute, gate in enumerate(
        (
            SelectedGate(command, ("python",), pytest=True),
            SelectedGate(command, ("python",)),
        )
    ):
        record(
            f"session{minute}",
            "red",
            f"2026-11-30T01:5{minute}:00+00:00",
            ["tests/test_x.py::test_z"],
            (MainFailure(FailureKind.GATE, "pytest tests/test_x.py", gate),),
        )
        assert red_tests() is None
    static = SelectedGate(("python", "tools/check.py"), ("python",))
    record(
        "static",
        "red",
        "2026-11-30T01:55:00+00:00",
        ["tests/test_x.py::test_z"],
        (MainFailure(FailureKind.GATE, "tools/check.py", static),),
    )
    assert red_tests() == {"tests/test_x.py::test_z"}
    record("b", "green", "2026-11-30T02:00:00+00:00", [])
    record("pending", "cancelled", "2026-11-30T02:10:00+00:00", [])
    assert queue.main_red_failures(paths) == ()
    assert queue.main_health_report(paths) is None


def test_terminal_exception_names_the_line_that_ends_the_last_traceback(
    tmp_path: Path,
) -> None:
    """A landing without a receipt reports the worker's own error."""
    from tools import trunk_landing

    log = tmp_path / "worker.log"
    log.write_text(
        "farm: waiting\n"
        "Traceback (most recent call last):\n"
        '  File "x", line 1\n'
        "ValueError: first\n\n"
        "During handling of the above exception, another exception occurred:\n\n"
        "Traceback (most recent call last):\n"
        '  File "y", line 2\n'
        "molt.disk_capacity.DiskCapacityError: build capacity refused\n"
        "later output\n",
        encoding="utf-8",
    )
    assert trunk_landing.terminal_exception(log) == (
        "molt.disk_capacity.DiskCapacityError: build capacity refused"
    )
    log.write_text("farm: no traceback here\n", encoding="utf-8")
    assert trunk_landing.terminal_exception(log) is None
    assert (
        trunk_landing.terminal_exception(log, include_exit=True)
        == "farm: no traceback here"
    )


def test_named_node_collections_overlap_before_test_execution(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    from dataclasses import replace
    from threading import Barrier

    both_collecting = Barrier(2, timeout=10)
    collections: list[tuple[str, ...]] = []

    def collect(command: tuple[str, ...], *_args: object) -> molt_dev_gates.GateOutcome:
        assert "--collect-only" in command
        both_collecting.wait()
        collections.append(command)
        return _gate_outcome(0, "", "", None)

    def heavy(
        gates: list[tuple[int, SelectedGate]], *_args: object
    ) -> list[CandidateFailure]:
        assert set(collections) == {gate.collection_command for _, gate in gates}
        return []

    monkeypatch.setattr(molt_dev_gates, "_run_heavy_batches", heavy)
    runtime = replace(
        _gate_runtime_fixture(
            molt_dev_gates, tmp_path, {}, output_dir=tmp_path / "logs"
        ),
        run_captured_gate=collect,
    )
    gates = [
        SelectedGate(
            ("python", "-m", "pytest", node),
            ("python",),
            pytest=True,
            collection_command=("python", "-m", "pytest", node, "--collect-only"),
        )
        for node in ("tests/test_a.py::test_a", "tests/test_b.py::test_b")
    ]
    molt_dev_gates.run_selected_gates(gates, runtime, [], host_limit=lambda: 2)


def test_fast_submit_checks_the_remote_base_while_integration_gates_hold_the_lock(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from tools.molt_dev_land_fast import FastStage, LostRace, _publish

    _init_repo(tmp_path)
    base = _commit_file(tmp_path, "README", "base\n", "base")
    moved = _commit_file(tmp_path, "README", "new\n", "main advanced")
    monkeypatch.setattr(molt_dev.Git, "fetch_commit", lambda *_args: moved)
    handle = molt_dev._try_acquire_file_lock(molt_dev._integration_lock_path(tmp_path))
    assert handle is not None

    def would_wait(*_args: object, **_kwargs: object) -> None:
        raise AssertionError("publication waited behind another integration's gates")

    monkeypatch.setattr(molt_dev, "_acquire_file_lock", would_wait)
    git = molt_dev.Git(tmp_path)
    try:
        assert _publish(
            git,
            remote="origin",
            branch="main",
            base=base,
            head=moved,
            tree=git.rev_parse("HEAD^{tree}"),
            receipt={},
            subject="land",
            common_dir=tmp_path / ".git",
        ) == LostRace(base, moved, FastStage.PUBLISH, {})
    finally:
        molt_dev._release_file_lock(handle)


def test_queue_carries_the_tested_tree_when_main_moves_at_submit(
    drv: ModuleType,
    origin_and_clone: tuple[Path, Path],
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from tools import landing_receipt, molt_dev_queue as queue

    origin, work = origin_and_clone
    counter = tmp_path / "gate-runs.txt"
    _publish_policy(
        work,
        _try_run_policy(counter, try_gate=f"echo try >> {shlex.quote(str(counter))}"),
    )
    base = _remote_main(work)
    base_tree = _git(origin, "rev-parse", f"{base}^{{tree}}").stdout.strip()
    moved = _git(
        origin,
        "-c",
        "user.name=Mover",
        "-c",
        "user.email=mover@example.test",
        "commit-tree",
        base_tree,
        "-p",
        base,
        "-m",
        "empty concurrent landing",
    ).stdout.strip()
    head = _lane(work, "submit-race", {"feature.py": "value = 1\n"})
    tested_tree = _git(work, "rev-parse", f"{head}^{{tree}}").stdout.strip()
    paths, requests = _enqueue(drv, work, head)
    common = drv._git_common_directory(work)
    run = drv.Git._run
    submissions: list[str] = []

    def advance_at_submit(
        self: molt_dev.Git,
        args: list[str],
        *,
        check: bool = True,
        input_text: str | None = None,
        timeout: float | None = None,
    ) -> subprocess.CompletedProcess[str]:
        if args[0] == "push" and self.repo == paths.sandbox:
            if not submissions:
                assert landing_receipt.read_receipt(common, tree=tested_tree, base=base)
                _git(origin, "update-ref", "refs/heads/main", moved, base)
            else:
                assert queue.tested_receipt(paths, requests) == (tested_tree, base)
            submissions.append(_remote_main(work))
        return run(self, args, check=check, input_text=input_text, timeout=timeout)

    monkeypatch.setattr(drv.Git, "_run", advance_at_submit)
    assert _run_queue(drv, work) == EXIT_OK
    assert len(submissions) == 2
    assert _statuses(paths, requests) == ["landed"]
    assert sorted(counter.read_text(encoding="utf-8").splitlines()) == [
        "batch",
        "static",
        "static",
        "try",
    ]
    receipt = landing_receipt.read_receipt(common, tree=tested_tree, base=moved)
    assert receipt is not None
    carried = [gate for gate in receipt["gates"] if gate.get("carried_from_base")]
    assert [record["carried_from_base"] for record in carried] == [base, base]


def test_fast_submit_confirms_landing_when_main_advances_after_push(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from tools.molt_dev_land_fast import _publish

    _init_repo(tmp_path)
    base = _commit_file(tmp_path, "README", "base\n", "base")
    landing = _commit_file(tmp_path, "README", "landed\n", "landing")
    git = molt_dev.Git(tmp_path)
    tree = git.rev_parse("HEAD^{tree}")
    later = _git(
        tmp_path, "commit-tree", tree, "-p", landing, "-m", "next landing"
    ).stdout.strip()
    remote = [base]
    run_git = git._run

    def push_then_advance(
        args: list[str], **kwargs: object
    ) -> subprocess.CompletedProcess[str]:
        if args[0] == "push":
            remote.append(later)
            return subprocess.CompletedProcess(args, 0, "", "")
        return run_git(args, **kwargs)

    monkeypatch.setattr(git, "_run", push_then_advance)
    monkeypatch.setattr(git, "fetch_commit", lambda *_args: remote[-1])
    monkeypatch.setattr(git, "remote_head", lambda *_args: remote[-1])
    assert (
        _publish(
            git,
            remote="origin",
            branch="main",
            base=base,
            head=landing,
            tree=tree,
            receipt={
                "status": "passed",
                "base": base,
                "tree": tree,
                "tested_commit": base,
                "commits": [landing],
            },
            subject="land",
            common_dir=tmp_path / ".git",
        )
        == landing
    )
    assert git.head_sha() == landing


@pytest.mark.parametrize(
    ("mode", "recorded", "expected"),
    [
        ("presubmit", None, "release-fast"),
        ("postsubmit", None, "release"),
        ("presubmit", "release", "release"),
    ],
)
def test_landing_backend_prebuild_and_readers_share_the_mode_profile(
    tmp_path: Path,
    mode: str,
    recorded: str | None,
    expected: str,
    ample_host_memory: None,
) -> None:
    from dataclasses import replace

    from tools.landing_receipt import LandingBackendCargoProfile
    from tools.molt_dev_policy import (
        LandingMode,
        with_backend_prebuild,
    )

    observed: dict[tuple[str, ...], tuple[str, str]] = {}

    def run(
        command: tuple[str, ...],
        repo: Path,
        environment: GateEnvironment,
        cancelled: Callable[[], bool],
        streams: tuple[Path, Path] | None = None,
    ) -> molt_dev_gates.GateOutcome:
        observed[command] = (
            environment.environment["MOLT_BACKEND_PROFILE"],
            environment.environment["MOLT_RELEASE_BACKEND_CARGO_PROFILE"],
        )
        return _gate_outcome(0, "", "", None)

    reader = SelectedGate(("pytest", "reader"), ("python",), pytest=True)
    gates = with_backend_prebuild([reader])
    if recorded is not None:
        from tools import molt_dev_policy as policy

        profile = LandingBackendCargoProfile(recorded)
        failed = policy.failed_gate(gates[0].bind_backend_profile(profile))
        failure = MainFailure.load(json.loads(json.dumps(failed.record())))
        assert policy.uncovered_red_failures(
            [failure],
            [gates[0].bind_backend_profile(LandingBackendCargoProfile.RELEASE_FAST)],
        ) == (failure,)
        config = GateConfig.parse("", "no rules", root=tmp_path)
        gates = policy.red_failure_gates(
            [failure], config, upstream_commit="0" * 40
        ) + [reader.bind_backend_profile(profile)]
    runtime = replace(
        _heavy_runtime(molt_dev_gates, tmp_path, gates, run), mode=LandingMode(mode)
    )
    molt_dev_gates.run_selected_gates(gates, runtime, [], host_limit=lambda: 2)
    assert len(observed) == len(gates) == 2
    for gate in gates:
        assert ("release", expected) in [
            profile
            for argv, profile in observed.items()
            if argv[: len(gate.command)] == gate.command
        ]


def test_a_red_test_reruns_after_the_producer_its_rule_declares(
    tmp_path: Path,
) -> None:
    """A red test that reads another gate's product cannot pass alone: the
    rerun takes its rule's gates in order, producer first."""
    from tools import molt_dev_policy as policy

    (tmp_path / "tests").mkdir()
    for name in ("reader.py", "plain.py"):
        (tmp_path / "tests" / name).write_text(
            "def test_x():\n    pass\n", encoding="utf-8"
        )
    config = GateConfig.parse(
        """
[[rule]]
name = "pair"
globs = ["src/**"]
gates = ["python -m molt.cli build-pair", "python -m pytest -q tests/reader.py"]
toolchains = ["python", "cargo"]
""",
        "producer and reader",
        root=tmp_path,
    )
    red = [
        MainFailure(FailureKind.TEST, "tests/reader.py::test_x"),
        MainFailure(FailureKind.TEST, "tests/plain.py::test_x"),
    ]
    gates = policy.red_failure_gates(red, config, upstream_commit="0" * 40)
    assert [gate.command for gate in gates] == [
        policy.red_test_gates(["tests/plain.py::test_x"], config)[0].command,
        "python -m molt.cli build-pair",
        "python -m pytest -q tests/reader.py",
    ]
    assert all(gate.try_run for gate in gates)
    assert gates[1].rules == gates[2].rules == ("pair",)
    assert policy.uncovered_red_failures(red, gates) == ()

    # A changed helper replays a whole file with several node owners.
    plan = GateConfig.load(REPO_ROOT / "tools/proof_plan.toml")
    path = "tests/test_wasm_split_runtime.py"
    (whole,) = policy.red_failure_gates(
        [MainFailure(FailureKind.TEST, path)], plan, upstream_commit="0" * 40
    )
    node = path + "::TestSplitRuntimeArtifacts::test_runtime_wasm_size"
    shells = "tests/cli/test_cli_smoke.py::test_cli_completion_uses_parser_commands_flags_and_positional_semantics"
    narrow, plain, completion = policy.red_test_gates(
        [node, "tests/tools/test_consumer_gate.py", shells], plan
    )
    assert whole.argv[-1] == path and narrow.argv[-1] == node
    assert (
        {"node", "wasm-opt", "wasm-ld"}
        <= set(narrow.toolchains)
        <= set(whole.toolchains)
    )
    assert whole.cells == narrow.cells and whole.cells
    assert (
        "browser-acorn" in whole.toolchains and "browser-acorn" not in narrow.toolchains
    )
    assert "node" not in plain.toolchains
    assert not plan.runs_on(
        completion, frozenset({"linux-x86_64-py312-queue-portability"})
    )


@pytest.mark.parametrize("fails", [False, True])
def test_postsubmit_preserves_last_green_when_verdict_publication_fails(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, fails: bool
) -> None:
    from tools import molt_dev_queue as queue

    repo = tmp_path / "repo"
    _init_repo(repo)
    base = _commit_file(repo, "value.py", "VALUE = 1\n", "known green")
    head = _commit_file(repo, "value.py", "VALUE = 2\n", "landed")
    _git(repo, "update-ref", queue.LAST_GREEN_REF, base)
    _git(repo, "update-ref", "refs/remotes/origin/main", head)
    git = molt_dev.Git(repo)
    paths = queue.QueuePaths(tmp_path / "queue", repo, tmp_path / "evidence")
    monkeypatch.setattr(molt_dev.Git, "fetch", lambda *_args: None)
    monkeypatch.setattr(queue, "_sandbox_git", lambda *_args: git)
    reverted = []

    def execute(*_args: object, **_kwargs: object) -> tuple[dict, ...]:
        if fails:
            raise queue.CandidateFailure("test failed")
        return ()

    def revert(*_args: object, **_kwargs: object) -> dict[str, str]:
        (observed,) = queue.postsubmit_results(paths)
        assert observed["commit"] == head and observed["status"] == "red"
        reverted.append(head)
        return {"culprit": head}

    monkeypatch.setattr(queue, "_run_postsubmit_gates", execute)
    if fails:
        monkeypatch.setattr(
            queue, "_postsubmit_failures", lambda _output: ("test.py::test_value",)
        )
        monkeypatch.setattr(queue, "_culprit_failures", lambda *_args: {})
        monkeypatch.setattr(queue, "find_and_revert_culprit", revert)

    def refuse_receipt(path: Path, _record: object) -> None:
        assert path.name.endswith(".postsubmit-result.json")
        raise OSError("verdict write failed")

    args = argparse.Namespace(remote="origin", branch="main", pinned_controller=None)
    with monkeypatch.context() as interrupted:
        interrupted.setattr(queue, "write_exact", refuse_receipt)
        with pytest.raises(OSError, match="verdict write failed"):
            queue._postsubmit(args, git, paths)
    assert queue.last_green(git) == base
    assert queue.postsubmit_results(paths) == []
    assert reverted == []
    expected = queue.PostsubmitStatus.RED if fails else queue.PostsubmitStatus.GREEN
    assert queue._postsubmit(args, git, paths) is expected
    assert queue.last_green(git) == (base if fails else head)
    assert reverted == ([head] if fails else [])
    (verdict,) = queue.postsubmit_results(paths)
    assert verdict["status"] == expected.value and verdict["commit"] == head


def test_postsubmit_retries_only_the_tip_after_an_inconclusive_run(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from tools import molt_dev_queue as queue, trunk_landing

    repo = tmp_path / "repo"
    _init_repo(repo)
    green = _commit_file(repo, "tools/check.py", "CHECK = 1\n", "known green")
    _commit_file(repo, "tools/check.py", "CHECK = 2\n", "first publication")
    newest = _commit_file(repo, "tools/other.py", "OTHER = 3\n", "second publication")
    _git(repo, "update-ref", queue.LAST_GREEN_REF, green)
    _git(repo, "update-ref", "refs/remotes/origin/main", newest)
    git = molt_dev.Git(repo)
    paths = queue.QueuePaths(tmp_path / "queue", repo, tmp_path / "evidence")
    args = argparse.Namespace(remote="origin", branch="main", pinned_controller=None)
    monkeypatch.setattr(molt_dev.Git, "fetch", lambda *_args: None)
    monkeypatch.setattr(queue, "_sandbox_git", lambda *_args: git)
    visited = []
    # A run whose every gate that ran passed proves no more about the other
    # gate than a lost farm does (HF-1602).
    wide = NotRun(SelectedGate("echo wide", ()), 20, 15, "far")
    stops = (OSError("farm disconnected"), molt_dev_gates.GatesNotRun((wide,)))
    fit = (wide.floor_bytes, wide.class_bytes)

    def execute(
        selected: molt_dev.Git,
        head: str,
        base: str | None,
        _output: Path,
        **_kwargs: object,
    ) -> tuple[dict, ...]:
        assert selected.head_sha() == head
        assert head == newest
        visited.append((base, head))
        if len(visited) <= len(stops):
            raise stops[len(visited) - 1]
        return ()

    monkeypatch.setattr(queue, "_run_postsubmit_gates", execute)
    for stop in stops:
        health = queue._postsubmit(args, git, paths)
        assert health is queue.PostsubmitStatus.INCONCLUSIVE
        assert queue.postsubmit_results(paths)[0]["error"] == str(stop)
        assert queue.last_green(git) == green
    # Only the lost farm was worth a second run. The size of a gate and of its
    # class is an answer until one of them changes.
    monkeypatch.setattr(trunk_landing, "postsubmit_fit", lambda *_args: fit)
    assert queue._postsubmit(args, git, paths) is queue.PostsubmitStatus.INCONCLUSIVE
    assert len(visited) == len(stops)
    assert str(wide.floor_bytes) in (queue.main_unproven_report(paths) or "")
    fit = (wide.class_bytes, wide.class_bytes)
    assert queue._postsubmit(args, git, paths) is queue.PostsubmitStatus.GREEN
    assert queue.last_green(git) == newest
    assert visited == [(green, newest)] * 3
    assert {
        row["commit"]
        for row in queue.postsubmit_results(paths, statuses=queue.DECISIVE_POSTSUBMIT)
    } == {newest}


@pytest.mark.parametrize("verdict", ["green", "red"])
def test_superseded_results_never_advance_green_or_publish_red(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, verdict: str
) -> None:
    from tools import molt_dev_queue as queue

    repo = tmp_path / "repo"
    _init_repo(repo)
    base = _commit_file(repo, "base", "base\n", "known green")
    running = _commit_file(repo, "first", "first\n", "first publication")
    pending = _commit_file(repo, "second", "second\n", "second publication")
    newest = _commit_file(repo, "third", "third\n", "third publication")
    upstream = "refs/remotes/origin/main"
    _git(repo, "update-ref", upstream, running)
    _git(repo, "update-ref", queue.LAST_GREEN_REF, base)
    paths = queue.QueuePaths(
        tmp_path / "queue", tmp_path / "landing", tmp_path / "evidence"
    )
    args = argparse.Namespace(
        repo=str(repo), remote="origin", branch="main", pinned_controller=None
    )
    monkeypatch.setattr(queue, "queue_paths", lambda _repo: paths)
    monkeypatch.setattr(queue, "integration_controller", lambda _args: None)
    monkeypatch.setattr(molt_dev.Git, "fetch", lambda *_args: None)
    visited = []

    def execute(
        sandbox: molt_dev.Git,
        head: str,
        green: str | None,
        _output: Path,
        **_kwargs: object,
    ) -> tuple[dict, ...]:
        # Pending tips are superseded. The running tip still earns its verdict.
        advanced = head == newest and verdict == "green"
        assert sandbox.head_sha() == head and green == (running if advanced else base)
        assert "moved" not in _kwargs
        visited.append(head)
        if head == running:
            _git(repo, "update-ref", upstream, pending, running)
            queue._start_postsubmit(paths, repo, args)
            _git(repo, "update-ref", upstream, newest, pending)
            queue._start_postsubmit(paths, repo, args)
            if verdict == "red":
                raise CandidateFailure("the running tip failed its gate")
        return ()

    def hand_off(_args: argparse.Namespace, _argv: list[str]) -> int:
        (published,) = queue.postsubmit_results(paths)
        assert (published["commit"], published["status"]) == (running, verdict)
        assert published["failures_complete"] is True
        assert published["culprit"] is None
        assert (queue.main_red_verdict(paths) is not None) == (verdict == "red")
        assert queue.last_green(molt_dev.Git(repo)) == (
            running if verdict == "green" else base
        )
        return queue.cmd_queue_postsubmit(args)

    monkeypatch.setattr(queue, "_run_postsubmit_gates", execute)
    monkeypatch.setattr(queue, "run_from_pinned_controller", hand_off)
    # The guest clock can step backwards between the two locked writers.
    stamps = ("2026-12-20T21:42:00.300000+00:00", "2026-12-20T21:42:00.147000+00:00")
    clock = iter(stamps)
    monkeypatch.setattr(queue, "_now", lambda: next(clock))
    assert queue.cmd_queue_postsubmit(args) == EXIT_OK
    assert visited == [running, newest]
    assert [row["finished_at"] for row in queue.postsubmit_results(paths)] == list(
        reversed(stamps)
    )
    assert [row["commit"] for row in queue.postsubmit_results(paths)] == [
        newest,
        running,
    ]
    assert queue.last_green(molt_dev.Git(repo)) == newest


def test_postsubmit_resumes_only_after_farm_closure(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    _postsubmit_starts: list[Path],
) -> None:
    from tools import molt_dev_queue as queue, trunk_loop

    _init_repo(tmp_path)
    paths = queue.QueuePaths(tmp_path / "queue", tmp_path, tmp_path / "evidence")
    paths.root.mkdir()
    record = tmp_path / "run.json"
    hold = queue.PostsubmitHold(queue.PostsubmitCustody.FARM, record, "lost", "cancel")
    queue.write_exact(paths.postsubmit_hold, hold.record())
    monkeypatch.setattr(queue, "queue_paths", lambda _repo: paths)
    args = argparse.Namespace(
        repo=str(tmp_path), recent=1, remote="origin", branch="main"
    )

    def check(blocked: bool) -> None:
        queue._start_postsubmit(paths, tmp_path, args)
        assert _postsubmit_starts == ([] if blocked else [tmp_path])
        assert queue.cmd_queue_status(args) == EXIT_OK
        assert ("postsubmit_hold" in json.loads(capsys.readouterr().out)) == blocked
        assert queue.PostsubmitHold.read(paths) == hold  # Only the writer may clear it.

    check(True)  # The referenced record is unavailable.
    queue.write_exact(record, {"state": "launched"})
    with trunk_loop.collector_lease(record):
        pass
    check(True)  # A departed collector cannot prove worker closure.
    with trunk_loop.collector_lease(record):
        queue.write_exact(record, {"state": "cancelled"})
        check(True)
    # A simultaneous status probe must not look like a live collector.
    reader = molt_dev._try_acquire_file_lock(
        tmp_path / trunk_loop.COLLECTOR_LEASE, shared=True
    )
    assert reader is not None
    try:
        check(False)
    finally:
        molt_dev._release_file_lock(reader)


@pytest.mark.parametrize("interrupted", [False, True])
def test_inconclusive_postsubmit_hands_off_a_publication_that_missed_launch(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    interrupted: bool,
    _postsubmit_starts: list[Path],
) -> None:
    from tools import molt_dev_queue as queue, trunk_loop

    _init_repo(tmp_path)
    older = _commit_file(tmp_path, "first", "a\n", "first publication")
    newest = _commit_file(tmp_path, "second", "b\n", "second publication")
    ref = "refs/remotes/origin/main"
    _git(tmp_path, "update-ref", ref, older)
    paths = queue.QueuePaths(tmp_path / "queue", tmp_path, tmp_path / "evidence")
    args = argparse.Namespace(repo=str(tmp_path), remote="origin", branch="main")
    monkeypatch.setattr(queue, "queue_paths", lambda _repo: paths)
    monkeypatch.setattr(queue, "integration_controller", lambda _args: None)
    monkeypatch.setattr(molt_dev.Git, "fetch", lambda *_args: None)
    attempted = []

    def fail_current_attempt(
        args: argparse.Namespace, git: molt_dev.Git, paths: queue.QueuePaths
    ) -> queue.PostsubmitStatus:
        attempted.append(git.rev_parse(ref))
        if attempted == [older]:
            if interrupted:
                run = tmp_path / "run.json"
                hold = queue.PostsubmitHold(
                    queue.PostsubmitCustody.FARM, run, "lost", "cancel"
                )
                queue.write_exact(paths.postsubmit_hold, hold.record())
                with trunk_loop.collector_lease(run):
                    queue.write_exact(run, {"state": "cancelled"})
            _git(tmp_path, "update-ref", ref, newest)
            queue._start_postsubmit(paths, tmp_path, args)
            assert not _postsubmit_starts  # The old writer still owns the lock.
            if interrupted:
                return queue.PostsubmitStatus.CUSTODY_BLOCKED
        assert queue.PostsubmitHold.read(paths) is None
        return queue.PostsubmitStatus.INCONCLUSIVE

    def repin(args: argparse.Namespace, argv: list[str]) -> int:
        assert argv[:2] == ["queue", "postsubmit"]
        assert attempted == [older]
        return queue.cmd_queue_postsubmit(args)

    monkeypatch.setattr(queue, "_postsubmit", fail_current_attempt)
    monkeypatch.setattr(queue, "run_from_pinned_controller", repin)
    assert queue.cmd_queue_postsubmit(args) == EXIT_FAIL
    assert attempted == [older, newest]


@pytest.mark.parametrize(
    "scenario", ["before_run", "live_reader", "unreadable_marker", "culprit"]
)
def test_postsubmit_cannot_switch_a_sandbox_with_unclosed_source_readers(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    scenario: str,
    capsys: pytest.CaptureFixture[str],
) -> None:
    from molt.memory_guard_paths import active_guard_marker_dir
    from molt.process_model import sample_processes
    from tools import molt_dev_queue as queue
    from tools.molt_dev_gates import CancelReason, GateCancellation
    from tools.memory_guard_core.active_custody import (
        update_active_guard_marker,
        write_active_guard_marker,
    )

    during_run = scenario in ("live_reader", "unreadable_marker")
    unreadable = scenario == "unreadable_marker"
    repo = tmp_path / "repo"
    _init_repo(repo)
    green = _commit_file(repo, "source.py", "BASE = True\n", "known green")
    older = _commit_file(repo, "source.py", "OLD = True\n", "first publication")
    newest = _commit_file(repo, "source.py", "NEW = True\n", "second publication")
    _git(repo, "update-ref", queue.LAST_GREEN_REF, green)
    ref = "refs/remotes/origin/main"
    _git(repo, "update-ref", ref, older if during_run else newest)
    git = molt_dev.Git(repo)
    paths = queue.QueuePaths(
        tmp_path / "queue", tmp_path / "landing", tmp_path / "evidence"
    )
    sandbox = queue._sandbox_git(paths.postsubmit_sandbox, git, older)
    monkeypatch.setattr(molt_dev.Git, "fetch", lambda *_args: None)
    monkeypatch.setenv("MOLT_MEMORY_GUARD_STATE_ROOT", str(tmp_path / "guard"))
    pid = os.getpid()
    token = f"{pid:032x}"
    marker = active_guard_marker_dir(sandbox.repo) / f"guard-{pid}-{token}.json"

    def mark() -> None:
        write_active_guard_marker(
            marker,
            {
                "schema_version": 2,
                "pid": pid,
                "token": token,
                "status": "guard_starting",
                "guard_process": {
                    "pid": pid,
                    "started_at_ns": sample_processes()[pid].started_at_ns,
                },
                "child_launch_state": "not_started",
                "artifact_scope": {"checkout": str(sandbox.repo), "paths": []},
            },
        )

    args = argparse.Namespace(
        repo=str(repo), remote="origin", branch="main", pinned_controller=None
    )
    if during_run:
        monkeypatch.setattr(queue, "queue_paths", lambda _repo: paths)
        monkeypatch.setattr(queue, "integration_controller", lambda _args: None)

        def cancel(*_args: object, **_kwargs: object) -> tuple[dict, ...]:
            assert queue.PostsubmitHold.read(paths) is None
            mark()
            if unreadable:
                marker.write_text("{", encoding="utf-8")
            _git(repo, "update-ref", ref, newest, older)
            raise GateCancellation(CancelReason.UPSTREAM_ADVANCED, ("reader",))

        monkeypatch.setattr(queue, "_run_postsubmit_gates", cancel)
        assert queue.cmd_queue_postsubmit(args) == EXIT_FAIL
        assert queue.cmd_queue_postsubmit(args) == EXIT_FAIL
        hold = queue.PostsubmitHold.read(paths)
        assert hold is not None and hold.path == marker
        assert not hold.resolved(paths)
        reopened = molt_dev._try_acquire_file_lock(paths.postsubmit_lock)
        assert reopened is not None
        molt_dev._release_file_lock(reopened)
        assert sandbox.head_sha() == older
        if unreadable:
            assert "marker_invalid" in hold.reason and "--release" in hold.action
            capsys.readouterr()
            assert (
                queue.cmd_queue_status(argparse.Namespace(repo=str(repo), recent=1))
                == EXIT_OK
            )
            assert (
                json.loads(capsys.readouterr().out)["postsubmit_hold"] == hold.record()
            )
        else:
            assert update_active_guard_marker(
                marker, token, status="completed", descendants_closed=True
            )
            assert hold.resolved(paths)
        expected = ("custody_blocked", older, "reader")
    elif scenario == "culprit":

        def culprit(*_args: object, **_kwargs: object) -> dict[str, object]:
            sandbox._run(["switch", "--detach", "--quiet", older])
            mark()
            raise DriverError("timed-out culprit probe")

        monkeypatch.setattr(queue, "_run_postsubmit_gates", lambda *_a, **_kw: ())
        monkeypatch.setattr(queue, "_postsubmit_failures", lambda _output: ("test_y",))
        monkeypatch.setattr(queue, "_culprit_failures", lambda *_a: {})
        monkeypatch.setattr(queue, "find_and_revert_culprit", culprit)
        assert queue._postsubmit(args, git, paths) is queue.PostsubmitStatus.RED
        assert queue.PostsubmitHold.read(paths) is not None
        expected = ("red", newest, str(marker))
    else:
        mark()
        assert (
            queue._postsubmit(args, git, paths)
            is queue.PostsubmitStatus.CUSTODY_BLOCKED
        )
        expected = ("custody_blocked", newest, str(marker))

    assert sandbox.head_sha() == older
    assert (sandbox.repo / "source.py").read_text(encoding="utf-8") == "OLD = True\n"
    (verdict,) = queue.postsubmit_results(paths)
    assert (verdict["status"], verdict["commit"]) == expected[:2]
    reason = verdict["culprit"]["reason"] if scenario == "culprit" else verdict["error"]
    assert expected[2] in reason


@pytest.mark.parametrize("stop", ["superseded", "storage", "vanished"])
def test_a_farm_stop_distinguishes_unresolved_custody_from_a_closed_worker(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, stop: str
) -> None:
    from molt.disk_capacity import DiskCapacityError
    from tools import trunk_landing, trunk_loop
    from tools.cross_run import HostUnreachable

    record = tmp_path / "run.json"
    original = (
        '{"state": "vanished"}\n' if stop == "vanished" else '{"state": "launched"}\n'
    )
    record.write_text(original, encoding="utf-8")
    attempts: list[Path] = []

    def collect(*_args: object, **_kwargs: object) -> int:
        if stop == "superseded":
            raise trunk_loop.RunSuperseded("main advanced during the retry")
        if stop == "vanished":
            raise trunk_loop.WorkerVanished("worker is gone without a receipt")
        raise DiskCapacityError("collector cannot retain the farm result", {})

    def cancel(path: Path, *, reason: str) -> trunk_loop.RunState:
        if attempts:
            pytest.fail("collector tried to cancel the same run again")
        attempts.append(path)
        raise HostUnreachable(reason)

    monkeypatch.setattr(trunk_landing, "place_run", lambda *_, **__: ("molt-linux", {}))
    monkeypatch.setattr(trunk_loop, "checked", lambda _argv: "2" * 40)
    monkeypatch.setattr(trunk_loop, "start", lambda *_args, **_kwargs: record)
    monkeypatch.setattr(trunk_loop, "collect", collect)
    monkeypatch.setattr(trunk_loop, "cancel", cancel)
    monkeypatch.setattr(
        trunk_loop, "start_retirement", lambda *_a, **_kw: pytest.fail("still owned")
    )
    # A second cancellation attempt would violate the one attempted above.
    error = (
        GateStopped if stop == "vanished" else trunk_landing.RemoteGateClosureUnproven
    )
    with pytest.raises(error, match=str(record)):
        trunk_landing.run_remote_keep_going(
            tmp_path,
            "1" * 40,
            [],
            config=_gate_config(),
            purpose=trunk_landing.FarmPurpose.POSTSUBMIT,
        )
    assert attempts == ([record] if stop == "superseded" else [])
    assert record.read_text(encoding="utf-8") == original


def test_culprit_probe_does_not_inherit_pytest_collection_only(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt import disk_capacity
    from molt.memory_guard_paths import STATE_ROOT_ENV, active_guard_marker_dir
    from tools import molt_dev, molt_dev_queue

    repo = tmp_path / "checkout"
    repo.mkdir()
    monkeypatch.setenv("PYTEST_ADDOPTS", "--collect-only")
    monkeypatch.setenv(STATE_ROOT_ENV, "../guard")
    monkeypatch.setenv("MOLT_SCRATCH_STORAGE", f"disk:{tmp_path}")
    monkeypatch.setattr(
        disk_capacity, "require_build_capacity", lambda *_a, **_kw: None
    )

    def prepare(
        _repo: Path, env: ProcessEnvironment, *, requires_python: bool
    ) -> GateEnvironment:
        assert requires_python
        assert isinstance(env, ProcessEnvironment)
        return GateEnvironment(env, None, False)

    monkeypatch.setattr(molt_dev, "prepare_gate_environment", prepare)
    environment = molt_dev_queue._culprit_environment(repo, tmp_path / "evidence")
    assert "PYTEST_ADDOPTS" not in environment.environment
    assert (
        Path(environment.environment[STATE_ROOT_ENV])
        == active_guard_marker_dir(repo).parent
    )


@pytest.mark.parametrize(
    "stop_at",
    ["collection", "collection_guard", "light", "between_batches", "active_batch"],
)
def test_postsubmit_records_later_batches_after_guard_or_cancellation(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, stop_at: str
) -> None:
    from collections.abc import Generator
    from contextlib import contextmanager
    from dataclasses import replace

    from molt import host_capacity

    light = SelectedGate(("echo", "light"), ())
    later_light = SelectedGate(("echo", "later-light"), ())
    cargo = SelectedGate(("cargo", "check"), ("cargo",))
    collect = ("pytest", "--collect-only", "local")
    tests = SelectedGate(
        ("pytest", "local"),
        ("python",),
        pytest=True,
        collection_command=collect if stop_at.startswith("collection") else None,
    )
    gates = [light, later_light, cargo, tests]
    stopped = False

    @contextmanager
    def slot(
        *_args: object, **_kwargs: object
    ) -> Generator[host_capacity.HostWorkAdmission]:
        nonlocal stopped
        yield host_capacity.HostWorkAdmission(
            0.0, host_capacity.Lease(4, 32 << 30, 32 << 30)
        )
        stopped = True

    def run(command: tuple[str, ...], *_args: object) -> molt_dev_gates.GateOutcome:
        nonlocal stopped
        if command == collect:
            if stop_at == "collection_guard":
                return _gate_outcome(
                    memory_guard.GUARD_RETURN_CODE,
                    "",
                    "",
                    violation=memory_guard.RssViolation(0, 1024, "collection", "tree"),
                )
            stopped = True
            return _gate_outcome(memory_guard.GUARD_RETURN_CODE, "", "", cancelled=True)
        if command == light.command:
            assert not stop_at.startswith("collection")
            stopped = stop_at == "light"
            return _gate_outcome(0, "", "", None)
        assert stop_at != "light"
        if command == later_light.command:
            return _gate_outcome(0, "", "", None)
        assert command == cargo.command
        if stop_at == "active_batch":
            stopped = True
            return _gate_outcome(memory_guard.GUARD_RETURN_CODE, "", "", cancelled=True)
        return _gate_outcome(0, "", "", None)

    monkeypatch.setattr(host_capacity, "host_work_slot", slot)
    runtime = replace(
        _heavy_runtime(molt_dev_gates, tmp_path, gates, run),
        mode=LandingMode.POSTSUBMIT,
        cancelled=lambda: stopped,
        cancel_reason=molt_dev_gates.CancelReason.FARM_SHARE_STOPPED,
    )
    if stop_at == "collection_guard":
        error = pytest.raises(DriverError, match="unsafe memory pressure")
    else:
        error = pytest.raises(molt_dev_gates.GateCancellation)
    with error:
        molt_dev_gates.run_selected_gates(gates, runtime, [], host_limit=lambda: 4)
    receipt = molt_dev_gates.prerequisite_receipt_path(runtime.receipt_path)
    data = json.loads(receipt.read_text(encoding="utf-8"))
    frontier = (
        0
        if stop_at.startswith("collection")
        else {"light": 1, "active_batch": 2}.get(stop_at, 3)
    )
    assert data["runnable"] == [list(gate.command) for gate in gates[:frontier]]
    assert [item["command"] for item in data["deferred"]] == [
        list(gate.command) for gate in gates[frontier:]
    ]


def test_local_postsubmit_closes_a_stalled_gate(
    origin_and_clone: tuple[Path, Path],
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from tools import molt_dev_policy, molt_dev_queue

    _, repo = origin_and_clone
    command = "sleep 10; echo stalled-gate-finished"
    independent = "echo independent-gate-finished"
    head = _commit_integration_policy(repo, [command, independent])
    git = molt_dev.Git(repo)
    policy = (repo / "tools" / "proof_plan.toml").read_text(encoding="utf-8")
    config = GateConfig.parse(policy, "fixture policy", root=repo)
    monkeypatch.setattr(
        molt_dev_policy,
        "FAST_LANDING_BUDGET",
        molt_dev_policy.PrecheckBudget(seconds=1),
    )

    output = tmp_path / "postsubmit-evidence"
    with pytest.raises(DriverError, match="reached its 1 s deadline") as stopped:
        molt_dev_queue._run_postsubmit_local_share(
            git,
            head,
            [SelectedGate(command, ()), SelectedGate(independent, ())],
            policy,
            config,
            output,
        )
    assert not isinstance(stopped.value, CandidateFailure)
    later_log = output / "gate-002.stdout.log"
    assert later_log.read_text(encoding="utf-8").strip() == "independent-gate-finished"
    assert molt_dev_queue._postsubmit_custody_blocker(repo) is None


@pytest.mark.parametrize(
    "input_change",
    [
        "none",
        "tree",
        "host",
        "toolchain",
        "archive",
        pytest.param(
            "compressed",
            marks=pytest.mark.skipif(shutil.which("zstd") is None, reason="needs zstd"),
        ),
    ],
)
def test_postsubmit_reuses_only_a_matching_collected_landing_pass(
    origin_and_clone: tuple[Path, Path],
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    input_change: str,
) -> None:
    from tools import trunk_landing, trunk_loop

    _, work = origin_and_clone
    _commit_file(
        work,
        "tools/proof_plan.toml",
        """
[[toolchain_policy]]
name = "git"
executable = "git"
version_args = ["--version"]
version_pattern = "^git version"
setup_value = "2.x"
""",
        "declare gate prerequisite",
    )
    head = _commit_file(work, "gate-input.txt", "landing\n", "gate input")
    config = GateConfig.load(work / "tools/proof_plan.toml")
    gate = SelectedGate(("git", "show", "HEAD:gate-input.txt"), ("git",))
    host = {"name": "farm", "target": "x86_64-unknown-linux-gnu"}
    prior = trunk_landing.landing_request(
        head,
        _git(work, "rev-parse", "HEAD^{tree}").stdout.strip(),
        [gate],
        config=config,
        keep_going=False,
        purpose=trunk_landing.FarmPurpose.LANDING,
    )
    run_id = "collected-landing"
    landing = tmp_path / "landing" / run_id
    landing.mkdir(parents=True)
    record = {
        "landing": prior,
        "checkout": str(work),
        "commit": head,
        "host": host,
        "controller_commit": head,
    }
    assert trunk_landing.execute(record, landing) == 0
    assert (landing / "gate-001.stdout.log").read_text(encoding="utf-8") == "landing\n"
    run = tmp_path / "runs" / run_id
    run.mkdir(parents=True)
    archive = run / (
        trunk_loop.ResultArchive.ZSTD
        if input_change == "compressed"
        else trunk_loop.ResultArchive.ZIP
    )
    with trunk_loop._result_zip(archive, "x") as retained:
        retained.write(landing / "receipt.json", "landing/receipt.json")
    (run / "run.json").write_text(
        json.dumps(
            {
                **record,
                "state": "collected",
                "terminal": {
                    "status": "success",
                    "commit": head,
                    "run_id": run_id,
                    "archive": archive.name,
                    "archive_sha256": trunk_loop.digest(archive),
                },
            }
        ),
        encoding="utf-8",
    )
    if input_change == "archive":
        with archive.open("ab") as stream:
            stream.write(b"changed after collection")
    if input_change == "compressed":
        # The positive restore case owns its headroom. A separate archive
        # test exercises refusal at the real policy floor.
        monkeypatch.setattr(
            trunk_loop,
            "disk_usage",
            lambda _path: shutil._ntuple_diskusage(1 << 40, 0, 1 << 40),
        )
    evidence = trunk_landing._find_collected_landing(tmp_path)
    assert (evidence is None) == (input_change == "archive")
    if input_change == "tree":
        head = _commit_file(work, "gate-input.txt", "postsubmit\n", "change gate input")
    if input_change == "host":
        record["host"] = {**host, "name": "other-farm"}
    if input_change == "toolchain":
        assert evidence is not None
        evidence["receipt"]["toolchains"]["git"]["identity_sha256"] = "0" * 64
    request = trunk_landing.landing_request(
        head,
        _git(work, "rev-parse", "HEAD^{tree}").stdout.strip(),
        [gate],
        config=config,
        keep_going=True,
        purpose=trunk_landing.FarmPurpose.POSTSUBMIT,
    )
    if evidence is not None:
        request["collected_landing"] = evidence
    output = tmp_path / "postsubmit"
    output.mkdir()
    assert trunk_landing.execute({**record, "landing": request}, output) == 0
    receipt = json.loads((output / "receipt.json").read_text(encoding="utf-8"))
    trunk_landing.admit_result(receipt, request, config=config)
    assert receipt["passed"] == [0]
    log = output / "gate-001.stdout.log"
    if input_change in ("none", "compressed"):
        assert receipt["reused"] == [0]
        assert not log.exists()
    else:
        assert not receipt.get("reused")
        expected = "postsubmit\n" if input_change == "tree" else "landing\n"
        assert log.read_text(encoding="utf-8") == expected
