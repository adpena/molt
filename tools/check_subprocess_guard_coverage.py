#!/usr/bin/env python3
from __future__ import annotations

import argparse
import ast
from collections import Counter
from collections.abc import Callable, Iterable, Mapping, Sequence
from dataclasses import asdict, dataclass, field
import json
from pathlib import Path
import sys
import warnings


_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)

REPO_ROOT = Path(__file__).resolve().parents[1]

from tools.scan_records import (  # noqa: E402
    ScanRecords,
    decoded_text,
    open_scan_records,
    scan_result,
)

DEFAULT_TARGET_PATHS = (
    "tools",
    "tests",
    "src/molt/backend_daemon_custody.py",
    "src/molt/cache_eviction.py",
    "src/molt/cli",
    "src/molt/process_guard.py",
    "src/molt/process_model.py",
    "src/molt/process_spawn.py",
    "src/molt/pytest_memory_guard_bootstrap.py",
    "src/molt/toolchain_identity.py",
    "src/molt/repl.py",
    "src/molt/windows_process_snapshot.py",
    "src/molt_accel",
    "packaging",
)
DEFAULT_TEXT_TARGET_PATHS = ("Makefile", "Makefile.pgo", "packaging", "tools")


def default_targets(root: Path) -> tuple[Path, ...]:
    """The audited dev/test/CLI surfaces of one checkout."""
    return tuple(root.joinpath(*path.split("/")) for path in DEFAULT_TARGET_PATHS)


def default_text_targets(root: Path) -> tuple[Path, ...]:
    """The audited guard-text surfaces of one checkout."""
    return tuple(root.joinpath(*path.split("/")) for path in DEFAULT_TEXT_TARGET_PATHS)


DEFAULT_TARGETS = default_targets(REPO_ROOT)
DEFAULT_TEXT_TARGETS = default_text_targets(REPO_ROOT)
EXCLUDED_PREFIXES = (
    "tests/differential/",
    "tests/harness/corpus/",
)
TEXT_FILE_NAMES = frozenset({"Makefile", "Makefile.pgo"})
TEXT_FILE_SUFFIXES = frozenset({".bat", ".cmd", ".ps1", ".sh"})
SUBPROCESS_METHODS = frozenset(
    {
        "run",
        "Popen",
        "check_call",
        "check_output",
        "call",
    }
)
OS_SIGNAL_METHODS = frozenset({"kill", "killpg"})
OS_SHELL_METHODS = frozenset({"system", "popen"})
PROCESS_OBJECT_SIGNAL_METHODS = frozenset({"kill", "terminate"})
SHELL_KILL_PATTERNS = (
    "Stop-Process",
    "kill -9",
    "kill -KILL",
    "kill -TERM",
    "killall ",
    "killall\t",
    "pkill ",
    "pkill\t",
    "pkill -",
    "taskkill",
)
_UNRESOLVED_CONSTANT = object()


@dataclass(frozen=True, slots=True)
class _RawCallable:
    method: str


@dataclass(frozen=True, slots=True)
class RawSubprocessCall:
    path: str
    line: int
    qualname: str
    method: str
    source: str

    @property
    def key(self) -> tuple[str, str, str]:
        return (self.path, self.qualname, self.method)


@dataclass(frozen=True, slots=True)
class AllowedRawSubprocessUse:
    path: str
    qualname: str
    method: str
    reason: str
    expected_count: int = 1

    @property
    def key(self) -> tuple[str, str, str]:
        return (self.path, self.qualname, self.method)


@dataclass(frozen=True, slots=True)
class ExpandedAllowedUse:
    entry: AllowedRawSubprocessUse
    actual_count: int


@dataclass(frozen=True, slots=True)
class SubprocessGuardAudit:
    scanned_files: int
    allowlist_entries: int
    raw_calls: tuple[RawSubprocessCall, ...]
    unexpected: tuple[RawSubprocessCall, ...]
    stale_allowlist: tuple[AllowedRawSubprocessUse, ...]
    expanded_allowlist: tuple[ExpandedAllowedUse, ...]

    @property
    def ok(self) -> bool:
        return (
            not self.unexpected
            and not self.stale_allowlist
            and not self.expanded_allowlist
        )


ALLOWLIST: tuple[AllowedRawSubprocessUse, ...] = (
    AllowedRawSubprocessUse(
        "src/molt/cache_eviction.py",
        "schedule_installed_retention",
        "Popen",
        "dispatches packaged cache retention in an independent process group; the child owns the existing prune lock and a retained log",
    ),
    AllowedRawSubprocessUse(
        "src/molt/process_spawn.py",
        "forward_command",
        "process.kill",
        "terminates only its own unreaped forwarded Windows child after a failed wait; its durable ProcessStateUse retains custody",
    ),
    AllowedRawSubprocessUse(
        "tools/trunk_loop.py",
        "FarmHold.close",
        "process.kill",
        "stops only its own SSH client, after that client's input closed and its bounded wait ended",
    ),
    AllowedRawSubprocessUse(
        "src/molt/process_guard.py",
        "run_completed_command",
        "process.kill",
        "bounded metadata probe cleanup targets only its exact unreaped Popen child; ProcessStateUse retains failed-observation custody",
        expected_count=2,
    ),
    AllowedRawSubprocessUse(
        "tests/test_batch_compile_client.py",
        "test_batch_reader_start_failure_and_failed_cleanup_survive_gc.capture",
        "Popen",
        "independent actual-child oracle intercepts the production birth and records only that child for bounded cleanup",
    ),
    AllowedRawSubprocessUse(
        "tests/test_batch_compile_client.py",
        "test_batch_reader_start_failure_and_failed_cleanup_survive_gc",
        "process.terminate",
        "bounded cleanup targets only the child this adversarial reader-start oracle created",
    ),
    AllowedRawSubprocessUse(
        "tests/test_molt_accel_client.py",
        "test_dead_worker_buffered_stdin_cleanup_preserves_replacement",
        "process.terminate",
        "models a worker that dies mid-send by stopping only the stub child the client under test spawned; "
        "the unreaped Popen handle pins that child, and the guard's verified kill refuses its own process group",
    ),
    AllowedRawSubprocessUse(
        "tests/test_molt_dev.py",
        "test_detached_invalid_ack_retains_parent_use_after_exception_gc",
        "process.terminate",
        "releases only the actual fixture child after the invalid-handoff lifetime oracle finishes",
    ),
    AllowedRawSubprocessUse(
        "tests/test_molt_dev.py",
        "test_detached_retry_preserves_unresolved_birth_and_requires_worker_disposition",
        "process.kill",
        "bounded escalation targets only the actual fixture-owned startup worker after its release timeout",
    ),
    AllowedRawSubprocessUse(
        "tests/tools/test_command_execution.py",
        "test_guard_resource_owner_survives_gc_after_unresolved_wait",
        "process.terminate",
        "bounded final cleanup targets only the independently launched fixture worker retained by the unresolved guard owner",
    ),
    AllowedRawSubprocessUse(
        "tests/tools/test_cross_run_memory_guard.py",
        "test_trunk_posix_child_outlives_launcher_and_owns_new_session",
        "run",
        "the oracle needs the detached child to leave the launcher's session, which a descendant-closing guard forbids; the launcher has a 10 s timeout and the child exits by its own 15 s deadline after the finally-written release",
    ),
    AllowedRawSubprocessUse(
        "tests/tools/test_proof_queue.py",
        "test_proof_queue_detached_use_survives_startup_and_failed_observation.launch",
        "Popen",
        "independent actual detached-worker oracle intercepts production launch and retains the child through release and bounded wait",
    ),
    AllowedRawSubprocessUse(
        "tests/tools/test_proof_queue.py",
        "test_detached_handoff_error_preserves_actual_child_row.launch",
        "Popen",
        "actual SQLite row/child-death oracle uses its own process and finite stdin/exit rendezvous",
    ),
    AllowedRawSubprocessUse(
        "tests/tools/test_proof_queue.py",
        "test_detached_handoff_error_preserves_actual_child_row",
        "process.kill",
        "bounded cleanup escalates only this row-oracle own unreaped child after communication failure",
    ),
    AllowedRawSubprocessUse(
        "tests/tools/test_uv_project_env.py",
        "test_windows_forward_retains_actual_child_use_after_failed_cleanup_and_gc.start",
        "Popen",
        "independent Windows-forward branch oracle records only its real created child and waits through explicit release",
    ),
    AllowedRawSubprocessUse(
        "tests/tools/test_windows_process_api.py",
        "test_process_liveness_native_self_absent_exit259_and_query_failure",
        "process.terminate",
        "native query-negative control terminates only its own known sleeping child before bounded wait",
    ),
    AllowedRawSubprocessUse(
        "tests/process_guard_common.py",
        "close_owned_multiprocessing_child",
        "process.terminate",
        "direct multiprocessing observers own their exact child handle; "
        "shared bounded cleanup targets only that caller-created child",
    ),
    AllowedRawSubprocessUse(
        "tests/process_guard_common.py",
        "close_owned_multiprocessing_child",
        "process.kill",
        "escalates only that same unreaped multiprocessing observer after a bounded terminate/join",
    ),
    AllowedRawSubprocessUse(
        "tests/test_molt_queue_cli.py",
        "_real_queue_cli",
        "Popen",
        "bounded real queue CLI ownership test; explicit child wait/termination "
        "and socket rendezvous retain detached fixture custody through completion",
    ),
    AllowedRawSubprocessUse(
        "tests/test_molt_queue_cli.py",
        "_real_queue_cli",
        "process.terminate",
        "terminates only the fixture-owned public CLI child during bounded cleanup",
    ),
    AllowedRawSubprocessUse(
        "tests/test_molt_queue_cli.py",
        "_real_queue_cli",
        "process.kill",
        "kills only the fixture-owned public CLI child after its termination wait expires",
    ),
    AllowedRawSubprocessUse(
        "src/molt/process_spawn.py",
        "forward_command",
        "Popen",
        "Windows counterpart of POSIX exec: wait for the forwarded command's "
        "actual status; the command or existing outer guard owns descendants",
    ),
    AllowedRawSubprocessUse(
        "tools/venv_exec.py",
        "<module>",
        "call",
        "Windows counterpart of the bootstrap's POSIX re-exec without site "
        "hooks: one child runs this launcher again and its status is the exit "
        "status; that child's forward_command owns the command",
    ),
    AllowedRawSubprocessUse(
        "tools/memory_guard_core/process_custody.py",
        "ChildExecutionClock.send_signal",
        "os.kill",
        "memory guard signal primitive for its own reserved, not-yet-reaped child",
    ),
    AllowedRawSubprocessUse(
        "tools/release_matrix_acceptance.py",
        "source_admission_problems.git",
        "run",
        "bounded git metadata probe of release source admission",
    ),
    AllowedRawSubprocessUse(
        "tools/ci_cargo_cache.py",
        "prune_workspace_artifacts",
        "run",
        "bounded `cargo clean --workspace` runs (one per profile) in the CI "
        "cache save step, which runs under the runner's bare python3 outside "
        "the project environment",
    ),
    AllowedRawSubprocessUse(
        "tools/ci_cargo_cache.py",
        "_gh_json",
        "run",
        "bounded GitHub cache listing in the cache-retention workflow, which "
        "runs under the runner's bare python3 outside the project environment",
    ),
    AllowedRawSubprocessUse(
        "tools/ci_cargo_cache.py",
        "retain_newest_cargo_caches",
        "run",
        "bounded GitHub cache deletion, one API call per superseded entry, in "
        "the cache-retention workflow's bare python3",
    ),
    AllowedRawSubprocessUse(
        "tests/test_backend_daemon_suite_custody.py",
        "test_fork_child_does_not_keep_suite_eof_alive",
        "os.kill",
        "terminates the single forked child this custody test owns",
    ),
    AllowedRawSubprocessUse(
        "tests/tools/test_memory_guard_windows_sampling.py",
        "test_pid_alive_counts_an_exited_unreaped_child_dead_and_never_reaps_it",
        "os.kill",
        "signal-0 probe that the exited child this test owns is still listed "
        "unreaped (a zombie); never sends a signal",
    ),
    AllowedRawSubprocessUse(
        "tests/test_molt_dev.py",
        "test_land_wait_fails_when_its_runner_supervisor_dies_without_rc",
        "os.kill",
        "kills the one detached supervisor this test started, then probes that "
        "it stays listed unreaped",
        expected_count=2,
    ),
    AllowedRawSubprocessUse(
        "tests/test_molt_dev.py",
        "test_land_wait_counts_every_runner_that_may_still_land",
        "os.kill",
        "kills the one detached supervisor this test started",
        expected_count=1,
    ),
    AllowedRawSubprocessUse(
        "tests/test_child_clock_custody.py",
        "test_actual_posix_owned_signal_keeps_child_reserved_until_reap",
        "Popen",
        "the raw POSIX child is the ChildExecutionClock custody subject",
    ),
    AllowedRawSubprocessUse(
        "tests/test_memory_guard_tool.py",
        "_signal_guard_parent",
        "Popen",
        "the guard parent is the subject: the test sends it the operator's "
        "SIGTERM and checks the grace its guarded child receives",
    ),
    AllowedRawSubprocessUse(
        "tests/test_memory_guard_tool.py",
        "test_process_group_probe_observes_an_exited_group_until_its_reap",
        "Popen",
        "a `pass` session leader stays an unreaped zombie until the test's "
        "own timer reaps it; the kernel's group answer is the oracle",
    ),
    AllowedRawSubprocessUse(
        "tests/test_child_clock_custody.py",
        "test_actual_posix_owned_signal_keeps_child_reserved_until_reap",
        "process.terminate",
        "terminates the raw POSIX custody subject before and after reap",
        expected_count=2,
    ),
    AllowedRawSubprocessUse(
        "tests/test_child_clock_custody.py",
        "_reserved_session_leader",
        "Popen",
        "the raw POSIX session leader is the custody subject of the enforcer's "
        "observation-free group signal, which its ChildExecutionClock bounds",
    ),
    AllowedRawSubprocessUse(
        "tests/test_child_clock_custody.py",
        "_end_reserved_child",
        "process.kill",
        "kills only that unreaped custody subject, through its clock's lock",
    ),
    AllowedRawSubprocessUse(
        "tools/check_ref_namespaces.py",
        "violations",
        "run",
        "bounded git grep -l file-name metadata for the ref-namespace policy; "
        "standard library only, measured 0.37 s",
    ),
    AllowedRawSubprocessUse(
        "tools/check_commit_attribution.py",
        "_git",
        "run",
        "bounded git rev-list/log message metadata for the commit-attribution "
        "policy; runs before the project environment exists",
    ),
    AllowedRawSubprocessUse(
        "tools/landing_receipt.py",
        "_git",
        "run",
        "bounded git rev-parse metadata for the pre-push landing-receipt check; "
        "runs from a Git hook before the project environment exists",
    ),
    AllowedRawSubprocessUse(
        "tools/check_public_source_boundary.py",
        "_git",
        "run",
        "bounded git ls-files and one path-limited git log for the "
        "public-source boundary gate; runs before the project environment exists",
    ),
    AllowedRawSubprocessUse(
        "tests/tools/test_check_public_source_boundary.py",
        "_git",
        "run",
        "bounded synthetic-repository git helper for the purged-history control",
    ),
    AllowedRawSubprocessUse(
        "tools/ledger_merge.py",
        "_merge_file",
        "run",
        "Git merge driver: Git starts it inside a merge, and its text fallback "
        "runs git merge-file once on the three files Git handed it; stdlib only, "
        "so a merge never depends on the repository's tooling imports",
    ),
    AllowedRawSubprocessUse(
        "tools/proof_plan.py",
        "_run_git",
        "check_output",
        "bounded git diff/ref metadata used only for fail-closed proof selection",
    ),
    AllowedRawSubprocessUse(
        "tools/toolchain_probe.py",
        "run_toolchain_probe",
        "run",
        "five-second content-path and version probes enforcing manifest-owned "
        "toolchain contracts",
    ),
    AllowedRawSubprocessUse(
        "tools/proof_plan.py",
        "_source_tree_changes",
        "check_output",
        "bounded git status metadata proving executable receipts are commit-backed",
    ),
    AllowedRawSubprocessUse(
        "tools/batch_compile_client.py",
        "BatchCompileServerClient.__init__",
        "Popen",
        "interactive batch-build server Popen runs under HarnessExecutionContext, "
        "process-group kwargs, force-close custody, and a repo sentinel",
    ),
    AllowedRawSubprocessUse(
        "tools/batch_compile_client.py",
        "BatchCompileServerClient.force_close",
        "process.terminate",
        "interactive batch-build server fallback closes only the owned direct "
        "child when no guard force-close hook is available",
    ),
    AllowedRawSubprocessUse(
        "tools/batch_compile_client.py",
        "BatchCompileServerClient.force_close",
        "process.kill",
        "interactive batch-build server fallback escalates only the owned direct "
        "child after terminate timeout when no guard force-close hook is available",
    ),
    AllowedRawSubprocessUse(
        "tools/bench.py",
        "_git_rev",
        "run",
        "bounded git metadata probe; benchmark child execution uses MOLT_BENCH guard",
    ),
    AllowedRawSubprocessUse(
        "tools/bench_friends_output.py",
        "_git_rev",
        "run",
        "bounded git metadata probe for friend-suite report provenance; suite "
        "phases use guarded_completed_process",
    ),
    AllowedRawSubprocessUse(
        "tools/bench_wasm.py",
        "_git_rev",
        "run",
        "bounded git metadata probe; wasm build/run phases use MOLT_BENCH guard",
    ),
    AllowedRawSubprocessUse(
        "tools/build_graph_audit.py",
        "run_cargo_metadata",
        "run",
        "bounded cargo metadata probe; no build/test child execution",
    ),
    AllowedRawSubprocessUse(
        "tools/agent_coordination.py",
        "_recall_git",
        "run",
        "bounded read-only git grep/log/for-each-ref/status metadata for the "
        "recall command; --no-optional-locks, 120 s limit, no build or test child",
    ),
    AllowedRawSubprocessUse(
        "tools/agent_coordination.py",
        "run_codex_stall_diagnostic",
        "Popen",
        "interactive Codex stall diagnostic launches tools/memory_guard.py by "
        "default, mirrors child streams live, writes only timing/byte-count "
        "metadata under canonical artifact roots, and force-closes the direct "
        "child on interruption",
    ),
    AllowedRawSubprocessUse(
        "tools/agent_coordination.py",
        "run_codex_stall_diagnostic",
        "process.terminate",
        "interactive Codex stall diagnostic closes only its direct launched child "
        "on KeyboardInterrupt; the launched command is tools/memory_guard.py by "
        "default and no name/process-group sweep is performed",
    ),
    AllowedRawSubprocessUse(
        "tools/agent_coordination.py",
        "run_codex_stall_diagnostic",
        "process.kill",
        "interactive Codex stall diagnostic escalates only the same direct "
        "launched child after terminate timeout; no Codex/Claude name sweep is "
        "performed",
    ),
    AllowedRawSubprocessUse(
        "tools/agent_coordination.py",
        "git_status_paths",
        "run",
        "bounded git status metadata probe used only to recommend focused proof "
        "lanes before agents start long-running work",
    ),
    AllowedRawSubprocessUse(
        "tools/coordination_records.py",
        "harvest_agent_evidence.is_blob",
        "Popen",
        "one git cat-file --batch-check stream per evidence harvest answers "
        "object-existence queries only; the harvest closes its pipes and waits "
        "for the direct child in a finally block",
    ),
    AllowedRawSubprocessUse(
        "tools/coordination_records.py",
        "harvest_agent_evidence.is_blob",
        "run",
        "bounded 10 s git rev-parse --show-object-format probe that selects the "
        "blob hash for the same harvest's cat-file queries",
    ),
    AllowedRawSubprocessUse(
        "tools/check_correspondence.py",
        "_find_repo_root",
        "check_output",
        "bounded git metadata probe used before static file correspondence checks",
    ),
    AllowedRawSubprocessUse(
        "tools/code_search.py",
        "main",
        "run",
        "bounded developer ripgrep helper; not a Molt build/test/bench child lane",
    ),
    AllowedRawSubprocessUse(
        "tools/compile_governor.py",
        "_count_active_compile_processes",
        "run",
        "bounded ps metadata probe for adaptive compile throttling",
    ),
    AllowedRawSubprocessUse(
        "tools/bootstrap_llvm.py",
        "_run",
        "run",
        "bounded toolchain bootstrap command runner used by explicit LLVM setup",
    ),
    AllowedRawSubprocessUse(
        "tools/bootstrap_llvm.py",
        "_tool_version",
        "run",
        "single bounded version probe shared by LLVM tool verification",
    ),
    AllowedRawSubprocessUse(
        "tools/check_perf_freshness.py",
        "_tracked_perf_artifacts",
        "run",
        "bounded git ls-files metadata probe for performance-artifact freshness",
    ),
    AllowedRawSubprocessUse(
        "tools/check_generator_manifest.py",
        "check_idempotence",
        "run",
        "bounded generator idempotence child with explicit timeout and captured output",
    ),
    AllowedRawSubprocessUse(
        "tools/check_gate_flips.py",
        "_run_count_detector",
        "run",
        "bounded checked-in detector argv; repository data cannot become shell syntax",
    ),
    AllowedRawSubprocessUse(
        "tools/command_execution.py",
        "CommandExecutor.start_owned",
        "Popen",
        "single typed-argv start boundary for caller-owned and detached tool processes",
    ),
    AllowedRawSubprocessUse(
        "tools/cargo_lock_audit.py",
        "_run_cargo",
        "run",
        "bounded cargo-deny/cargo-audit child per tracked workspace inside the proof plan's guard",
    ),
    AllowedRawSubprocessUse(
        "tools/dependency_manifests.py",
        "tracked_manifest_dirs",
        "run",
        "bounded git ls-files metadata probe listing tracked dependency manifests",
    ),
    AllowedRawSubprocessUse(
        "tools/check_rustfmt.py",
        "_run_git",
        "run",
        "bounded git metadata probe selecting Rust files for repo-owned formatting",
    ),
    AllowedRawSubprocessUse(
        "tools/check_rustfmt.py",
        "_rustfmt_stdout",
        "run",
        "bounded rustfmt stdout child for no-op-safe Rust formatting writes",
    ),
    AllowedRawSubprocessUse(
        "tools/check_rustfmt.py",
        "_run_rustfmt",
        "run",
        "bounded rustfmt check child for selected human Rust files",
    ),
    AllowedRawSubprocessUse(
        "tools/check_rust_toolchain.py",
        "_run",
        "run",
        "bounded git/rustup/rustc/cargo metadata probes for Rust toolchain contract checks",
    ),
    AllowedRawSubprocessUse(
        "tools/dirty_tree_landing_audit.py",
        "_run_git",
        "run",
        "bounded git metadata/status probe for landing-safety diagnostics",
    ),
    AllowedRawSubprocessUse(
        "src/molt/process_model.py",
        "sample_processes_posix",
        "run",
        "memory guard POSIX process sampler",
    ),
    AllowedRawSubprocessUse(
        "src/molt/windows_process_snapshot.py",
        "_windows_process_snapshot_rows_hard_timeout",
        "run",
        "memory guard Windows process snapshot helper with a hard timeout",
    ),
    AllowedRawSubprocessUse(
        "tools/proof_queue_pkg/state.py",
        "_git_snapshot.run_git",
        "run",
        "bounded git snapshot probe recorded with every proof-queue row",
    ),
    AllowedRawSubprocessUse(
        "tools/proof_queue_pkg/custody.py",
        "_launch_queued_command",
        "Popen",
        "proof queue custody boundary launching guarded proof commands with logs and contention keys",
    ),
    AllowedRawSubprocessUse(
        "tools/proof_queue_pkg/custody.py",
        "_launch_detached_runner",
        "Popen",
        "proof queue detached runner custody boundary records run id, command, and log path",
    ),
    AllowedRawSubprocessUse(
        "tools/linux_vm.py",
        "LocalHost.start_service",
        "Popen",
        "`limactl start` leaves Lima's hostagent running and Lima owns its "
        "lifecycle (`limactl stop` ends it); the guard closes every descendant "
        "when its command returns and so killed both hostagents (HF-471). Own "
        "session, a deadline on limactl alone through wait_owned, output to "
        "anonymous files, an environment without the guard's token, marker and "
        "scratch, no descendant custody; apply refuses under an enclosing "
        "memory guard and then requires Lima to list the VM as running",
    ),
    AllowedRawSubprocessUse(
        "tests/test_agent_contract_budget.py",
        "_tracked_agent_docs",
        "run",
        "bounded git ls-files metadata probe for agent-doc budget tests",
    ),
    AllowedRawSubprocessUse(
        "tests/process_guard_common.py",
        "start_owned_test_process",
        "Popen",
        "single platform process-group boundary for caller-owned interactive test children",
    ),
    AllowedRawSubprocessUse(
        "tests/process_guard_common.py",
        "run_custody_subject_process",
        "run",
        "single typed and deadline-bounded boundary for processes whose raw custody behavior is the test subject",
    ),
    AllowedRawSubprocessUse(
        "tools/command_execution.py",
        "CommandExecutor.wait_owned",
        "process.terminate",
        "canonical finite wait cleans only the exact typed-argv process owned by its caller",
    ),
    AllowedRawSubprocessUse(
        "tools/command_execution.py",
        "CommandExecutor.wait_owned",
        "process.kill",
        "canonical finite wait escalates only its exact unreaped owned process",
    ),
    AllowedRawSubprocessUse(
        "tools/rust_ir_verifier.py",
        "RustIrVerifier.close",
        "process.terminate",
        "verifier transport closes only the exact long-lived child it created",
        expected_count=2,
    ),
    AllowedRawSubprocessUse(
        "tools/rust_ir_verifier.py",
        "RustIrVerifier.close",
        "process.kill",
        "verifier transport escalates only its exact unreaped child after bounded terminate custody",
        expected_count=2,
    ),
    AllowedRawSubprocessUse(
        "tools/verify_ir_suite.py",
        "_run_worker_pool_owned.stop_worker",
        "process.terminate",
        "IR supervisor terminates only an exact compiler worker it launched and indexed",
    ),
    AllowedRawSubprocessUse(
        "tools/verify_ir_suite.py",
        "_run_worker_pool_owned.stop_worker",
        "process.kill",
        "IR supervisor escalates only its exact unreaped compiler worker after bounded join custody",
    ),
    AllowedRawSubprocessUse(
        "tests/tools/test_build_graph_audit.py",
        "test_cli_check_exits_zero_on_clean_tree",
        "run",
        "bounded subprocess smoke of build_graph_audit CLI",
    ),
    AllowedRawSubprocessUse(
        "tests/tools/test_dirty_tree_landing_audit.py",
        "_git",
        "run",
        "bounded synthetic-repository git helper for dirty-tree landing audit tests",
    ),
    AllowedRawSubprocessUse(
        "tests/tools/test_dirty_tree_landing_audit.py",
        "test_real_git_index_path_bytes_round_trip_through_json",
        "run",
        "bounded synthetic-repository Git object/index byte-input controls under the suite guard",
        expected_count=2,
    ),
    AllowedRawSubprocessUse(
        "tests/tools/test_command_execution.py",
        "test_executor_loads_process_guard_without_repo_package_importable",
        "run",
        "bounded isolated-interpreter smoke proving the shared command executor "
        "loads its process guard without the repository package importable",
    ),
    AllowedRawSubprocessUse(
        "src/molt/cli/source_extension_toolchain.py",
        "_probe_wasm_source_extension_compiler",
        "run",
        "bounded wasm source-extension compiler probe with explicit timeout",
    ),
    AllowedRawSubprocessUse(
        "src/molt/cli/syntax_facts.py",
        "_CompilerHost.__init__",
        "Popen",
        "interactive molt-backend --stdio child with explicit process custody: "
        "the operation owns its pipes, its stderr goes to a temporary file, and "
        "it exits when the operation closes its stdin",
    ),
    AllowedRawSubprocessUse(
        "src/molt/cli/syntax_facts.py",
        "_CompilerHost.close",
        "process.kill",
        "stops only this operation's own --stdio child, after its stdin closed "
        "and a bounded wait expired",
    ),
    AllowedRawSubprocessUse(
        "tools/memory_guard.py",
        "main",
        "run",
        "Windows hidden-argv custody runs the internal memory_guard worker "
        "without exposing the guarded command on the parent argv",
    ),
    AllowedRawSubprocessUse(
        "tools/memory_guard.py",
        "run_guarded",
        "Popen",
        "lowest-level guarded subprocess implementation",
    ),
    AllowedRawSubprocessUse(
        "tools/memory_guard.py",
        "run_guarded.terminate_direct_child_handle",
        "process.terminate",
        "memory guard graceful cleanup targets only its captured direct child handle",
    ),
    AllowedRawSubprocessUse(
        "tools/memory_guard.py",
        "run_guarded.terminate_direct_child_handle",
        "process.kill",
        "memory guard escalation targets only the same captured direct child handle",
    ),
    AllowedRawSubprocessUse(
        "tools/proof_queue_pkg/custody.py",
        "_terminate_queue_owned_guard_process",
        "process.terminate",
        "proof queue graceful cancellation targets only its owned guard process",
    ),
    AllowedRawSubprocessUse(
        "tools/proof_queue_pkg/custody.py",
        "_terminate_queue_owned_guard_process",
        "process.kill",
        "proof queue escalation targets only the same owned guard process",
    ),
    AllowedRawSubprocessUse(
        "tools/memory_guard_core/process_custody.py",
        "_process_group_exited_or_unobservable.absence",
        "os.killpg",
        "memory guard process-group existence probe with signal 0 after a "
        "scoped termination attempt; not signal authority",
    ),
    AllowedRawSubprocessUse(
        "tools/memory_guard_core/process_custody.py",
        "reserved_group_exit_census",
        "os.killpg",
        "memory guard signal-0 probe of the exited, still-unreaped root's own "
        "group before its exit census; not signal authority",
    ),
    AllowedRawSubprocessUse(
        "tools/memory_guard_core/process_custody.py",
        "RootGroupAbsence.observe",
        "os.killpg",
        "guard-internal positive-PGID signal-0 existence probe; only ESRCH "
        "produces scoped absence, never process termination authority",
    ),
    AllowedRawSubprocessUse(
        "tools/memory_guard_core/process_custody.py",
        "_send_pid_signal_action",
        "os.kill",
        "memory guard watched-root and escaped-PID signal primitive",
    ),
    AllowedRawSubprocessUse(
        "tools/memory_guard_core/process_custody.py",
        "_send_process_group_signal_action",
        "os.killpg",
        "memory guard watched process-group signal primitive",
    ),
    AllowedRawSubprocessUse(
        "src/molt/pytest_memory_guard_bootstrap.py",
        "handoff_to_outer_guard",
        "run",
        "Windows import-time custody handoff waits for tools/memory_guard.py "
        "and exits the bootstrap process with the guarded result",
    ),
    AllowedRawSubprocessUse(
        "tools/profile.py",
        "_git_rev",
        "run",
        "bounded git metadata probe; profiling commands use MOLT_BENCH guard",
    ),
    AllowedRawSubprocessUse(
        "tools/perf_scoreboard.py",
        "_metadata_probe",
        "run",
        "single bounded read-only host metadata probe for pgrep/sysctl/ps/pmset/"
        "git/version checks; workload and profiling children use guard custody",
    ),
    AllowedRawSubprocessUse(
        "tools/perf_scoreboard.py",
        "_profiling_popen",
        "Popen",
        "single interactive profiling child launcher with MOLT_BENCH process-group "
        "custody and shared force-close cleanup",
    ),
    AllowedRawSubprocessUse(
        "tools/secret_guard.py",
        "_run",
        "run",
        "bounded git diff/show helper for static secret scanning",
    ),
    AllowedRawSubprocessUse(
        "tools/perf_authority.py",
        "_git_output",
        "run",
        "bounded git metadata probe for performance-authority provenance",
    ),
    AllowedRawSubprocessUse(
        "tools/perf_authority.py",
        "git_rev_is_ancestor_of_origin",
        "run",
        "bounded git ancestry probe for performance-authority freshness",
    ),
    AllowedRawSubprocessUse(
        "tests/cli/test_backend_daemon_sequential.py",
        "daemon_socket",
        "Popen",
        "interactive daemon fixture uses CLI test process-group custody and close",
    ),
    AllowedRawSubprocessUse(
        "tests/cli/test_cli_import_collection.py",
        "test_internal_batch_build_server_ping_shutdown_roundtrip",
        "Popen",
        "interactive stdin/stdout protocol test uses CLI test process-group custody",
    ),
    AllowedRawSubprocessUse(
        "tests/cli/process_guard.py",
        "guarded_cli_test_popen",
        "Popen",
        "interactive CLI test child runs as tools/memory_guard.py wrapper with "
        "MOLT_CLI_TEST limits, process-group custody, and force-close helper",
    ),
    AllowedRawSubprocessUse(
        "tests/test_tkinter_phase0_wrappers.py",
        "_run_probe",
        "run",
        "bounded runtime-compat bootstrap probe that injects a custom intrinsic table",
    ),
    AllowedRawSubprocessUse(
        "tests/test_wasm_split_runtime.py",
        "_run_split_worker_live",
        "Popen",
        "interactive wrangler live-worker probe applies wasm-test process-group "
        "custody and explicit force-close cleanup",
    ),
    AllowedRawSubprocessUse(
        "tests/test_wasm_split_runtime.py",
        "_run_split_worker_live._terminate_worker_tree",
        "os.killpg",
        "interactive wrangler live-worker probe force-closes its own child group",
    ),
    AllowedRawSubprocessUse(
        "src/molt/cli/command_runtime.py",
        "_run_completed_command",
        "run",
        "CLI subprocess helper's explicit unguarded branch for opt-out call sites",
    ),
    AllowedRawSubprocessUse(
        "src/molt/process_model.py",
        "pid_alive",
        "os.kill",
        "the one POSIX pid-liveness probe (signal 0); not signal authority",
    ),
    AllowedRawSubprocessUse(
        "src/molt/toolchain_identity.py",
        "probe_executable",
        "run",
        "timeout-bounded native tool version probe under shared executable generation custody",
    ),
    AllowedRawSubprocessUse(
        "src/molt/process_guard.py",
        "run_completed_command",
        "Popen",
        "single typed-argv boundary for explicitly bounded metadata probes",
    ),
    AllowedRawSubprocessUse(
        "src/molt/cli/backend_execution.py",
        "_start_backend_daemon",
        "Popen",
        "backend daemon start uses HarnessExecutionContext, process-group kwargs, "
        "and repo-sentinel startup custody",
    ),
    AllowedRawSubprocessUse(
        "src/molt_accel/client.py",
        "MoltClient._ensure_process",
        "Popen",
        "stdio accelerator client starts only its configured worker command as a "
        "direct child and owns that child through MoltClient.close",
    ),
    AllowedRawSubprocessUse(
        "src/molt_accel/client.py",
        "MoltClient._close_locked",
        "process.terminate",
        "stdio accelerator client closes only its owned direct worker child; no "
        "name, ancestor, or process-group cleanup is performed",
    ),
    AllowedRawSubprocessUse(
        "src/molt_accel/client.py",
        "MoltClient._close_locked",
        "process.kill",
        "stdio accelerator client escalates only its owned direct worker child "
        "after terminate timeout",
    ),
    AllowedRawSubprocessUse(
        "packaging/bootstrap.py",
        "_prepare_environment",
        "run",
        "installed launcher bootstraps before repository tooling is importable; "
        "one explicit locked uv setup and one offline read-only readiness check "
        "own only the private CLI environment",
        expected_count=2,
    ),
    AllowedRawSubprocessUse(
        "packaging/bootstrap.py",
        "main",
        "call",
        "installed Windows launcher waits for its exact CLI child and propagates "
        "its exit status; this is the product entrypoint, not a developer proof",
    ),
)


class _SubprocessVisitor(ast.NodeVisitor):
    def __init__(self, *, path: str, source_text: str) -> None:
        self.path = path
        self.source_text = source_text
        self._source_lines: list[bytes] | None = None
        self.subprocess_aliases: set[str] = {"subprocess"}
        self.os_aliases: set[str] = {"os"}
        self.direct_imports: dict[str, str] = {}
        self.direct_os_imports: dict[str, str] = {}
        self.stack: list[str] = []
        self.constant_scopes: list[dict[str, object]] = [{}]
        self.calls: list[RawSubprocessCall] = []
        # Handlers are stable during one scan; analysis state remains mutable.
        # Bound methods retain this visitor, so scan_observation clears these
        # references in its finally path, including when a handler raises.
        self._visit_handlers: dict[type[ast.AST], Callable[[ast.AST], None]] = {}

    def visit(self, node: ast.AST) -> None:
        node_type = type(node)
        handler = self._visit_handlers.get(node_type)
        if handler is None:
            handler = self._resolve_visit_handler(node_type)
            self._visit_handlers[node_type] = handler
        return handler(node)

    def _resolve_visit_handler(
        self, node_type: type[ast.AST]
    ) -> Callable[[ast.AST], None]:
        # Retain NodeVisitor's inherited-method and unknown-node behavior.
        return getattr(self, "visit_" + node_type.__name__, self.generic_visit)

    def visit_Import(self, node: ast.Import) -> None:
        for alias in node.names:
            if alias.name == "subprocess":
                self.subprocess_aliases.add(alias.asname or "subprocess")
            if alias.name == "os":
                self.os_aliases.add(alias.asname or "os")
        self.generic_visit(node)

    def visit_ImportFrom(self, node: ast.ImportFrom) -> None:
        if node.module == "subprocess":
            for alias in node.names:
                if alias.name in SUBPROCESS_METHODS:
                    self.direct_imports[alias.asname or alias.name] = alias.name
        if node.module == "os":
            for alias in node.names:
                if alias.name in OS_SIGNAL_METHODS | OS_SHELL_METHODS:
                    self.direct_os_imports[alias.asname or alias.name] = alias.name
        self.generic_visit(node)

    def visit_ClassDef(self, node: ast.ClassDef) -> None:
        self.stack.append(node.name)
        self.constant_scopes.append({})
        self.generic_visit(node)
        self.constant_scopes.pop()
        self.stack.pop()

    def visit_FunctionDef(self, node: ast.FunctionDef) -> None:
        self._visit_function(node)

    def visit_AsyncFunctionDef(self, node: ast.AsyncFunctionDef) -> None:
        self._visit_function(node)

    def _visit_function(self, node: ast.FunctionDef | ast.AsyncFunctionDef) -> None:
        self.stack.append(node.name)
        self.constant_scopes.append({})
        arguments = [
            *node.args.posonlyargs,
            *node.args.args,
            *node.args.kwonlyargs,
        ]
        if node.args.vararg is not None:
            arguments.append(node.args.vararg)
        if node.args.kwarg is not None:
            arguments.append(node.args.kwarg)
        for argument in arguments:
            self.constant_scopes[-1][argument.arg] = _UNRESOLVED_CONSTANT
        self.generic_visit(node)
        self.constant_scopes.pop()
        self.stack.pop()

    def visit_Assign(self, node: ast.Assign) -> None:
        value = self._constant_value(node.value)
        for target in node.targets:
            self._bind_constant(target, value)
        self.generic_visit(node)

    def visit_AnnAssign(self, node: ast.AnnAssign) -> None:
        value = None if node.value is None else self._constant_value(node.value)
        self._bind_constant(node.target, value)
        self.generic_visit(node)

    def visit_AugAssign(self, node: ast.AugAssign) -> None:
        self._bind_constant(node.target, None)
        self.generic_visit(node)

    def visit_Call(self, node: ast.Call) -> None:
        methods: list[str] = []
        method = self._raw_call_method(node.func)
        if method is not None:
            methods.append(method)
        if self._is_shell_execution(node, method=method):
            methods.append("shell.exec")
        command = self._executed_constant_command(node, method=method)
        if command is not None and any(
            pattern in command for pattern in SHELL_KILL_PATTERNS
        ):
            methods.append("shell.kill")
        if methods:
            source = self._source_segment(node)
            if source is not None:
                source = " ".join(source.strip().split())
            for method in methods:
                self.calls.append(
                    RawSubprocessCall(
                        path=self.path,
                        line=node.lineno,
                        qualname=".".join(self.stack) if self.stack else "<module>",
                        method=method,
                        source=f"{method}(...)" if source is None else source,
                    )
                )
        self.generic_visit(node)

    def _source_segment(self, node: ast.Call) -> str | None:
        try:
            first, last = node.lineno - 1, node.end_lineno
            column, end_column = node.col_offset, node.end_col_offset
        except AttributeError:
            return None
        if last is None or end_column is None:
            return None
        last -= 1
        if self._source_lines is None:
            # Bytes split only CR/LF/CRLF, as Python's parser does, and retain
            # UTF-8 byte columns. The terminal empty line matches ast's index.
            self._source_lines = [
                *self.source_text.encode().splitlines(keepends=True),
                b"",
            ]
        lines = self._source_lines
        if first == last:
            return lines[first][column:end_column].decode()
        return b"".join(
            [
                lines[first][column:],
                *lines[first + 1 : last],
                lines[last][:end_column],
            ]
        ).decode()

    def _bind_constant(self, target: ast.expr, value: object | None) -> None:
        if isinstance(target, (ast.List, ast.Tuple)):
            for item in target.elts:
                self._bind_constant(item, None)
            return
        if isinstance(target, ast.Starred):
            self._bind_constant(target.value, None)
            return
        if isinstance(target, ast.Name):
            self.constant_scopes[-1][target.id] = (
                _UNRESOLVED_CONSTANT if value is None else value
            )

    def _constant_value(self, node: ast.expr) -> object | None:
        if isinstance(node, ast.Constant) and isinstance(node.value, (str, bool)):
            return node.value
        if isinstance(node, ast.Name):
            for scope in reversed(self.constant_scopes):
                if node.id in scope:
                    value = scope[node.id]
                    return None if value is _UNRESOLVED_CONSTANT else value
            method = self.direct_imports.get(node.id)
            if method is not None:
                return _RawCallable(method)
            method = self.direct_os_imports.get(node.id)
            if method is not None:
                return _RawCallable(f"os.{method}")
            return None
        if isinstance(node, (ast.List, ast.Tuple)):
            items = [self._constant_value(item) for item in node.elts]
            if all(isinstance(item, str) for item in items):
                return tuple(items)
        if isinstance(node, ast.Attribute):
            method = self._raw_call_method(node)
            return None if method is None else _RawCallable(method)
        if (
            isinstance(node, ast.Call)
            and isinstance(node.func, ast.Name)
            and node.func.id == "getattr"
            and not any("getattr" in scope for scope in self.constant_scopes)
            and 2 <= len(node.args) <= 3
            and not node.keywords
        ):
            attribute = self._constant_value(node.args[1])
            if isinstance(attribute, str):
                return self._constant_value(
                    ast.Attribute(value=node.args[0], attr=attribute, ctx=ast.Load())
                )
        return None

    def _executed_constant_command(
        self, node: ast.Call, *, method: str | None
    ) -> str | None:
        if method not in SUBPROCESS_METHODS | {"os.system", "os.popen"}:
            return None
        if not node.args:
            return None
        value = self._constant_value(node.args[0])
        if isinstance(value, str):
            return value
        if isinstance(value, tuple):
            words: list[str] = []
            for item in value:
                if not isinstance(item, str):
                    return None
                words.append(item)
            return " ".join(words)
        return None

    def _is_shell_execution(self, node: ast.Call, *, method: str | None) -> bool:
        if method in {"os.system", "os.popen"}:
            return True
        if method not in SUBPROCESS_METHODS:
            return False
        for keyword in node.keywords:
            if keyword.arg != "shell":
                continue
            return self._constant_value(keyword.value) is True
        return False

    def _raw_call_method(self, node: ast.expr) -> str | None:
        if isinstance(node, (ast.Name, ast.Call)):
            value = self._constant_value(node)
            if isinstance(value, _RawCallable):
                return value.method
            if isinstance(node, ast.Name) and any(
                node.id in scope for scope in self.constant_scopes
            ):
                return None
        method = self._subprocess_method(node)
        if method is not None:
            return method
        method = self._os_shell_method(node)
        if method is not None:
            return method
        method = self._os_signal_method(node)
        if method is not None:
            return method
        return self._process_object_signal_method(node)

    def _subprocess_method(self, node: ast.expr) -> str | None:
        if (
            isinstance(node, ast.Attribute)
            and isinstance(node.value, ast.Name)
            and node.value.id in self.subprocess_aliases
            and node.attr in SUBPROCESS_METHODS
        ):
            return node.attr
        if isinstance(node, ast.Name):
            return self.direct_imports.get(node.id)
        return None

    def _os_signal_method(self, node: ast.expr) -> str | None:
        if (
            isinstance(node, ast.Attribute)
            and isinstance(node.value, ast.Name)
            and node.value.id in self.os_aliases
            and node.attr in OS_SIGNAL_METHODS
        ):
            return f"os.{node.attr}"
        if isinstance(node, ast.Name):
            method = self.direct_os_imports.get(node.id)
            if method is not None:
                return f"os.{method}"
        return None

    def _os_shell_method(self, node: ast.expr) -> str | None:
        if (
            isinstance(node, ast.Attribute)
            and isinstance(node.value, ast.Name)
            and node.value.id in self.os_aliases
            and node.attr in OS_SHELL_METHODS
        ):
            return f"os.{node.attr}"
        if isinstance(node, ast.Name):
            method = self.direct_os_imports.get(node.id)
            if method in OS_SHELL_METHODS:
                return f"os.{method}"
        return None

    def _process_object_signal_method(self, node: ast.expr) -> str | None:
        if (
            isinstance(node, ast.Attribute)
            and node.attr in PROCESS_OBJECT_SIGNAL_METHODS
        ):
            return f"process.{node.attr}"
        return None


def _normalize_path(path: Path, *, root: Path) -> str:
    return path.resolve().relative_to(root.resolve()).as_posix()


def _is_excluded(path: Path, *, root: Path) -> bool:
    rel = _normalize_path(path, root=root)
    return any(rel.startswith(prefix) for prefix in EXCLUDED_PREFIXES)


def _iter_python_files(paths: Sequence[Path], *, root: Path) -> Iterable[Path]:
    seen: set[Path] = set()
    for raw_path in paths:
        path = raw_path if raw_path.is_absolute() else root / raw_path
        path = path.resolve()
        if path.is_file():
            candidates = [path]
        else:
            candidates = sorted(path.rglob("*.py"))
        for candidate in candidates:
            if (
                candidate in seen
                or candidate.suffix != ".py"
                or _is_excluded(candidate, root=root)
            ):
                continue
            seen.add(candidate)
            yield candidate


def _is_guard_text_file(path: Path) -> bool:
    return path.name in TEXT_FILE_NAMES or path.suffix in TEXT_FILE_SUFFIXES


def _iter_text_files(paths: Sequence[Path], *, root: Path) -> Iterable[Path]:
    seen: set[Path] = set()
    for raw_path in paths:
        path = raw_path if raw_path.is_absolute() else root / raw_path
        path = path.resolve()
        if path.is_file():
            candidates = [path]
        else:
            candidates = sorted(
                candidate
                for candidate in path.rglob("*")
                if candidate.is_file() and _is_guard_text_file(candidate)
            )
        for candidate in candidates:
            if (
                candidate in seen
                or not _is_guard_text_file(candidate)
                or _is_excluded(candidate, root=root)
            ):
                continue
            seen.add(candidate)
            yield candidate


@dataclass(slots=True)
class PythonSourceObservation:
    """One file's bytes and lazy parses, owned by one streaming audit step.

    This is not a cross-file or persistent cache. Different BOM/filename
    semantics remain distinct parses; warning-free visitors share one AST.
    Compiler diagnostics belong to ast.parse under the caller's warning policy,
    so warning-bearing inputs are reparsed rather than replaying warnings.
    """

    data: bytes
    relative_path: str
    _text: str | None = field(default=None, init=False, repr=False)
    _parses: dict[
        tuple[str, bool],
        tuple[ast.Module | None, SyntaxError | None, tuple[type[Warning], ...]],
    ] = field(default_factory=dict, init=False, repr=False)

    @property
    def text(self) -> str:
        if self._text is None:
            self._text = decoded_text(self.data, encoding="utf-8")
        return self._text

    def tree(
        self,
        *,
        filename: str | None = None,
        strip_bom: bool = False,
        emit_syntax_warnings: bool = True,
    ) -> ast.Module:
        name = self.relative_path if filename is None else filename
        has_bom = strip_bom and self.text.startswith("\ufeff")
        text = self.text[1:] if has_bom else self.text
        key = (name, has_bom)
        if key not in self._parses:
            tree = None
            error = None
            # Discover whether sharing is safe without interpreting warning
            # filters. A warning-free parse is independent of warning policy.
            with warnings.catch_warnings(record=True) as observed:
                warnings.simplefilter("always")
                try:
                    tree = ast.parse(text, filename=name)
                except SyntaxError as exc:
                    error = exc
            self._parses[key] = (
                tree,
                error,
                tuple(warning.category for warning in observed),
            )
        tree, error, categories = self._parses[key]
        if categories:
            if emit_syntax_warnings:
                # CPython can promote a compiler warning to SyntaxError under
                # an error filter. Only the real parser owns that conversion.
                return ast.parse(text, filename=name)
            if any(not issubclass(category, SyntaxWarning) for category in categories):
                # Raw scanning suppresses SyntaxWarning only. Preserve the
                # ambient policy for any other compiler warning category.
                with warnings.catch_warnings():
                    warnings.simplefilter("ignore", SyntaxWarning)
                    return ast.parse(text, filename=name)
        if error is not None:
            raise error
        assert tree is not None
        return tree


def scan_observation(
    source: PythonSourceObservation, rel: str
) -> tuple[RawSubprocessCall, ...]:
    """Apply the raw-call oracle to an already observed source file."""
    tree = source.tree(filename=rel, strip_bom=True, emit_syntax_warnings=False)
    text = source.text.removeprefix("\ufeff")
    visitor = _SubprocessVisitor(path=rel, source_text=text)
    try:
        visitor.visit(tree)
        return tuple(visitor.calls)
    finally:
        visitor._visit_handlers.clear()


def scan_source(data: bytes, rel: str) -> tuple[RawSubprocessCall, ...]:
    """Raw process calls in one source: a pure function of its bytes and path."""
    return scan_observation(PythonSourceObservation(data, rel), rel)


def _scan_file(
    path: Path, *, root: Path, records: ScanRecords | None = None
) -> tuple[RawSubprocessCall, ...]:
    rel = _normalize_path(path, root=root)
    data = path.read_bytes()
    return scan_result(
        records,
        rel,
        data,
        lambda: scan_source(data, rel),
        encode=lambda calls: [
            [call.line, call.qualname, call.method, call.source] for call in calls
        ],
        decode=lambda stored: tuple(
            RawSubprocessCall(rel, int(line), str(qualname), str(method), str(source))
            for line, qualname, method, source in stored
        ),
    )


def _scan_text_file(path: Path, *, root: Path) -> tuple[RawSubprocessCall, ...]:
    rel = _normalize_path(path, root=root)
    source_text = path.read_text(encoding="utf-8", errors="replace")
    calls: list[RawSubprocessCall] = []
    for line_no, line in enumerate(source_text.splitlines(), start=1):
        if any(pattern in line for pattern in SHELL_KILL_PATTERNS):
            calls.append(
                RawSubprocessCall(
                    path=rel,
                    line=line_no,
                    qualname="<text>",
                    method="shell.kill",
                    source=" ".join(line.strip().split()),
                )
            )
    return tuple(calls)


def _scoped_allowlist(
    paths: Sequence[Path],
    text_paths: Sequence[Path],
    *,
    root: Path,
) -> tuple[AllowedRawSubprocessUse, ...]:
    python_targets = tuple((root / path).resolve() for path in paths)
    text_targets = tuple((root / path).resolve() for path in text_paths)
    selected: list[AllowedRawSubprocessUse] = []
    for entry in ALLOWLIST:
        path = (root / entry.path).resolve()
        if path.suffix == ".py":
            targets = python_targets
        elif _is_guard_text_file(path):
            targets = text_targets
        else:
            continue
        # Select by requested scope, not observed calls or existing files:
        # removing a permitted call or its file must still report a stale entry.
        if not _is_excluded(path, root=root) and any(
            path == target or target in path.parents for target in targets
        ):
            selected.append(entry)
    return tuple(selected)


def _audit_scope(
    paths: Sequence[Path] | None,
    *,
    root: Path,
    allowlist: Sequence[AllowedRawSubprocessUse] | None = None,
    text_paths: Sequence[Path] | None = None,
) -> tuple[Sequence[Path], Sequence[Path], Sequence[AllowedRawSubprocessUse]]:
    """Resolve one requested inventory and its exact allowance scope."""
    if paths is None:
        paths = default_targets(root)
    default_scope = tuple(paths) == default_targets(root)
    if text_paths is None:
        text_paths = default_text_targets(root) if default_scope else paths
    if allowlist is None:
        allowlist = (
            ALLOWLIST
            if default_scope
            else _scoped_allowlist(paths, text_paths, root=root)
        )
    return paths, text_paths, allowlist


def audit_paths(
    paths: Sequence[Path] | None = None,
    *,
    root: Path = REPO_ROOT,
    allowlist: Sequence[AllowedRawSubprocessUse] | None = None,
    text_paths: Sequence[Path] | None = None,
    records: ScanRecords | None = None,
) -> SubprocessGuardAudit:
    """Audit the selected inventory; explicit allowlists are checked in full."""
    paths, text_paths, allowlist = _audit_scope(
        paths, root=root, allowlist=allowlist, text_paths=text_paths
    )
    scanned_files = 0
    raw_calls: list[RawSubprocessCall] = []
    for path in _iter_python_files(paths, root=root):
        scanned_files += 1
        raw_calls.extend(_scan_file(path, root=root, records=records))
    for path in _iter_text_files(text_paths, root=root):
        scanned_files += 1
        raw_calls.extend(_scan_text_file(path, root=root))

    return audit_calls(raw_calls, scanned_files=scanned_files, allowlist=allowlist)


def audit_calls(
    raw_calls: Sequence[RawSubprocessCall],
    *,
    scanned_files: int,
    allowlist: Sequence[AllowedRawSubprocessUse],
) -> SubprocessGuardAudit:
    """Apply the sole allowance/count policy to freshly observed calls."""
    allowed_by_key: Mapping[tuple[str, str, str], AllowedRawSubprocessUse] = {
        entry.key: entry for entry in allowlist
    }
    counts = Counter(call.key for call in raw_calls)
    unexpected = tuple(call for call in raw_calls if call.key not in allowed_by_key)
    stale = tuple(entry for entry in allowlist if counts[entry.key] == 0)
    expanded = tuple(
        ExpandedAllowedUse(entry, counts[entry.key])
        for entry in allowlist
        if counts[entry.key] not in {0, entry.expected_count}
    )
    return SubprocessGuardAudit(
        scanned_files=scanned_files,
        allowlist_entries=len(allowlist),
        raw_calls=tuple(raw_calls),
        unexpected=unexpected,
        stale_allowlist=stale,
        expanded_allowlist=expanded,
    )


def _audit_to_dict(audit: SubprocessGuardAudit) -> dict[str, object]:
    return {
        "ok": audit.ok,
        "scanned_files": audit.scanned_files,
        "allowlist_entries": audit.allowlist_entries,
        "raw_call_count": len(audit.raw_calls),
        "unexpected": [asdict(call) for call in audit.unexpected],
        "stale_allowlist": [asdict(entry) for entry in audit.stale_allowlist],
        "expanded_allowlist": [
            {
                "entry": asdict(item.entry),
                "actual_count": item.actual_count,
            }
            for item in audit.expanded_allowlist
        ],
    }


def _format_text(audit: SubprocessGuardAudit) -> str:
    lines: list[str] = []
    if audit.ok:
        lines.append(
            "OK: subprocess guard coverage audit passed "
            f"(scanned_files={audit.scanned_files}, "
            f"raw_calls={len(audit.raw_calls)}, "
            f"allowlist_entries={audit.allowlist_entries})"
        )
        return "\n".join(lines) + "\n"
    lines.append("ERROR: subprocess guard coverage audit failed")
    if audit.unexpected:
        lines.append("Unexpected raw subprocess calls:")
        for call in audit.unexpected:
            lines.append(
                f"- {call.path}:{call.line} {call.qualname} "
                f"subprocess.{call.method}: {call.source}"
            )
    if audit.stale_allowlist:
        lines.append("Stale allowlist entries:")
        for entry in audit.stale_allowlist:
            lines.append(
                f"- {entry.path} {entry.qualname} subprocess.{entry.method}: "
                f"{entry.reason}"
            )
    if audit.expanded_allowlist:
        lines.append("Expanded allowlist entries:")
        for item in audit.expanded_allowlist:
            entry = item.entry
            lines.append(
                f"- {entry.path} {entry.qualname} subprocess.{entry.method}: "
                f"expected {entry.expected_count}, found {item.actual_count}"
            )
    lines.append(
        "Route heavy dev/test/bench subprocesses through "
        "tools.harness_memory_guard or a tests/* process_guard helper. "
        "Only add allowlist entries for bounded metadata probes, guard "
        "internals, or interactive Popen paths with explicit process custody."
    )
    return "\n".join(lines) + "\n"


def _parse_args(argv: Sequence[str] | None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Audit raw subprocess calls against the memory-guard contract."
    )
    parser.add_argument(
        "paths",
        nargs="*",
        type=Path,
        help=(
            "Files or directories whose Python and guard-text inventory and "
            "allowlist entries are audited (defaults to all dev/test/CLI surfaces)."
        ),
    )
    parser.add_argument("--json", action="store_true", help="Emit JSON output.")
    parser.add_argument(
        "--root",
        type=Path,
        default=REPO_ROOT,
        help="checkout to audit; relative paths name its files (default: this repository)",
    )
    return parser.parse_args(argv)


def main(argv: Sequence[str] | None = None, *, scan_records: bool = False) -> int:
    args = _parse_args(argv)
    root = args.root.resolve()
    paths = tuple(args.paths) if args.paths else default_targets(root)
    with open_scan_records(
        "check_subprocess_guard_coverage", owner=__file__, enabled=scan_records
    ) as records:
        audit = audit_paths(paths, root=root, records=records)
    if args.json:
        print(json.dumps(_audit_to_dict(audit), indent=2, sort_keys=True))
    else:
        sys.stdout.write(_format_text(audit))
    return 0 if audit.ok else 1


if __name__ == "__main__":
    raise SystemExit(main(scan_records=True))
