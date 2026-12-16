from __future__ import annotations

from collections.abc import Iterator
import json
import tarfile
import os
from pathlib import Path
import sys

import pytest

from tools import agent_coordination, coordination_records
import time
from tests.process_guard_common import install_module_view


def _identity_fixture_git(repo: Path, *arguments: str) -> str:
    result = agent_coordination._run_context_command(
        "git.fixture",
        ("git", "-c", f"core.hooksPath={repo / '.identity-test-no-hooks'}", *arguments),
        cwd=repo,
    )
    assert result.ok, result.error_payload()
    return result.stdout.strip()


def _archive_payload(path, member):
    with tarfile.open(path) as archive:
        with archive.extractfile(member) as stream:
            return stream.read()


def test_release_work_binds_each_ledger_and_recipe_catalog_to_its_commit(
    monkeypatch,
    tmp_path: Path,
) -> None:
    # Pinned drivers disable replacements for their own custody. This fixture
    # deliberately enables ordinary replacement reads to establish the attack.
    monkeypatch.delenv("GIT_NO_REPLACE_OBJECTS", raising=False)
    repo = tmp_path / "release"
    repo.mkdir()
    _identity_fixture_git(repo, "init", "--initial-branch=main")
    ledger = repo / "docs/agent/V1_HANDOFF_FINDINGS.md"
    ledger.parent.mkdir(parents=True)
    plan = repo / "tools/proof_plan.toml"
    plan.parent.mkdir()
    plan.write_text('[[ci_family]]\nname = "semantic"\n', encoding="utf-8")
    ledger.write_text(
        "## Open\n| HF-1 | defect | evidence |\n| HF-2 | sibling | evidence |\n",
        encoding="utf-8",
    )

    def commit() -> str:
        _identity_fixture_git(repo, "add", ".")
        _identity_fixture_git(
            repo,
            "-c",
            "user.name=Release Test",
            "-c",
            "user.email=release@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            "release state",
        )
        return _identity_fixture_git(repo, "rev-parse", "HEAD")

    published = commit()
    ledger.write_text(
        "## Open\n| HF-2 | sibling | evidence |\n"
        "## Fixed\n| HF-1 | defect | recorded fix |\n",
        encoding="utf-8",
    )
    selected = commit()
    # Both kinds of replacement must be active in ordinary Git reads, yet must
    # not change the ledger/catalog bytes attributed to an immutable source.
    ledger_blob = _identity_fixture_git(
        repo, "rev-parse", f"{selected}:docs/agent/V1_HANDOFF_FINDINGS.md"
    )
    poison = repo / "poison-ledger"
    poison.write_text("## Fixed\n| HF-2 | wrong | replaced blob |\n", encoding="utf-8")
    poison_blob = _identity_fixture_git(repo, "hash-object", "-w", str(poison))
    _identity_fixture_git(repo, "replace", published, selected)
    _identity_fixture_git(repo, "replace", ledger_blob, poison_blob)
    assert "replaced blob" in _identity_fixture_git(
        repo, "show", f"{published}:docs/agent/V1_HANDOFF_FINDINGS.md"
    )
    # A dirty source, even with the same path, is not either committed ledger.
    ledger.write_text("## Fixed\n| HF-2 | wrong | uncommitted |\n", encoding="utf-8")
    record = {
        "task": "family",
        "agent": "owner",
        "path": "record.json",
        "status": "running",
        "release_outcomes": [
            {
                "id": "family",
                "findings": ["HF-1"],
                "depends_on": [],
                "proof_families": ["semantic"],
                "inputs": ["runtime/**"],
            }
        ],
    }
    errors = []
    result = agent_coordination._release_work_context(
        repo, {"origin_main": published, "head": selected}, {"active": [record]}, errors
    )
    assert not errors
    assert result["published"]["source_commit"] == published
    assert result["selected"]["source_commit"] == selected
    assert result["published"]["ledger"] == {"open": 2, "fixed": 0, "total": 2}
    assert result["selected"]["ledger"] == {"open": 1, "fixed": 1, "total": 2}
    assert (
        result["published"]["unplanned_open"]
        == result["selected"]["unplanned_open"]
        == 1
    )
    assert result["selected"]["phase_evidence"] == "NOT_EVALUATED"
    assert result["selected"]["graph"]["findings"][0]["planning"] is None
    assert result["coordination_sources"] == [
        {key: record[key] for key in ("task", "agent", "path", "status")}
    ]
    # An absent proof recipe is a broken binding, not an empty successful graph.
    record["release_outcomes"][0]["proof_families"] = ["missing"]
    errors = []
    rejected = agent_coordination._release_work_context(
        repo, {"origin_main": published, "head": selected}, {"active": [record]}, errors
    )
    assert len(errors) == 2
    assert (
        rejected["published"]["status"]
        == rejected["selected"]["status"]
        == "UNAVAILABLE"
    )


def test_release_work_reads_an_identical_commit_once(
    monkeypatch, tmp_path: Path
) -> None:
    source = "a" * 40
    calls = []

    def read(name, argv, **_kwargs):
        calls.append(tuple(argv))
        text = (
            "## Open\n| HF-1 | defect | evidence |\n"
            if argv[-1].endswith(".md")
            else '[[ci_family]]\nname = "semantic"\n'
        )
        return agent_coordination.ContextCommandResult(
            source=name, command=tuple(argv), return_code=0, stdout=text
        )

    monkeypatch.setattr(agent_coordination, "_run_context_command", read)
    errors = []
    result = agent_coordination._release_work_context(
        tmp_path, {"origin_main": source, "head": source}, {"active": []}, errors
    )
    assert not errors
    assert len(calls) == 2
    assert result["published"] is result["selected"]
    assert result["published"]["unplanned_open"] == 1
    assert result["published"]["graph"]["findings"][0]["planning"] == "UNPLANNED"


@pytest.mark.parametrize("detached", [False, True])
def test_coordination_record_git_identity_in_linked_worktree(
    monkeypatch, tmp_path: Path, detached: bool
) -> None:
    repo = tmp_path / "main checkout"
    repo.mkdir()
    _identity_fixture_git(repo, "init", "--initial-branch=main")
    commit_arguments = (
        "-c",
        "user.name=Coordination Test",
        "-c",
        "user.email=coordination@example.invalid",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "--allow-empty",
        "-m",
        "identity fixture",
    )
    _identity_fixture_git(repo, *commit_arguments)
    main_head = _identity_fixture_git(repo, "rev-parse", "HEAD")
    linked = tmp_path / "linked checkout"
    _identity_fixture_git(
        repo, "worktree", "add", "-b", "feature/identity", str(linked)
    )
    # A different worktree HEAD catches accidentally reading the common HEAD.
    _identity_fixture_git(linked, *commit_arguments)
    head = _identity_fixture_git(linked, "rev-parse", "HEAD")
    assert head != main_head
    _identity_fixture_git(repo, "pack-refs", "--all")
    if detached:
        _identity_fixture_git(linked, "checkout", "--detach", head)
    assert (linked / ".git").is_file()
    expected_branch = "detached" if detached else "feature/identity"

    monkeypatch.setattr(agent_coordination, "environment_snapshot", lambda _root: {})
    record = agent_coordination.build_record(
        repo_root=linked,
        task="identity",
        report_path=linked / "logs" / "agents" / "identity" / "report.md",
        role="implementer",
        lane="parent-owned-proof",
        status="running",
        target_root="target",
        owned_paths=["tools/agent_coordination.py"],
        agent="agent-test",
        session="identity-test",
        created_at="2026-09-14T00:00:00Z",
    )
    assert (record["branch"], record["commit"]) == (expected_branch, head[:12])
    context = agent_coordination._git_agent_context(linked, [])
    assert (context["branch"], context["head"]) == (expected_branch, head)
    assert agent_coordination.read_git_identity(repo) == ("main", main_head[:12])


def test_read_git_identity_without_repository(tmp_path: Path) -> None:
    assert agent_coordination.read_git_identity(tmp_path) == ("unknown", "unknown")


def test_read_git_identity_with_unborn_branch(tmp_path: Path) -> None:
    _identity_fixture_git(tmp_path, "init", "--initial-branch=unborn")
    assert agent_coordination.read_git_identity(tmp_path) == ("unborn", "unknown")


def test_read_git_identity_preserves_command_failure_as_unknown(
    monkeypatch, tmp_path: Path
) -> None:
    def failed(source, command, *, cwd, timeout=30.0):
        return agent_coordination.ContextCommandResult(
            source=source,
            command=tuple(command),
            return_code=None,
            failure_kind="spawn_error",
            failure_message="Git unavailable",
        )

    monkeypatch.setattr(agent_coordination, "_run_context_command", failed)
    assert agent_coordination.read_git_identity(tmp_path) == ("unknown", "unknown")


def test_agent_coordination_exports_the_shared_bytecode_cache(
    monkeypatch, tmp_path: Path
) -> None:
    from tests.process_guard_common import run_custody_subject_process
    from tests.uv_environment_test_support import shared_environment

    repo = tmp_path / "repo"
    artifacts = tmp_path / "artifacts"
    # The checkout's lock names the shared environment; a caller's
    # UV_PROJECT_ENVIRONMENT is not consulted (HF-756).
    shared = shared_environment(tmp_path, repo, artifacts)
    cache = str(shared.parent / ".bytecode")
    monkeypatch.setenv("MOLT_EXT_ROOT", str(artifacts))
    monkeypatch.delenv("UV_PROJECT_ENVIRONMENT", raising=False)
    monkeypatch.setenv("PYTHONDONTWRITEBYTECODE", "1")
    monkeypatch.delenv("MOLT_VENV", raising=False)
    agent_coordination.create_task(
        registry_root=repo, source_root=repo, task="managed-environment"
    )
    task = repo / "logs" / "agents" / "managed-environment"
    record = json.loads((task / "coordination.json").read_text(encoding="utf-8"))
    shell = (task / "env.sh").read_text(encoding="utf-8").splitlines()
    assert f'export PYTHONPYCACHEPREFIX="{cache}"' in shell
    assert not any("PYTHONDONTWRITEBYTECODE" in line for line in shell)
    assert (
        f"$env:PYTHONPYCACHEPREFIX = '{cache}'"
        in (task / "env.ps1").read_text(encoding="utf-8").splitlines()
    )
    completed = run_custody_subject_process(
        [
            sys.executable,
            "-S",
            "-c",
            "import sys; print(int(sys.dont_write_bytecode), sys.pycache_prefix)",
        ],
        env={
            **{k: v for k, v in os.environ.items() if k != "PYTHONDONTWRITEBYTECODE"},
            **record["dx_env"],
        },
        capture_output=True,
        text=True,
        check=True,
    )
    assert completed.stdout == f"0 {cache}\n"


def test_agent_coordination_init_writes_report_and_json(
    monkeypatch,
    tmp_path: Path,
) -> None:
    monkeypatch.setenv("MOLT_AGENT_ID", "agent-a")
    monkeypatch.delenv("MOLT_SESSION_ID", raising=False)

    rc = agent_coordination.main(
        [
            "--repo-root",
            str(tmp_path),
            "init",
            "stdlib-lane",
            "--role",
            "reducer",
            "--lane",
            "tests/differential/stdlib/json_basic.py",
            "--owned",
            "src/molt/stdlib/json.py",
            "--request-owner",
            "integration",
            "--requested",
            "tests/differential/stdlib/json_basic.py",
            "--json",
        ]
    )

    assert rc == 0
    task_dir = tmp_path / "logs" / "agents" / "stdlib-lane"
    payload = json.loads((task_dir / "coordination.json").read_text(encoding="utf-8"))
    assert payload["schema_version"] == 1
    assert payload["agent"] == "agent-a"
    assert payload["session_id"].startswith("agent-stdlib-lane-")
    assert payload["dx_env"]["MOLT_SESSION_ID"] == payload["session_id"]
    assert payload["proof_role"] == "reducer"
    assert payload["planned_proof_lane"] == "tests/differential/stdlib/json_basic.py"
    assert payload["owned_paths"] == ["src/molt/stdlib/json.py"]
    assert payload["ownership_request"] == {
        "owner": "integration",
        "requested_paths": ["tests/differential/stdlib/json_basic.py"],
        "status": "pending",
        "requested_at_utc": payload["created_at_utc"],
    }
    assert payload["progress_log"] == "logs/agents/stdlib-lane/progress.log"
    assert payload["environment"]["recommended_python_command"]
    assert "python_executable" in payload["environment"]
    report = tmp_path / payload["report_path"]
    assert report.exists()
    report_text = report.read_text(encoding="utf-8")
    assert "docs/ops/MULTI_AGENT_COORDINATION.md" in report_text
    assert "## Environment" in report_text
    assert "Requested owner: integration" in report_text
    assert "Requested paths (not granted ownership)" in report_text


def test_load_records_tolerates_utf16_and_bom_records(tmp_path: Path) -> None:
    """A record written through a Windows shell redirect (PowerShell `>` emits
    UTF-16-LE+BOM) must not crash load_records or be silently dropped as invalid.
    Regression: a single stray-encoded record previously raised UnicodeDecodeError
    out of scan/check (UTF-16) or parsed as invalid (UTF-8-BOM), which silently
    defeated cross-agent coordination on Windows."""
    agents = tmp_path / "logs" / "agents"

    def _record(task: str, status: str, role: str, lane: str) -> dict:
        return {
            "schema_version": 1,
            "task": task,
            "status": status,
            "proof_role": role,
            "planned_proof_lane": lane,
        }

    utf8_dir = agents / "utf8-lane"
    utf8_dir.mkdir(parents=True)
    (utf8_dir / "coordination.json").write_text(
        json.dumps(_record("utf8-lane", "running", "implementer", "lane/utf8")),
        encoding="utf-8",
    )

    utf16_dir = agents / "utf16-lane"
    utf16_dir.mkdir(parents=True)
    (utf16_dir / "coordination.json").write_bytes(
        json.dumps(_record("utf16-lane", "running", "integrator", "lane/utf16")).encode(
            "utf-16"
        )
    )

    bom_dir = agents / "bom-lane"
    bom_dir.mkdir(parents=True)
    (bom_dir / "coordination.json").write_bytes(
        b"\xef\xbb\xbf"
        + json.dumps(_record("bom-lane", "blocked", "reviewer", "lane/bom")).encode(
            "utf-8"
        )
    )

    records = coordination_records.load_records(tmp_path)  # must not raise
    by_task = {record.task: record.payload for record in records}

    assert by_task["utf8-lane"]["status"] == "running"
    assert by_task["utf16-lane"]["status"] == "running"
    assert by_task["utf16-lane"]["planned_proof_lane"] == "lane/utf16"
    assert by_task["bom-lane"]["status"] == "blocked"
    # None of the three were dropped as invalid.
    assert all(payload.get("status") != "invalid" for payload in by_task.values()), (
        by_task
    )


def test_agent_coordination_environment_snapshot_prefers_explicit_python(
    monkeypatch,
    tmp_path: Path,
) -> None:
    monkeypatch.setattr(
        agent_coordination,
        "command_path",
        lambda name, environ=None: None,
    )

    payload = agent_coordination.environment_snapshot(
        tmp_path,
        environ={"PYTHON": "custom-python", "ComSpec": "cmd.exe"},
    )

    assert payload["recommended_python_command"] == "custom-python"
    assert payload["shell"] == "cmd.exe"
    assert payload["repo_root"] == str(tmp_path)


def test_agent_coordination_environment_snapshot_falls_back_to_available_launcher(
    monkeypatch,
    tmp_path: Path,
) -> None:
    available = {"python": "/usr/bin/python"}
    monkeypatch.setattr(
        agent_coordination,
        "command_path",
        lambda name, environ=None: available.get(name),
    )

    payload = agent_coordination.environment_snapshot(tmp_path, environ={})

    assert payload["recommended_python_command"] == "python"
    assert payload["python"] == "/usr/bin/python"
    assert payload["python3"] is None


def test_agent_coordination_environment_snapshot_skips_windowsapps_alias(
    monkeypatch,
    tmp_path: Path,
) -> None:
    def fake_command_path(
        name: str,
        environ: dict[str, str] | None = None,
    ) -> str | None:
        return {
            "python": None,
            "python3": r"C:\Users\name\AppData\Local\Microsoft\WindowsApps\python3.exe",
            "py": r"C:\Windows\py.exe",
        }.get(name)

    monkeypatch.setattr(agent_coordination, "command_path", fake_command_path)

    payload = agent_coordination.environment_snapshot(tmp_path, environ={})

    assert payload["python3_usable"] is False
    assert payload["recommended_python_command"] == "py"


def test_agent_coordination_command_path_uses_supplied_environment(
    tmp_path: Path,
) -> None:
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    executable = bin_dir / ("agent-tool.cmd" if os.name == "nt" else "agent-tool")
    executable.write_text(
        "@echo off\n" if os.name == "nt" else "#!/bin/sh\n", encoding="utf-8"
    )
    if os.name != "nt":
        executable.chmod(0o755)

    env = {"PATH": str(bin_dir), "PATHEXT": ".CMD"}

    assert agent_coordination.command_path("agent-tool", env) == str(executable)


def test_agent_coordination_choose_bash_skips_wsl_shims(monkeypatch) -> None:
    def fake_command_paths(
        name: str,
        environ: dict[str, str] | None = None,
    ) -> list[str]:
        assert name == "bash"
        return [
            r"C:\Windows\System32\bash.exe",
            r"C:\Users\name\AppData\Local\Microsoft\WindowsApps\bash.exe",
            r"C:\Program Files\Git\bin\bash.exe",
        ]

    monkeypatch.setattr(agent_coordination, "command_paths", fake_command_paths)

    assert agent_coordination.choose_bash({}) == r"C:\Program Files\Git\bin\bash.exe"


def _write_record(
    root: Path,
    task: str,
    *,
    role: str = coordination_records.BROAD_ROLE,
    status: str = "running",
    lane: str = "tests/differential/basic",
    target: str = "target",
) -> None:
    task_dir = root / "logs" / "agents" / task
    task_dir.mkdir(parents=True)
    payload = {
        "schema_version": 1,
        "task": task,
        "status": status,
        "proof_role": role,
        "planned_proof_lane": lane,
        "shared_target_root": target,
    }
    (task_dir / "coordination.json").write_text(json.dumps(payload), encoding="utf-8")


def test_agent_coordination_scan_flags_broad_lane_collisions(tmp_path: Path) -> None:
    _write_record(tmp_path, "sweep-a")
    _write_record(tmp_path, "sweep-b")
    _write_record(tmp_path, "targeted", role="implementer")
    _write_record(tmp_path, "done", status="done")

    payload = agent_coordination.summary_payload(tmp_path)

    assert len(payload["records"]) == 4
    assert payload["collisions"] == [
        {
            "kind": "broad_lane_collision",
            "shared_target_root": "target",
            "planned_proof_lane": "tests/differential/basic",
            "tasks": ["sweep-a", "sweep-b"],
            "paths": [
                "logs/agents/sweep-a/coordination.json",
                "logs/agents/sweep-b/coordination.json",
            ],
        }
    ]


def test_init_publishes_the_task_checkout_environment_not_the_callers(
    monkeypatch,
    tmp_path: Path,
) -> None:
    # A caller that sourced another lane's env.sh (HF-756, 2026-11-03).
    artifacts = tmp_path / "artifacts"
    artifacts.mkdir()
    foreign_target = artifacts / "target" / "checkouts" / "slot-06-other"
    foreign_image = artifacts / "build-environments" / "slot-06-other" / "image"
    monkeypatch.setenv("MOLT_EXT_ROOT", str(artifacts))
    monkeypatch.setenv("MOLT_SESSION_ID", "agent-lane-other-83218")
    monkeypatch.setenv("CARGO_TARGET_DIR", str(foreign_target))
    monkeypatch.setenv("UV_PROJECT_ENVIRONMENT", str(foreign_image))
    monkeypatch.setenv("PYTHONPATH", "/elsewhere/slot-06/src")

    assert (
        agent_coordination.main(
            ["--repo-root", str(tmp_path), "init", "own-lane", "--json"]
        )
        == 0
    )

    payload = json.loads(
        (tmp_path / "logs/agents/own-lane/coordination.json").read_text(
            encoding="utf-8"
        )
    )
    env = payload["dx_env"]
    assert payload["session_id"].startswith("agent-own-lane-")
    assert env["MOLT_SESSION_ID"] == payload["session_id"]
    assert env.get("CARGO_TARGET_DIR") != str(foreign_target)
    assert env.get("UV_PROJECT_ENVIRONMENT") != str(foreign_image)
    assert env.get("PYTHONPATH") != "/elsewhere/slot-06/src"


@pytest.mark.parametrize(
    "task",
    [
        "parent/child",
        r"parent\child",
        "../outside",
        "C:task",
        "worker.",
        "worker ",
        " worker",
        "CON",
        "nul.txt",
        "COM¹",
        "worker?",
        "worker\x00",
    ],
)
def test_init_rejects_nested_or_escaped_registry_locations(
    tmp_path: Path, task: str
) -> None:
    with pytest.raises(ValueError, match="one directory directly under logs/agents"):
        agent_coordination.main(["--repo-root", str(tmp_path), "init", task])
    assert not (tmp_path / "logs").exists()


def test_nested_snapshots_do_not_register_workers_requests_or_collisions(
    tmp_path: Path,
) -> None:
    _write_record(tmp_path, "live")
    canonical = tmp_path / "logs" / "agents" / "live" / "coordination.json"
    record = json.loads(canonical.read_text(encoding="utf-8"))
    record["ownership_request"] = {
        "owner": "integration",
        "requested_paths": ["tools/agent_coordination.py"],
        "status": "pending",
        "requested_at_utc": "2026-10-02T13:33:33Z",
    }
    canonical.write_text(json.dumps(record), encoding="utf-8")
    preserved = {}
    for relative, content in (
        ("live/base/coordination.json", canonical.read_bytes()),
        ("archive/retained/coordination.json", canonical.read_bytes()),
        (
            "arbitrary/nesting/coordination.json",
            json.dumps(record | {"task": "phantom-worker"}).encode("utf-8"),
        ),
        ("live/evidence/broken/coordination.json", b"{malformed snapshot"),
    ):
        path = tmp_path / "logs" / "agents" / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(content)
        preserved[path] = content

    errors = []
    context = agent_coordination._coordination_record_context(tmp_path, errors)
    scan = agent_coordination.summary_payload(tmp_path)
    assert not errors
    assert context["source"] == "logs/agents/*/coordination.json"
    assert context["record_count"] == context["active_count"] == 1
    assert context["invalid_count"] == 0
    assert [row["task"] for row in context["active"]] == ["live"]
    assert [row["task"] for row in context["pending_ownership_requests"]] == ["live"]
    assert [row["task"] for row in scan["records"]] == ["live"]
    assert scan["pending_ownership_requests"] == context["pending_ownership_requests"]
    assert scan["collisions"] == context["collisions"] == []
    assert {path: path.read_bytes() for path in preserved} == preserved


@pytest.mark.parametrize("defect", ["invalid-json", "missing-task", "different-task"])
def test_malformed_canonical_records_fail_health_without_authorizing_scope(
    tmp_path: Path, defect: str
) -> None:
    _write_record(tmp_path, "live")
    _write_record(tmp_path, "broken")
    path = tmp_path / "logs" / "agents" / "broken" / "coordination.json"
    record = json.loads(path.read_text(encoding="utf-8"))
    record["ownership_request"] = {
        "owner": "live",
        "requested_paths": ["tools/agent_coordination.py"],
        "status": "pending",
        "requested_at_utc": "2026-10-02T13:33:33Z",
    }
    if defect == "missing-task":
        del record["task"]
    elif defect == "different-task":
        record["task"] = "live"
    content = "{" if defect == "invalid-json" else json.dumps(record)
    path.write_text(content, encoding="utf-8")
    before = path.read_bytes()
    errors = []
    context = agent_coordination._coordination_record_context(tmp_path, errors)
    assert context["record_count"] == 2
    assert context["invalid_count"] == 1
    assert context["invalid"][0]["task"] == "broken"
    assert context["invalid"][0]["path"] == "logs/agents/broken/coordination.json"
    assert [row["task"] for row in context["active"]] == ["live"]
    assert context["pending_ownership_requests"] == context["collisions"] == []
    assert errors[0]["kind"] == "invalid_record"
    model = agent_coordination.AgentContext(
        generated_at_utc="2026-10-02T13:33:33Z",
        live_facts={},
        file_records={"coordination": context},
        documentation={},
        errors=tuple(errors),
    )
    assert model.as_dict()["ok"] is False
    assert path.read_bytes() == before


def test_pending_ownership_requests_surface_in_context_and_scan(
    tmp_path: Path, capsys
) -> None:
    requested = ["src/molt/verified_subset.py", "tools/verified_subset.py"]
    for task, status, request_status in (
        ("historical-blocked", "blocked", None),
        ("old-pending", "blocked", "pending"),
        ("acknowledged", "running", "acknowledged"),
        ("finished", "completed", "pending"),
    ):
        _write_record(tmp_path, task, role="implementer", status=status)
        path = tmp_path / "logs" / "agents" / task / "coordination.json"
        record = json.loads(path.read_text(encoding="utf-8"))
        record["updated_at_utc"] = "2026-01-01T00:00:00Z"
        if request_status is not None:
            record["ownership_request"] = {
                "owner": "integration",
                "requested_paths": requested,
                "status": request_status,
                "requested_at_utc": "2026-01-01T00:00:00Z",
            }
        path.write_text(json.dumps(record), encoding="utf-8")

    # An earlier query cannot contain a request registered afterward.
    before = agent_coordination.summary_payload(tmp_path)
    assert [row["task"] for row in before["pending_ownership_requests"]] == [
        "old-pending"
    ]
    _write_record(tmp_path, "llvm-worker", role="implementer", status="blocked")
    path = tmp_path / "logs" / "agents" / "llvm-worker" / "coordination.json"
    record = json.loads(path.read_text(encoding="utf-8"))
    record.update(
        agent="llvm-delegate",
        owned_paths=[],
        created_at_utc="2026-10-02T13:33:33Z",
        updated_at_utc="2026-10-02T13:33:33Z",
        ownership_request={
            "owner": "integration",
            "requested_paths": requested,
            "status": "pending",
            "requested_at_utc": "2026-10-02T13:33:33Z",
        },
    )
    path.write_text(json.dumps(record), encoding="utf-8")
    errors = []
    context = agent_coordination._coordination_record_context(tmp_path, errors)
    scan = agent_coordination.summary_payload(tmp_path)
    assert not errors
    assert context["pending_ownership_request_count"] == 2
    assert scan["pending_ownership_requests"] == context["pending_ownership_requests"]
    assert [row["task"] for row in context["pending_ownership_requests"]] == [
        "llvm-worker",
        "old-pending",
    ]
    request = context["pending_ownership_requests"][0]
    assert request["task"] == "llvm-worker"
    assert request["agent"] == "llvm-delegate"
    assert request["status"] == "blocked"
    assert request["owned_paths"] == []
    assert request["ownership_request"]["owner"] == "integration"
    assert request["ownership_request"]["requested_paths"] == requested
    assert request["updated_at_utc"] == "2026-10-02T13:33:33Z"
    assert [row["task"] for row in before["pending_ownership_requests"]] == [
        "old-pending"
    ]

    agent_coordination.print_text_agent_context(
        {
            "schema": agent_coordination.AGENT_CONTEXT_SCHEMA,
            "ok": True,
            "live_facts": {
                "git": {
                    "worktrees": [],
                    "worktree_count": 0,
                    "queried_root_is_canonical": True,
                }
            },
            "file_records": {
                "coordination": context,
                "claims": {},
                "proof_audit": {},
            },
            "errors": [],
        }
    )
    context_text = capsys.readouterr().out
    agent_coordination.print_text_summary(scan)
    scan_text = capsys.readouterr().out
    for output in (context_text, scan_text):
        assert "pending ownership requests: 2" in output
        assert (
            "task=llvm-worker agent=llvm-delegate status=blocked owner=integration"
            in output
        )
        assert "request=pending requested_at=2026-10-02T13:33:33Z" in output
        assert (
            "requested: src/molt/verified_subset.py, tools/verified_subset.py" in output
        )
        assert "owned: (none)" in output
        assert "record: logs/agents/llvm-worker/coordination.json" in output
    assert scan_text.index("task=llvm-worker") < scan_text.index(
        "- historical-blocked:"
    )
    assert "task=historical-blocked" not in context_text

    # Request resolution is explicit; it never grants paths as a side effect.
    record["ownership_request"]["status"] = "acknowledged"
    record["updated_at_utc"] = "2026-10-02T13:38:00Z"
    path.write_text(json.dumps(record), encoding="utf-8")
    resolved = agent_coordination._coordination_record_context(tmp_path, [])
    assert [row["task"] for row in resolved["pending_ownership_requests"]] == [
        "old-pending"
    ]
    active = next(row for row in resolved["active"] if row["task"] == "llvm-worker")
    assert active["ownership_request"]["status"] == "acknowledged"
    assert active["owned_paths"] == []


@pytest.mark.parametrize(
    "change",
    [
        {"owner": None},
        {"requested_paths": []},
        {"requested_paths": ["../outside.py"]},
        {"status": "unrecognized"},
        {"requested_at_utc": "2026-10-02T13:33:33"},
        {"requested_at_utc": "2026-10-02T08:33:33-05:00"},
    ],
)
def test_malformed_ownership_request_is_visible_as_invalid_record(
    tmp_path: Path, change: dict
) -> None:
    _write_record(tmp_path, "requester", role="implementer", status="blocked")
    path = tmp_path / "logs" / "agents" / "requester" / "coordination.json"
    record = json.loads(path.read_text(encoding="utf-8"))
    record["ownership_request"] = {
        "owner": "integration",
        "requested_paths": ["src/molt/verified_subset.py"],
        "status": "pending",
        "requested_at_utc": "2026-10-02T13:33:33Z",
    } | change
    path.write_text(json.dumps(record), encoding="utf-8")
    errors = []
    context = agent_coordination._coordination_record_context(tmp_path, errors)
    assert context["invalid_count"] == 1
    assert context["invalid"][0]["path"] == "logs/agents/requester/coordination.json"
    assert errors[0]["kind"] == "invalid_record"
    assert "ownership_request" in errors[0]["message"]
    assert context["pending_ownership_requests"] == []


def test_agent_coordination_check_returns_nonzero_on_collision(tmp_path: Path) -> None:
    _write_record(tmp_path, "sweep-a")
    _write_record(tmp_path, "sweep-b")

    assert (
        agent_coordination.main(["--repo-root", str(tmp_path), "check", "--json"]) == 2
    )


@pytest.mark.parametrize("json_output", [False, True])
def test_invalid_record_cannot_turn_collision_check_green(
    tmp_path: Path, capsys, json_output: bool
) -> None:
    _write_record(tmp_path, "sweep-a")
    _write_record(tmp_path, "sweep-b")
    path = tmp_path / "logs" / "agents" / "sweep-b" / "coordination.json"
    record = json.loads(path.read_text(encoding="utf-8"))
    record["ownership_request"] = {"status": "pending"}
    path.write_text(json.dumps(record), encoding="utf-8")
    before = path.read_bytes()

    args = ["--repo-root", str(tmp_path), "check"]
    if json_output:
        args.append("--json")
    assert agent_coordination.main(args) == 2
    output = capsys.readouterr().out
    if json_output:
        payload = json.loads(output)
        assert payload["collisions"] == []
        assert payload["invalid_count"] == 1
        assert payload["invalid"][0]["path"] == "logs/agents/sweep-b/coordination.json"
    else:
        assert "invalid record: logs/agents/sweep-b/coordination.json:" in output
        assert "ownership_request" in output
    assert path.read_bytes() == before


def test_agent_context_git_facts_cover_origin_drift_and_dirty_worktrees(
    monkeypatch,
    tmp_path: Path,
) -> None:
    canonical = tmp_path / "canonical"
    current = tmp_path / "worktree"
    canonical.mkdir()
    current.mkdir()
    responses = {
        "git.root": (0, str(current)),
        "git.head": (0, "a" * 40),
        "git.branch": (0, "feature/context"),
        "git.origin_main": (0, "b" * 40),
        "git.origin_drift": (0, "2 3"),
        "git.worktrees": (
            0,
            f"worktree {canonical.as_posix()}\nHEAD {'b' * 40}\n"
            "branch refs/heads/main\n\n"
            f"worktree {current.as_posix()}\nHEAD {'a' * 40}\n"
            "branch refs/heads/feature/context\n",
        ),
        f"git.worktree_status:{canonical}": (0, ""),
        f"git.worktree_status:{current}": (0, " M tools/agent_coordination.py\0"),
    }

    def fake_run(source, command, *, cwd, timeout=30.0):
        return_code, stdout = responses[source]
        return agent_coordination.ContextCommandResult(
            source=source,
            command=tuple(command),
            return_code=return_code,
            stdout=stdout,
        )

    monkeypatch.setattr(agent_coordination, "_run_context_command", fake_run)
    errors = []

    payload = agent_coordination._git_agent_context(current, errors)

    assert errors == []
    assert payload["canonical_root"] == str(canonical.resolve())
    assert payload["queried_root"] == str(current.resolve())
    assert payload["queried_root_is_canonical"] is False
    assert payload["ahead"] == 2
    assert payload["behind"] == 3
    assert payload["dirty_worktree_count"] == 1
    assert payload["worktrees"][1]["dirty_path_count"] == 1


def test_agent_context_proof_audit_preserves_dead_custody_and_nonzero_status(
    monkeypatch,
    tmp_path: Path,
) -> None:
    audit_payload = {
        "scanned_runs": 4,
        "active_runs": 1,
        "classified_failed_runs": 1,
        "issue_counts": {"error": 1, "warning": 1},
        "issues": [
            {
                "signal_id": "audit-dead-running-guard",
                "severity": "error",
                "run_id": "dead-run",
                "summary": "guard is dead",
            },
            {
                "signal_id": "audit-weak-proof-metadata",
                "severity": "warning",
                "run_id": "old-run",
                "summary": "metadata is weak",
            },
        ],
        "frontier_failures": [{"run_id": "frontier-run"}],
    }
    monkeypatch.setattr(
        agent_coordination,
        "_run_context_command",
        lambda source, command, *, cwd, timeout=30.0: (
            agent_coordination.ContextCommandResult(
                source=source,
                command=tuple(command),
                return_code=1,
                stdout=json.dumps(audit_payload),
            )
        ),
    )
    errors = []

    payload = agent_coordination._proof_audit_context(tmp_path, errors)

    assert payload["available"] is True
    assert payload["custody_issue_count"] == 1
    assert payload["custody_issues"][0]["run_id"] == "dead-run"
    assert payload["issue_signal_counts"] == {
        "audit-dead-running-guard": 1,
        "audit-weak-proof-metadata": 1,
    }
    assert errors[0]["kind"] == "health_check_failed"
    assert errors[0]["return_code"] == 1


@pytest.mark.parametrize(
    ("isolated", "prefix_selected", "utf8"), [(0, False, 0), (1, True, 1)]
)
def test_agent_context_audit_child_preserves_startup_policy_without_bytecode_writes(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    isolated: int,
    prefix_selected: bool,
    utf8: int,
) -> None:
    from types import SimpleNamespace
    from tests.process_guard_common import run_custody_subject_process
    from tests.python_environment_test_support import create_test_venv
    from tools import detached_execution

    # Even the old unsafe command runs only this owned image. A .pth import
    # executes before the audit script, reproducing pre-entry bytecode drift.
    image = tmp_path / "owned-image"
    executable = create_test_venv(image)
    (site_packages,) = image.rglob("site-packages")
    startup = site_packages / "context_startup_probe.py"
    startup.write_text(
        "import sys\n"
        "policy = [sys.flags.isolated, sys.dont_write_bytecode, "
        "sys.pycache_prefix, sys.flags.utf8_mode]\n",
        encoding="utf-8",
    )
    (site_packages / "context_startup_probe.pth").write_text(
        "import context_startup_probe\n", encoding="utf-8"
    )
    repo = tmp_path / "repo"
    (repo / "tools").mkdir(parents=True)
    (repo / "tools/proof_queue.py").write_text(
        "import json, sys\n"
        "assert 'context_startup_probe' in sys.modules, 'startup hook did not run'\n"
        "print(json.dumps({'issues': [], 'startup': "
        "sys.modules['context_startup_probe'].policy}))\n",
        encoding="utf-8",
    )
    prefix = str(tmp_path / "selected bytecode") if prefix_selected else None
    for module in (agent_coordination, detached_execution):
        install_module_view(
            monkeypatch,
            "sys",
            sys,
            module,
            executable=str(executable),
            flags=SimpleNamespace(isolated=isolated, utf8_mode=utf8),
            pycache_prefix=prefix,
        )
    observed = []

    def execute_generated_command(source, command, *, cwd, timeout=30.0):
        assert source == "proof.audit"
        completed = run_custody_subject_process(
            command,
            cwd=cwd,
            timeout=timeout,
            env={
                **os.environ,
                "PYTHONDONTWRITEBYTECODE": "",
                "PYTHONPATH": "",
                "PYTHONHOME": "",
                "PYTHONPYCACHEPREFIX": str(tmp_path / "ambient bytecode"),
                "PYTHONUTF8": str(1 - utf8),
            },
            capture_output=True,
            text=True,
            encoding="utf-8",
            check=True,
        )
        observed.append(json.loads(completed.stdout)["startup"])
        return agent_coordination.ContextCommandResult(
            source=source,
            command=tuple(command),
            return_code=completed.returncode,
            stdout=completed.stdout,
            stderr=completed.stderr,
        )

    sources = (startup, startup.with_suffix(".pth"), repo / "tools/proof_queue.py")
    before = {path: path.read_bytes() for path in sources}
    monkeypatch.setattr(
        agent_coordination, "_run_context_command", execute_generated_command
    )
    errors = []
    payload = agent_coordination._proof_audit_context(repo, errors)
    assert payload["available"] and errors == []
    assert observed == [[isolated, True, prefix, utf8]]
    assert not list(tmp_path.rglob("*.pyc")), "audit startup wrote bytecode"
    assert {path: path.read_bytes() for path in sources} == before


def test_agent_context_command_failure_is_structured_and_cli_returns_nonzero(
    monkeypatch,
    capsys,
    tmp_path: Path,
) -> None:
    failure = {
        "source": "git.head",
        "kind": "timeout",
        "command": ["git", "rev-parse", "HEAD"],
        "return_code": None,
        "message": "command exceeded 30s timeout",
    }
    model = agent_coordination.AgentContext(
        generated_at_utc="2026-09-04T00:00:00Z",
        live_facts={"git": {}},
        file_records={},
        documentation={},
        errors=(failure,),
    )
    monkeypatch.setattr(agent_coordination, "agent_context", lambda _root: model)

    rc = agent_coordination.main(["--repo-root", str(tmp_path), "context", "--json"])
    payload = json.loads(capsys.readouterr().out)

    assert rc == 2
    assert payload["schema"] == agent_coordination.AGENT_CONTEXT_SCHEMA
    assert payload["ok"] is False
    assert payload["errors"] == [failure]
    assert set(payload) == {
        "schema",
        "generated_at_utc",
        "ok",
        "live_facts",
        "file_records",
        "documentation",
        "errors",
    }


def test_agent_context_documentation_reuses_instruction_authority(
    tmp_path: Path,
) -> None:
    for _role, relative in agent_coordination.AGENT_CONTEXT_DOCUMENTS:
        path = tmp_path / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("# Authority\n", encoding="utf-8")
    (tmp_path / "AGENTS.md").write_text(
        "# Agent contract\n\nSee `docs/INDEX.md`.\n",
        encoding="utf-8",
    )
    (tmp_path / "CLAUDE.md").write_text("@AGENTS.md\n", encoding="utf-8")
    for relative in agent_coordination.check_instruction_hierarchy.ARCHIVES:
        path = tmp_path / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(
            agent_coordination.check_instruction_hierarchy.ARCHIVE_MARKER + "\n",
            encoding="utf-8",
        )
    errors = []

    payload = agent_coordination._documentation_context(tmp_path, errors)

    assert errors == []
    assert payload["instruction_authority"]["canonical"] == "AGENTS.md"
    assert payload["instruction_authority"]["claude_adapter"] == "CLAUDE.md"
    assert payload["instruction_authority"]["audit"] == {
        "ok": True,
        "failures": [],
    }

    (tmp_path / "CLAUDE.md").write_text("@AGENTS.md\nextra\n", encoding="utf-8")
    errors = []
    payload = agent_coordination._documentation_context(tmp_path, errors)
    assert payload["instruction_authority"]["audit"]["ok"] is False
    assert errors[0]["kind"] == "authority_drift"


def test_proof_plan_recommends_focused_lanes_for_explicit_paths(tmp_path: Path) -> None:
    payload = agent_coordination.proof_plan_payload(
        agent_coordination.parse_args(
            [
                "--repo-root",
                str(tmp_path),
                "proof-plan",
                "tools/agent_coordination.py",
                "tests/differential/basic/imported_generator_lowering.py",
                "runtime/molt-passes/src/tir/type_refine.rs",
            ]
        )
    )

    lanes = {item["lane"]: item for item in payload["recommendations"]}
    assert payload["source"] == "explicit"
    assert lanes["focused_differential"]["priority"] == "P0"
    assert (
        "tests/molt_diff.py tests/differential/basic/imported_generator_lowering.py"
        in lanes["focused_differential"]["commands"][0]
    )
    assert lanes["agent_coordination"]["proof_role"] == "implementer"
    assert lanes["tir_type_refine"]["commands"] == [
        "cargo test -p molt-backend type_refine -- --nocapture"
    ]


def test_proof_plan_file_rules_do_not_match_same_prefix_siblings(
    tmp_path: Path,
) -> None:
    payload = agent_coordination.proof_plan_payload(
        agent_coordination.parse_args(
            [
                "--repo-root",
                str(tmp_path),
                "proof-plan",
                "tools/agent_coordination.py.bak",
                "src/molt/frontend/visitors/calls.py",
            ]
        )
    )

    lanes = {item["lane"]: item for item in payload["recommendations"]}
    assert "agent_coordination" not in lanes
    assert lanes["frontend_targeted"]["covered_paths"] == [
        "src/molt/frontend/visitors/calls.py"
    ]


def test_proof_plan_normalize_preserves_dot_directories(tmp_path: Path) -> None:
    assert (
        agent_coordination.normalize_repo_path(
            "./.github/workflows/ci.yml",
            tmp_path,
        )
        == ".github/workflows/ci.yml"
    )


def test_proof_plan_uses_git_status_when_paths_are_omitted(
    monkeypatch,
    tmp_path: Path,
) -> None:
    monkeypatch.setattr(
        agent_coordination,
        "git_status_paths",
        lambda repo_root: [
            "tools/check_subprocess_guard_coverage.py",
            "tests/differential/basic/example.py",
        ],
    )

    payload = agent_coordination.proof_plan_payload(
        agent_coordination.parse_args(
            ["--repo-root", str(tmp_path), "proof-plan", "--json"]
        )
    )

    assert payload["source"] == "git-status"
    assert payload["input_paths"] == [
        "tools/check_subprocess_guard_coverage.py",
        "tests/differential/basic/example.py",
    ]
    assert [item["lane"] for item in payload["recommendations"]] == [
        "focused_differential",
        "subprocess_guard_coverage",
    ]


def test_proof_plan_clean_status_does_not_invent_broad_work(
    monkeypatch,
    tmp_path: Path,
) -> None:
    monkeypatch.setattr(agent_coordination, "git_status_paths", lambda repo_root: [])

    payload = agent_coordination.proof_plan_payload(
        agent_coordination.parse_args(["--repo-root", str(tmp_path), "proof-plan"])
    )

    assert payload["source"] == "git-status"
    assert payload["input_paths"] == []
    assert payload["recommendations"] == []


def test_proof_plan_recommends_gpu_crate_lane(tmp_path: Path) -> None:
    payload = agent_coordination.proof_plan_payload(
        agent_coordination.parse_args(
            [
                "--repo-root",
                str(tmp_path),
                "proof-plan",
                "runtime/molt-gpu/src/dtype.rs",
            ]
        )
    )

    assert payload["recommendations"] == [
        {
            "lane": "molt_gpu_targeted",
            "proof_role": "implementer",
            "shared_target_root": "target",
            "priority": "P1",
            "reason": "GPU compute/render primitive changes need focused crate-level Rust validation",
            "covered_paths": ["runtime/molt-gpu/src/dtype.rs"],
            "commands": ["cargo test -p molt-gpu"],
        }
    ]


def test_proof_plan_recommends_gpu_runtime_crate_lane(tmp_path: Path) -> None:
    payload = agent_coordination.proof_plan_payload(
        agent_coordination.parse_args(
            [
                "--repo-root",
                str(tmp_path),
                "proof-plan",
                "runtime/molt-gpu-runtime/src/bridge.rs",
            ]
        )
    )

    assert payload["recommendations"] == [
        {
            "lane": "molt_gpu_runtime_targeted",
            "proof_role": "implementer",
            "shared_target_root": "target",
            "priority": "P1",
            "reason": "GPU object-runtime integration changes need focused crate-level Rust validation",
            "covered_paths": ["runtime/molt-gpu-runtime/src/bridge.rs"],
            "commands": ["cargo test -p molt-gpu-runtime"],
        }
    ]


def test_codex_stall_launch_uses_memory_guard_by_default(tmp_path: Path) -> None:
    args = agent_coordination.parse_args(
        [
            "--repo-root",
            str(tmp_path),
            "codex-stall",
            "--",
            "python",
            "-c",
            "pass",
        ]
    )

    verifier = tmp_path / "verifier"
    verifier.mkdir()
    launch = agent_coordination.codex_stall_launch_command(
        args,
        ["python", "-c", "pass"],
        verifier_bytecode_prefix=verifier,
    )

    assert launch[:7] == [
        sys.executable,
        "-B",
        "-I",
        "-X",
        f"pycache_prefix={verifier}",
        "-S",
        str(tmp_path / "tools" / "memory_guard.py"),
    ]
    assert launch[-4:] == ["--", "python", "-c", "pass"]


def test_codex_stall_telemetry_records_first_output_and_idle_spans(
    monkeypatch,
) -> None:
    monotonic_values = iter([1.25, 1.60])
    install_module_view(
        monkeypatch,
        "time",
        time,
        agent_coordination,
        monotonic=lambda: next(monotonic_values),
    )
    telemetry = agent_coordination.CodexStallTelemetry(
        idle_threshold_sec=0.1,
        max_spans=10,
        started_monotonic=1.0,
    )

    telemetry.observe("stdout", 5)
    telemetry.observe("stdout", 3)

    streams = telemetry.finish(0.75)
    stdout = streams["stdout"]
    assert stdout["byte_count"] == 8
    assert stdout["first_output_gap_sec"] == 0.25
    assert stdout["max_idle_gap_sec"] == 0.35
    assert [span["kind"] for span in stdout["idle_spans"]] == [
        "first_output_gap",
        "between_outputs",
        "terminal_idle",
    ]


def test_codex_stall_report_omits_child_output_and_argv_by_default(
    tmp_path: Path,
) -> None:
    report = tmp_path / "logs" / "agents" / "codex_stall" / "privacy.json"

    rc = agent_coordination.main(
        [
            "--repo-root",
            str(tmp_path),
            "codex-stall",
            "--no-memory-guard",
            "--no-live-notices",
            "--idle-threshold-sec",
            "0.001",
            "--poll-sec",
            "0.001",
            "--out",
            str(report),
            "--",
            sys.executable,
            "-c",
            "print('codex-secret-output')",
        ]
    )

    assert rc == 0
    report_text = report.read_text(encoding="utf-8")
    assert "codex-secret-output" not in report_text
    payload = json.loads(report_text)
    assert payload["privacy"]["records_child_output_text"] is False
    assert payload["privacy"]["records_codex_state"] is False
    assert payload["command"]["argv_recorded"] is False
    assert "argv" not in payload["command"]
    assert payload["streams"]["combined"]["byte_count"] > 0


def test_codex_crash_classifies_responses_retry_control_c(
    tmp_path: Path,
) -> None:
    report = tmp_path / "logs" / "agents" / "codex_crash" / "retry.json"
    crash_text = (
        "An error has occurred\n"
        "Codex crashed with the following error:\n\n"
        "  (code=3221225786, signal=null).\n"
        'Most recent error: {"timestamp":"2026-06-30T16:56:31.824250Z",'
        '"level":"WARN","fields":{"message":"stream disconnected - retrying '
        'sampling request (1/5 in 206ms)..."},"target":'
        '"codex_core::responses_retry"}'
    )

    rc = agent_coordination.main(
        [
            "--repo-root",
            str(tmp_path),
            "codex-crash",
            "--out",
            str(report),
            "--codex-home",
            str(tmp_path / "codex-home"),
            "--runtime-cache-root",
            str(tmp_path / "runtime-cache"),
            "--crash-text",
            crash_text,
        ]
    )

    assert rc == 0
    report_text = report.read_text(encoding="utf-8")
    assert "An error has occurred" not in report_text
    payload = json.loads(report_text)
    assert payload["privacy"]["records_raw_crash_text"] is False
    assert "raw_crash_text" not in payload
    assert payload["parsed"]["code"] == 3221225786
    assert payload["parsed"]["signal"] == "null"
    assert payload["parsed"]["most_recent_error"]["target"] == (
        "codex_core::responses_retry"
    )
    assert {item["id"] for item in payload["classification"]} == {
        "windows_status_control_c_exit",
        "responses_retry_stream_disconnected",
    }
    assert payload["plugin_manifests"]["default_prompt_violation_count"] == 0


def test_codex_crash_reports_default_prompt_manifest_pressure(
    tmp_path: Path,
) -> None:
    codex_home = tmp_path / "codex-home"
    runtime_cache = tmp_path / "runtime-cache"
    manifest = (
        codex_home
        / "plugins"
        / "cache"
        / "bad-plugin"
        / ".codex-plugin"
        / "plugin.json"
    )
    manifest.parent.mkdir(parents=True)
    manifest.write_text(
        json.dumps(
            {
                "name": "bad-plugin",
                "interface": {
                    "defaultPrompt": [
                        "one",
                        "two",
                        "three",
                        "four",
                    ]
                },
            }
        ),
        encoding="utf-8",
    )
    report = tmp_path / "logs" / "agents" / "codex_crash" / "manifest.json"
    crash_error = {
        "timestamp": "2026-06-30T02:51:17.910404Z",
        "level": "WARN",
        "fields": {
            "message": "ignoring interface.defaultPrompt: maximum of 3 prompts is supported",
            "path": str(manifest),
        },
        "target": "codex_core_plugins::manifest",
    }
    crash_text = (
        "Codex crashed with the following error:\n"
        "  (code=3221225786, signal=null).\n"
        f"Most recent error: {json.dumps(crash_error)}"
    )

    rc = agent_coordination.main(
        [
            "--repo-root",
            str(tmp_path),
            "codex-crash",
            "--out",
            str(report),
            "--codex-home",
            str(codex_home),
            "--runtime-cache-root",
            str(runtime_cache),
            "--crash-text",
            crash_text,
        ]
    )

    assert rc == 0
    payload = json.loads(report.read_text(encoding="utf-8"))
    assert {item["id"] for item in payload["classification"]} == {
        "windows_status_control_c_exit",
        "plugin_default_prompt_manifest_warning",
    }
    assert payload["parsed"]["most_recent_error"]["path"] == str(manifest)
    assert payload["plugin_manifests"]["manifest_count_scanned"] == 1
    assert payload["plugin_manifests"]["default_prompt_violation_count"] == 1
    assert payload["plugin_manifests"]["default_prompt_violations"] == [
        {
            "limit": 3,
            "path": str(manifest),
            "prompt_count": 4,
        }
    ]


def test_codex_crash_classifies_project_doc_budget_pressure(
    tmp_path: Path,
) -> None:
    report = tmp_path / "logs" / "agents" / "codex_crash" / "projectdoc.json"

    rc = agent_coordination.main(
        [
            "--repo-root",
            str(tmp_path),
            "codex-crash",
            "--out",
            str(report),
            "--codex-home",
            str(tmp_path / "codex-home"),
            "--runtime-cache-root",
            str(tmp_path / "runtime-cache"),
            "--crash-text",
            "projectdoc exceeds remaining budget",
        ]
    )

    assert rc == 0
    payload = json.loads(report.read_text(encoding="utf-8"))
    assert payload["privacy"]["records_raw_crash_text"] is False
    assert payload["parsed"]["markers"] == ["projectdoc_exceeds_remaining_budget"]
    assert {item["id"] for item in payload["classification"]} == {
        "projectdoc_remaining_budget_exhausted"
    }
    assert any(
        "tests/test_agent_contract_budget.py" in action
        for action in payload["next_actions"]
    )


def test_codex_crash_classifies_unsupported_exec_interrupt(
    tmp_path: Path,
) -> None:
    report = tmp_path / "logs" / "agents" / "codex_crash" / "interrupt.json"
    crash_error = {
        "timestamp": "2026-07-01T17:04:26.840097Z",
        "level": "ERROR",
        "fields": {
            "error": (
                "write_stdin failed: Unified exec process failed: "
                "process interrupt is not supported by this process backend"
            )
        },
        "target": "codex_core::tools::router",
    }

    rc = agent_coordination.main(
        [
            "--repo-root",
            str(tmp_path),
            "codex-crash",
            "--out",
            str(report),
            "--codex-home",
            str(tmp_path / "codex-home"),
            "--runtime-cache-root",
            str(tmp_path / "runtime-cache"),
            "--crash-text",
            (
                "Codex crashed with the following error:\n"
                "  (code=3221225786, signal=null).\n"
                f"Most recent error: {json.dumps(crash_error)}"
            ),
        ]
    )

    assert rc == 0
    payload = json.loads(report.read_text(encoding="utf-8"))
    assert (
        payload["parsed"]["most_recent_error"]["error"]
        == (crash_error["fields"]["error"])
    )
    assert "exec_backend_interrupt_unsupported" in payload["parsed"]["markers"]
    assert {item["id"] for item in payload["classification"]} == {
        "windows_status_control_c_exit",
        "exec_backend_interrupt_unsupported",
    }
    assert any(
        "proof_queue prune-stale" in action for action in payload["next_actions"]
    )


def test_agent_context_reports_a_claims_row_outside_the_vocabulary(
    tmp_path: Path,
) -> None:
    claims = tmp_path / "docs" / "agent" / "CLAIMS.md"
    claims.parent.mkdir(parents=True)
    claims.write_text(
        "## Log\n| L | a | 2026-10-01T00:00:00Z | BLOCKED | stopped |\n",
        encoding="utf-8",
    )
    errors: list[dict[str, object]] = []

    context = agent_coordination._claims_context(tmp_path, errors)

    assert context["counts"] is None
    assert [(error["source"], error["kind"]) for error in errors] == [
        ("claims.records", "invalid_status")
    ]
    assert "'BLOCKED'" in str(errors[0]["message"])


@pytest.mark.parametrize("initialized", [False, True])
def test_agent_context_uses_actual_read_only_queue_audit(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, initialized: bool
) -> None:
    from contextlib import redirect_stdout
    from io import StringIO
    from tools.proof_queue_pkg import cli, state

    db = tmp_path / "queue-state" / "queue.sqlite3"
    if initialized:
        writer = state._connect(db)
        writer.close()

    def queue_files():
        # SQLite's live-WAL coordination files are not queue data/schema or
        # generated proof output; mode=ro may maintain these documented files.
        return {
            path.relative_to(tmp_path): path.read_bytes() if path.is_file() else None
            for path in tmp_path.rglob("*")
            if path.name not in {db.name + "-wal", db.name + "-shm"}
        }

    before = queue_files()

    def actual_audit(source, command, *, cwd, timeout=30.0):
        assert source == "proof.audit"
        output = StringIO()
        with redirect_stdout(output):
            rc = cli.main(["--db", str(db), "audit", "--json", "--max-issues", "0"])
        return agent_coordination.ContextCommandResult(
            source=source,
            command=tuple(command),
            return_code=rc,
            stdout=output.getvalue(),
        )

    monkeypatch.setattr(agent_coordination, "_run_context_command", actual_audit)
    errors = []
    payload = agent_coordination._proof_audit_context(tmp_path, errors)
    assert payload["available"] is initialized
    if initialized:
        assert errors == []
        assert payload["active_runs"] == 0
    else:
        assert errors[0]["kind"] == "unavailable"
        assert errors[0]["return_code"] == 2
        assert "active_runs" not in payload
    assert queue_files() == before


@pytest.mark.parametrize("blocked_first", [False, True])
@pytest.mark.parametrize("denial", ["permission", "untrusted-mount"])
def test_optional_discovery_rejects_untraversable_candidates(
    tmp_path: Path, monkeypatch, blocked_first: bool, denial: str
) -> None:
    from molt import toolchain_identity
    from tests.process_guard_common import current_thread_only

    blocked = tmp_path / "blocked"
    selected = tmp_path / "selected"
    selected.mkdir()
    executable = selected / ("python.exe" if os.name == "nt" else "python")
    executable.write_bytes(b"discovery only; never executed")
    executable.chmod(0o755)
    failure = PermissionError("denied") if denial == "permission" else OSError("mount")
    if denial == "untrusted-mount":
        setattr(failure, "winerror", 448)

    def is_file(path):
        if path.parent == blocked:
            raise failure
        return Path.is_file(path)

    class DiscoveryPath(Path):
        pass

    # Only the module's Path constructor changes; stdlib Path remains intact,
    # and background users of the authority receive the real is_file behavior.
    DiscoveryPath.is_file = current_thread_only(is_file, Path.is_file)
    monkeypatch.setattr(toolchain_identity, "Path", DiscoveryPath)
    roots = (blocked, selected) if blocked_first else (selected, blocked)
    env = {"PATH": os.pathsep.join(map(str, roots)), "PATHEXT": ".EXE"}
    assert agent_coordination.command_paths("python", env) == [str(executable)]
    assert agent_coordination.command_path("python", env) == str(executable)
    snapshot = agent_coordination.environment_snapshot(tmp_path, environ=env)
    assert snapshot["python"] == str(executable)
    assert snapshot["python_usable"] is True
    assert snapshot["recommended_python_command"] == "python"
    explicit = agent_coordination.environment_snapshot(
        tmp_path, environ={**env, "PYTHON": "explicit-python"}
    )
    assert explicit["recommended_python_command"] == "explicit-python"
    if denial == "untrusted-mount" and blocked_first:
        from molt.process_environment import ProcessEnvironment
        from tests.process_guard_common import install_thread_module_view

        # Exercise actual task-record construction/publication. Git identity and
        # DX paths are independent inputs; environment discovery remains real.
        monkeypatch.setattr(
            agent_coordination,
            "read_git_identity",
            lambda _root: ("lane/test", "abc123"),
        )
        monkeypatch.setattr(
            agent_coordination,
            "development_artifact_env",
            lambda *_args, **_kwargs: ProcessEnvironment({}),
        )
        install_thread_module_view(
            monkeypatch, "os", os, agent_coordination, environ=env
        )
        record = agent_coordination.create_task(
            registry_root=tmp_path, source_root=tmp_path, task="discovery"
        )
        saved = json.loads(
            (tmp_path / "logs/agents/discovery/coordination.json").read_text(
                encoding="utf-8"
            )
        )
        assert saved == record
        assert saved["environment"]["python"] == str(executable)
        assert saved["environment"]["python_usable"] is True


def test_optional_discovery_propagates_unexpected_io_error(tmp_path, monkeypatch):
    import errno
    from molt import toolchain_identity
    from tests.process_guard_common import current_thread_only

    failure = OSError(errno.EIO, "unexpected input/output failure")

    def is_file(path):
        if path.parent == tmp_path:
            raise failure
        return Path.is_file(path)

    class DiscoveryPath(Path):
        pass

    DiscoveryPath.is_file = current_thread_only(is_file, Path.is_file)
    monkeypatch.setattr(toolchain_identity, "Path", DiscoveryPath)
    with pytest.raises(OSError) as caught:
        agent_coordination.environment_snapshot(
            tmp_path, environ={"PATH": str(tmp_path), "PATHEXT": ".EXE"}
        )
    assert caught.value is failure


def test_optional_discovery_uses_captured_windows_search_policy(tmp_path, monkeypatch):
    from molt import toolchain_identity
    from molt.process_environment import NameRule, ProcessEnvironment
    from tests.process_guard_common import install_thread_module_view

    current = tmp_path / "cwd"
    selected = tmp_path / "selected"
    current.mkdir()
    selected.mkdir()
    for path in (current / "probe.ALT", selected / "probe.ALT", selected / "probe.EXE"):
        path.write_bytes(b"never executed")
        path.chmod(0o755)
    from tests.process_guard_common import ModuleView, current_thread_only

    selected_name = current_thread_only(lambda: "nt", lambda: os.name)

    class WindowsView(ModuleView):
        @property
        def name(self):
            return selected_name()

    install_thread_module_view(monkeypatch, "os", WindowsView(os), toolchain_identity)
    monkeypatch.chdir(current)
    env = ProcessEnvironment(
        {
            "Path": str(selected),
            "PathExt": ".ALT;.EXE",
            "NoDefaultCurrentDirectoryInExePath": "",
        },
        rule=NameRule.WINDOWS,
    )
    # Real Windows proves these leaf spellings name the same entry and emits
    # lowercase. The simulated policy on POSIX preserves the created spelling.
    alt_leaf = "probe.alt" if os.name == "nt" else "probe.ALT"
    exe_leaf = "probe.exe" if os.name == "nt" else "probe.EXE"
    assert agent_coordination.command_paths("probe", env) == [
        str(selected / alt_leaf),
        str(selected / exe_leaf),
    ]
    assert agent_coordination.command_path("probe", env) == str(selected / alt_leaf)
    with_cwd = ProcessEnvironment(
        {"Path": str(selected), "PathExt": ".ALT;.EXE"}, rule=NameRule.WINDOWS
    )
    assert agent_coordination.command_path("probe", with_cwd) == str(current / alt_leaf)
    assert agent_coordination.command_paths("probe", {}) == []
    assert agent_coordination.command_paths("probe", {"PATH": ""}) == []


def test_optional_git_bash_probes_keep_exact_paths_and_skip_denied_mount(
    monkeypatch,
) -> None:
    from molt import toolchain_identity
    from tests.process_guard_common import (
        current_thread_only,
        install_thread_module_view,
    )

    denied = Path("C:/Program Files/Git/bin/bash.exe")
    selected = Path("C:/Program Files/Git/usr/bin/bash.exe")
    observed = []
    failure = OSError("untrusted mount")
    setattr(failure, "winerror", 448)

    def is_file(path):
        observed.append(path)
        if path == denied:
            raise failure
        return path == selected

    class DiscoveryPath(Path):
        pass

    DiscoveryPath.is_file = current_thread_only(is_file, Path.is_file)
    monkeypatch.setattr(agent_coordination, "Path", DiscoveryPath)
    from tests.process_guard_common import ModuleView

    selected_name = current_thread_only(lambda: "nt", lambda: os.name)

    class WindowsView(ModuleView):
        @property
        def name(self):
            return selected_name()

    install_thread_module_view(monkeypatch, "os", WindowsView(os), agent_coordination)
    install_thread_module_view(
        monkeypatch,
        "os",
        os,
        toolchain_identity,
        access=lambda path, mode: path == selected,
    )
    assert agent_coordination.bash_candidates({"PATH": ""}) == [str(selected)]
    assert observed == [
        denied,
        selected,
        Path("C:/Program Files (x86)/Git/bin/bash.exe"),
        Path("C:/Program Files (x86)/Git/usr/bin/bash.exe"),
    ]
    assert agent_coordination.choose_bash({"PATH": ""}) == str(selected)


def test_optional_discovery_reports_unavailable_without_implicit_path(tmp_path):
    snapshot = agent_coordination.environment_snapshot(tmp_path, environ={})
    for name in ("python", "python3", "py"):
        assert snapshot[name] is None
        assert snapshot[name + "_usable"] is False
    assert snapshot["recommended_python_command"] == sys.executable


def _evidence_harvest_fixture(repo: Path):
    _identity_fixture_git(repo, "init", "-q")
    source = repo / "tracked-report.md"
    source.write_bytes(b"this report is already a repository blob\n")
    _identity_fixture_git(repo, "add", "tracked-report.md")
    now = 1_800_000_000.0
    bases = {}
    for name, status in {
        "idle": "done",
        "second": "completed",
        "running": "running",
        "paused": "paused",
        "blocked": "blocked",
        "referenced": "done",
        "recent": "done",
        "missing": None,
        "invalid": "invalid",
    }.items():
        base = repo / "logs/agents" / name
        (base / "artifacts").mkdir(parents=True)
        payload = {"task": name, "status": status}
        if name == "running":
            payload["retained_proof"] = {
                "path": str(repo / "logs/agents/referenced/artifacts/proof.bin")
            }
        if name != "missing":
            (base / "coordination.json").write_text(
                "[]" if name == "invalid" else json.dumps(payload), encoding="utf-8"
            )
        (base / "progress.log").write_bytes(b"a unique progress record\n")
        (base / "artifacts/report-unique.md").write_bytes(b"the unique conclusion\n")
        (base / "artifacts/report-copy.md").write_bytes(source.read_bytes())
        (base / "artifacts/payload.bin").write_bytes(b"\0raw payload" * 100)
        bases[name] = base
        for path in [*base.rglob("*"), base]:
            os.utime(path, (now - 4 * 86400,) * 2)
    # Deep activity keeps the task even when its top-level mtime lags.
    (bases["recent"] / "artifacts/payload.bin").touch()
    os.utime(bases["recent"] / "artifacts/payload.bin", (now - 60,) * 2)
    return now, bases


@pytest.mark.usefixtures("admitted_build_capacity")
def test_daily_harvest_keeps_unique_evidence_and_batches_repository_blob_checks(
    tmp_path, monkeypatch
):
    from collections import Counter
    from tests.process_guard_common import ModuleView
    from molt import checkout_state
    from tools import disk_guard

    # Exercise both deduplication and live-reader exclusion even when
    # every registry and task hashes to the same physical stripe.
    monkeypatch.setattr(checkout_state, "lock_stripe", lambda _: "000")
    now, tasks = _evidence_harvest_fixture(tmp_path)
    reads, commands = Counter(), []
    open_path, popen = Path.open, coordination_records.subprocess.Popen

    def count_read(path, *args, **kwargs):
        mode = args[0] if args else kwargs.get("mode", "r")
        if (
            "r" in mode
            and path.is_file()
            and path.is_relative_to(tmp_path / "logs/agents")
        ):
            reads[path] += 1
        return open_path(path, *args, **kwargs)

    def observe_stream(command, *args, **kwargs):
        commands.append(command)
        return popen(command, *args, **kwargs)

    monkeypatch.setattr(Path, "open", count_read)
    monkeypatch.setattr(
        coordination_records,
        "subprocess",
        ModuleView(coordination_records.subprocess, Popen=observe_stream),
    )
    result = disk_guard.gc(root=tmp_path, env={}, now_fn=lambda: now, log=False)
    assert not result.errors
    assert max(reads.values()) == 2  # text selection plus lossless archive copy
    assert len(commands) == 1 and commands[0][-2:] == ["cat-file", "--batch-check"]
    selected = {
        Path(item["path"]): item
        for item in result.reclaimed
        if item["kind"] == "agent-evidence"
    }
    assert set(selected) == {tasks["idle"], tasks["second"]}
    for base in selected:
        assert (base / "coordination.json").is_file()
        assert (base / "progress.log").read_bytes() == b"a unique progress record\n"
        assert (
            base / "artifacts/report-unique.md"
        ).read_bytes() == b"the unique conclusion\n"
        assert not (base / "artifacts/report-copy.md").exists()
        assert not (base / "artifacts/payload.bin").exists()
        retired = Path(selected[base]["retired_path"])
        assert (
            _archive_payload(retired, "artifacts/payload.bin") == b"\0raw payload" * 100
        )
        assert selected[base]["est_bytes"] == len(b"\0raw payload" * 100) + len(
            b"this report is already a repository blob\n"
        )
    for name in {
        "running",
        "paused",
        "blocked",
        "referenced",
        "recent",
        "missing",
        "invalid",
    }:
        assert (tasks[name] / "artifacts/payload.bin").is_file()
    reasons = {Path(item["path"]).name: item["reason"] for item in result.skipped}
    assert reasons["missing"] == "missing-coordination-record"
    assert reasons["invalid"] == "invalid-coordination-record"


@pytest.mark.parametrize(
    "mutation", ["active", "reference", "idle", "blob", "unique-text", "invalid"]
)
@pytest.mark.usefixtures("admitted_build_capacity")
def test_harvest_rules_have_independent_mutation_oracles(
    tmp_path, monkeypatch, mutation
):
    import re
    from tools import disk_guard

    now, tasks = _evidence_harvest_fixture(tmp_path)
    if mutation == "invalid":
        from dataclasses import replace

        load = coordination_records.load_records

        def accept_invalid(root):
            return [
                replace(record, payload={"task": record.task, "status": "done"})
                if record.status == "invalid"
                else record
                for record in load(root)
            ]

        monkeypatch.setattr(coordination_records, "load_records", accept_invalid)
        expected = tasks["invalid"] / "artifacts/payload.bin"
    elif mutation == "active":
        monkeypatch.setattr(coordination_records, "ACTIVE_STATUSES", frozenset())
        expected = tasks["paused"] / "artifacts/payload.bin"
    elif mutation == "reference":
        monkeypatch.setattr(
            coordination_records, "active_task_references", lambda _: set()
        )
        expected = tasks["referenced"] / "artifacts/payload.bin"
    elif mutation == "idle":
        monkeypatch.setattr(coordination_records, "agent_evidence_idle_s", lambda _: 0)
        expected = tasks["recent"] / "artifacts/payload.bin"
    elif mutation == "blob":
        monkeypatch.setattr(
            coordination_records, "_evidence_blob_id", lambda *_: "0" * 40
        )
        expected = tasks["idle"] / "artifacts/report-copy.md"
    else:
        monkeypatch.setattr(
            coordination_records,
            "_EVIDENCE_NAMES",
            re.compile(r"never-match-any-record$"),
        )
        expected = tasks["idle"] / "artifacts/report-unique.md"
    result = disk_guard.gc(root=tmp_path, env={}, now_fn=lambda: now, log=False)
    assert not result.errors
    with pytest.raises(AssertionError):
        if mutation == "blob":
            assert not expected.exists(), "an exact repository blob was preserved"
        else:
            assert expected.is_file(), f"{mutation} protection was removed"


def test_harvest_dry_run_reports_bytes_and_never_writes(tmp_path):
    from tools import disk_guard

    now, tasks = _evidence_harvest_fixture(tmp_path)
    before = {path.relative_to(tmp_path): path.stat() for path in tmp_path.rglob("*")}
    result = disk_guard.gc(
        root=tmp_path, env={}, now_fn=lambda: now, apply=False, log=False
    )
    assert not result.errors and not result.retirements
    assert {item["path"] for item in result.reclaimed} == {
        str(tasks["idle"]),
        str(tasks["second"]),
    }
    assert all(item["est_bytes"] > 0 for item in result.reclaimed)
    after = {path.relative_to(tmp_path): path.stat() for path in tmp_path.rglob("*")}
    assert before.keys() == after.keys()
    assert all(
        (found.st_ino, found.st_mtime_ns, found.st_size)
        == (after[path].st_ino, after[path].st_mtime_ns, after[path].st_size)
        for path, found in before.items()
    )


@pytest.mark.usefixtures("admitted_build_capacity")
def test_reactivated_task_cannot_be_harvested_from_a_stale_snapshot(
    tmp_path, monkeypatch
):
    from contextlib import contextmanager
    from tools import disk_guard

    now, tasks = _evidence_harvest_fixture(tmp_path)
    original = coordination_records.checkout_state_retirement
    reactivated = False

    @contextmanager
    def reactivate_before_admission(root: Path, *related: Path) -> Iterator[bool]:
        nonlocal reactivated
        if root == tasks["idle"] and not reactivated:
            reactivated = True
            agent_coordination.update_task(
                tmp_path, "idle", status="running", fields={}
            )
        with original(root, *related) as admitted:
            yield admitted

    monkeypatch.setattr(
        coordination_records, "checkout_state_retirement", reactivate_before_admission
    )
    result = disk_guard.gc(root=tmp_path, env={}, now_fn=lambda: now, log=False)
    assert reactivated and not result.errors
    assert (tasks["idle"] / "artifacts/payload.bin").is_file()
    assert any(
        item["path"] == str(tasks["idle"]) and item["reason"] == "coordination-changed"
        for item in result.skipped
    )


@pytest.mark.usefixtures("admitted_build_capacity")
def test_active_reference_in_another_checkout_protects_task_evidence(
    tmp_path, monkeypatch
):
    from molt import checkout_state
    from tools import disk_guard
    from tests.tools.test_disk_guard import _registered_worktree_scope

    # Exercise both deduplication and live-reader exclusion even when
    # every registry and task hashes to the same physical stripe.
    monkeypatch.setattr(checkout_state, "lock_stripe", lambda _: "000")
    scope, main, linked = _registered_worktree_scope(tmp_path)
    now, tasks = _evidence_harvest_fixture(linked)
    payload = b"preserve cross-lane evidence" * 65536
    (tasks["idle"] / "artifacts/payload.bin").write_bytes(payload)
    active = main / "logs/agents/integrator"
    active.mkdir(parents=True)
    (active / "coordination.json").write_text(
        json.dumps(
            {
                "task": "integrator",
                "status": "running",
                "donor": str(tasks["idle"] / "artifacts/payload.bin"),
            }
        ),
        encoding="utf-8",
    )
    result = disk_guard.gc(root=scope, env={}, now_fn=lambda: now, log=False)
    assert not result.errors
    assert (tasks["idle"] / "artifacts/payload.bin").is_file()
    assert any(
        item["path"] == str(tasks["idle"]) and item["reason"] == "active-or-referenced"
        for item in result.skipped
    )
    from tools import molt_dev_storage
    from molt.checkout_state import checkout_state_use
    from tests.process_guard_common import ModuleView

    # The fixture's aged metadata and disk_guard already use this clock;
    # migration's last-use policy must observe that same instant.
    monkeypatch.setattr(
        molt_dev_storage, "time", ModuleView(molt_dev_storage.time, time=lambda: now)
    )

    artifact = tmp_path / "data"
    artifact.mkdir()
    environment = {
        "MOLT_EXT_ROOT": str(artifact),
        "MOLT_TARGET_ROOT": str(tmp_path / "target-root"),
        "HOME": str(tmp_path / "home"),
    }
    rows = molt_dev_storage.migrate(main, environment, apply=False)
    row = next(row for row in rows if row["source"] == str(tasks["idle"]))
    assert row["action"] == "keep"
    (active / "coordination.json").write_text(
        json.dumps({"task": "integrator", "status": "done"}), encoding="utf-8"
    )
    with checkout_state_use(((active.parent, None),), publish=False):
        rows = molt_dev_storage.migrate(main, environment, apply=True)
        row = next(row for row in rows if row["source"] == str(tasks["idle"]))
        assert row["status"] == "registry-in-use"
        assert (tasks["idle"] / "artifacts/payload.bin").read_bytes() == payload
    rows = molt_dev_storage.migrate(main, environment, apply=True)
    row = next(row for row in rows if row["source"] == str(tasks["idle"]))
    assert row["status"] == "compacted"
    assert _archive_payload(Path(row["archive"]), "artifacts/payload.bin") == payload
    assert (tasks["idle"] / "coordination.json").is_file()


@pytest.mark.usefixtures("admitted_build_capacity")
def test_one_unreconciled_evidence_index_is_refused_while_retention_continues(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # 2026-11-04: 240 lane indexes named archives in a scratch tree that was
    # later deleted; the first one aborted every daily retention since.
    from tools import molt_dev_storage
    from tests.process_guard_common import ModuleView
    from tests.tools.test_disk_guard import _registered_worktree_scope

    _, main, linked = _registered_worktree_scope(tmp_path)
    now, tasks = _evidence_harvest_fixture(linked)
    # Above the checkout budget, so the plan selects both tasks for compaction.
    for name in ("idle", "second"):
        payload = tasks[name] / "artifacts/payload.bin"
        payload.write_bytes(b"terminal evidence" * 65536)
        os.utime(payload, (now - 4 * 86400,) * 2)
    monkeypatch.setattr(
        molt_dev_storage, "time", ModuleView(molt_dev_storage.time, time=lambda: now)
    )
    stale = tasks["second"] / "storage-index.json"
    stale.write_text(
        json.dumps(
            {
                "schema": "molt.evidence-index.v1",
                "class": "lane-evidence",
                "source": str(tasks["second"]),
                "archive": str(tmp_path / "deleted-scratch/archive/old.tar.gz"),
                "archive_sha256": "0" * 64,
            }
        ),
        encoding="utf-8",
    )
    os.utime(stale, (now - 4 * 86400,) * 2)
    before = {
        path.relative_to(tasks["second"]): path.read_bytes()
        for path in tasks["second"].rglob("*")
        if path.is_file()
    }
    artifact = tmp_path / "data"
    artifact.mkdir()
    environment = {
        "MOLT_EXT_ROOT": str(artifact),
        "MOLT_TARGET_ROOT": str(tmp_path / "target-root"),
        "HOME": str(tmp_path / "home"),
    }
    rows = molt_dev_storage.migrate(main, environment, apply=True)
    refused = next(row for row in rows if row["source"] == str(tasks["second"]))
    assert refused["status"] == "refused"
    assert "outside its evidence authority" in refused["error"]
    assert {
        path.relative_to(tasks["second"]): path.read_bytes()
        for path in tasks["second"].rglob("*")
        if path.is_file()
    } == before
    compacted = next(row for row in rows if row["source"] == str(tasks["idle"]))
    assert compacted["status"] == "compacted"


@pytest.mark.usefixtures("admitted_build_capacity")
def test_harvest_text_limit_is_inclusive_and_opaque_files_retire(tmp_path):
    from tools import disk_guard

    now, tasks = _evidence_harvest_fixture(tmp_path)
    base = tasks["idle"]
    samples = {
        "hf435-handoff.md": b"x" * (1024 * 1024),
        "report-too-large.md": b"x" * (1024 * 1024 + 1),
        "report-opaque.log": b"\xff\0an opaque report-shaped payload",
    }
    for name, data in samples.items():
        path = base / "artifacts" / name
        path.write_bytes(data)
        os.utime(path, (now - 4 * 86400,) * 2)
    result = disk_guard.gc(root=tmp_path, env={}, now_fn=lambda: now, log=False)
    assert not result.errors
    retired = Path(result.retirements[str(base)])
    assert (base / "artifacts/hf435-handoff.md").read_bytes() == samples[
        "hf435-handoff.md"
    ]
    for name in ("report-too-large.md", "report-opaque.log"):
        assert not (base / "artifacts" / name).exists()
        assert _archive_payload(retired, "artifacts/" + name) == samples[name]


@pytest.mark.usefixtures("admitted_build_capacity")
def test_every_terminal_task_is_harvested_within_the_rotation_bound(
    tmp_path, monkeypatch
):
    """HF-528: large tasks first in path order must not starve the rest."""
    from tests.tools.test_disk_guard import _assert_rotation_bound

    _identity_fixture_git(tmp_path, "init", "-q")
    now = 1_800_000_000.0
    tasks: dict[str, Path] = {}
    for index in range(8):
        name = f"task-{index}"
        base = tmp_path / "logs/agents" / name
        payload = base / "artifacts/payload"
        for part in range(12):
            (payload / f"part-{part % 3}").mkdir(parents=True, exist_ok=True)
            (payload / f"part-{part % 3}/file-{part}.bin").write_bytes(
                b"\0raw payload %d" % part
            )
        (base / "coordination.json").write_text(
            json.dumps({"task": name, "status": "done"}), encoding="utf-8"
        )
        (base / "progress.log").write_bytes(b"unique progress %d\n" % index)
        (base / "artifacts/report-unique.md").write_bytes(b"conclusion %d\n" % index)
        for path in [*base.rglob("*"), base]:
            os.utime(path, (now - 4 * 86400,) * 2)
        tasks[name] = base

    def make_recent(name: str) -> None:
        deep = tasks[name] / "artifacts/payload/part-0/file-0.bin"
        os.utime(deep, (now - 60, now - 60))

    def harvested(name: str) -> bool:
        return not (tasks[name] / "artifacts/payload").exists()

    retirements = _assert_rotation_bound(
        monkeypatch,
        family="agent-evidence",
        gc_root=tmp_path,
        env={},
        now=now,
        roots=tasks,
        keys={name: str(base) for name, base in tasks.items()},
        walk=coordination_records._evidence_inventory,
        make_recent=make_recent,
        # One clock reading per small text record that the harvest checks.
        text_reads=lambda name: (
            len(coordination_records._evidence_inventory(tasks[name], float("inf"))[2])
            + 2
        ),
        retired=harvested,
    )
    for name, base in tasks.items():
        assert (
            base / "artifacts/report-unique.md"
        ).read_bytes() == b"conclusion %d\n" % int(name.rsplit("-", 1)[1])
        if harvested(name):
            moved = Path(retirements[str(base)])
            assert (
                _archive_payload(moved, "artifacts/payload/part-2/file-11.bin")
                == b"\0raw payload 11"
            )
        else:
            assert (
                base / "artifacts/payload/part-2/file-11.bin"
            ).read_bytes() == b"\0raw payload 11"


@pytest.mark.parametrize("interrupted", ["first", "later", "text", "recheck"])
@pytest.mark.usefixtures("admitted_build_capacity")
def test_an_incomplete_evidence_walk_never_harvests(tmp_path, monkeypatch, interrupted):
    """No partial walk or text check moves a task's payload (HF-528)."""
    from molt import checkout_state
    from tools import disk_guard
    from tests.tools.test_disk_guard import _walk_clock

    now, tasks = _evidence_harvest_fixture(tmp_path)
    first, later = tasks["idle"], tasks["second"]
    watched = later if interrupted == "later" else first
    clock = _walk_clock(monkeypatch, budget=float("inf"))
    started = clock.now
    _, _, text = coordination_records._evidence_inventory(watched, float("inf"))
    walk = clock.now - started + 1
    budget = {
        "first": walk / 2,  # The whole budget cannot finish the first walk.
        "later": 2 * walk + len(text) + 3,  # All of the first task, none after.
        "text": walk + 1 + len(text) / 2,  # The walk, then part of its text.
        "recheck": walk + len(text) + 2 + walk / 2,  # All but the recheck walk.
    }[interrupted]
    monkeypatch.setattr(checkout_state, "WALK_BUDGET_S", budget)
    result = disk_guard.gc(root=tmp_path, env={}, now_fn=lambda: now, log=False)
    assert not result.errors
    assert (watched / "artifacts/payload.bin").read_bytes() == b"\0raw payload" * 100
    assert str(watched) not in result.retirements
    reason = (
        "inventory-deferred"
        if interrupted == "later"
        else "inventory-exceeds-pass-budget"
    )
    assert [
        row["reason"]
        for row in result.skipped
        if row["path"] == str(watched) and row["kind"] == "agent-evidence"
    ] == [reason]
    if interrupted == "later":
        assert str(first) in result.retirements, "the completed task is harvested"


@pytest.mark.usefixtures("admitted_build_capacity")
def test_read_observation_does_not_keep_terminal_payloads(tmp_path, monkeypatch):
    from tools import disk_guard

    now, tasks = _evidence_harvest_fixture(tmp_path)
    inventory = coordination_records._evidence_inventory

    def observe_reads(root, deadline):
        result = inventory(root, deadline)
        if root == tasks["idle"]:
            record = root / "coordination.json"
            found = record.stat()
            os.utime(record, ns=(found.st_atime_ns + 1_000_000_000, found.st_mtime_ns))
        return result

    monkeypatch.setattr(coordination_records, "_evidence_inventory", observe_reads)
    result = disk_guard.gc(root=tmp_path, env={}, now_fn=lambda: now, log=False)
    assert not result.errors
    assert not (tasks["idle"] / "artifacts/payload.bin").exists()
    assert (tasks["idle"] / "coordination.json").is_file()
