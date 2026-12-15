from __future__ import annotations

import json
import os
import struct
import shutil
import sys
from pathlib import Path

from tests.process_guard_common import (
    install_module_view,
    GuardedProcessRole,
    resolve_test_process_timeout,
    run_guarded_test_process,
)
from molt.process_environment import NameRule, ProcessEnvironment
import molt.dx as dx
from molt import custody_layout
from molt.checkout_state import scratch_state_root
import pytest
from molt.dx import (
    CANONICAL_RUN_ENV_KEYS,
    DX_ENV_KEYS,
    DxProject,
    RunContext,
    bind_repo_src_pythonpath,
    development_artifacts_requested,
    development_artifact_env,
    render_env,
)
from molt.path_custody import (
    host_path_is_within,
    pure_path_is_within,
)
from tools import hosted_ci_env, run_context_env
from tests.uv_environment_test_support import shared_environment


@pytest.mark.parametrize(
    ("kind", "key"), [("pip-cache", "PIP_CACHE_DIR"), ("ruff-cache", "RUFF_CACHE_DIR")]
)
def test_declared_external_provider_cache_can_publish_its_owner(
    tmp_path: Path, kind: custody_layout.ProviderCacheKind, key: str
) -> None:
    from molt.checkout_state import materialize_provider_cache, read_checkout_owner

    repo = tmp_path / "source"
    repo.mkdir()
    provider = tmp_path / "provider"
    provider.mkdir()
    cache = provider.joinpath(*custody_layout.storage_rule(kind).relative)
    env = ProcessEnvironment({key: str(cache)})

    with dx.storage_write_check(repo, env, molt_only=False):
        materialize_provider_cache(cache, kind=kind)
    owner = read_checkout_owner(cache)
    assert owner is not None and owner.path == provider and owner.kind == kind


@pytest.mark.parametrize(
    ("path", "parent", "expected"),
    [
        (r"C:\root\child", r"\\?\c:\ROOT", True),
        (r"\\?\C:\ROOT\child", r"c:\root", True),
        (r"\\server\share\root\child", r"\\?\UNC\SERVER\share\root", True),
        (r"\\?\UNC\server\share\root\child", r"\\SERVER\share\ROOT", True),
        (r"\\?\C:\root-sibling\child", r"C:\root", False),
        (r"\\?\C:\root.\child", r"C:\root", False),
        (r"\\.\C:\root\child", r"C:\root", False),
    ],
)
def test_windows_path_identity_retains_namespace_and_component_boundaries(
    path: str, parent: str, expected: bool
) -> None:
    assert pure_path_is_within(path, parent) is expected


# Unit cases create independent synthetic project roots. The process-wide
# hosted checkout contract belongs to GITHUB_WORKSPACE, not those fixtures.
pytestmark = pytest.mark.usefixtures("developer_host_context")


@pytest.fixture(autouse=True)
def _isolated_compiler_cache(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    from tests.kache_test_support import isolate_compiler_cache_environment

    isolate_compiler_cache_environment(monkeypatch, tmp_path)


def _clear_run_context_env(monkeypatch: pytest.MonkeyPatch) -> None:
    for key in set(CANONICAL_RUN_ENV_KEYS) | set(DX_ENV_KEYS):
        monkeypatch.delenv(key, raising=False)


def _without_compiler_wasm_toolchain(monkeypatch: pytest.MonkeyPatch) -> None:
    # `--dx` also projects the compiler checkout's own WASI SDK, whose custody
    # needs the hosted contract the autouse fixture removes.
    # These cases check run-context keys, and the WASM projection has its own.
    monkeypatch.setattr(
        run_context_env, "apply_provisioned_wasm_toolchain", lambda _root, _env: ()
    )


def _github_actions_custody_env(
    repo_root: Path, runner_temp: Path, *, sha: str = "a" * 40
) -> dict[str, str]:
    workflow = repo_root / ".github" / "workflows" / "ci.yml"
    workflow.parent.mkdir(parents=True, exist_ok=True)
    workflow.write_text("name: test\n", encoding="utf-8")
    runner_tool_cache = runner_temp.parent / "runner-tool-cache"
    runner_tool_cache.mkdir(parents=True, exist_ok=True)
    env = hosted_ci_env.hosted_job_env(
        repo_root,
        runner_temp,
        sha=sha,
        event_name="push",
        ref="refs/heads/main",
        job="platform-portability",
        run_id="12345",
        run_attempt="2",
    )
    env["RUNNER_TOOL_CACHE"] = str(runner_tool_cache.resolve())
    env["PATH"] = os.environ.get("PATH", "")
    return env


def test_run_context_installs_repo_local_defaults(tmp_path: Path) -> None:
    env = RunContext(tmp_path, session_prefix="test").canonical_env(
        {"PATH": "/usr/bin"},
        create_dirs=False,
    )

    assert env["MOLT_EXT_ROOT"] == str(tmp_path.resolve())
    assert env["MOLT_SESSION_ID"].startswith("test-")
    assert env["MOLT_SESSION_ID_GENERATED"] == "1"
    # No explicit MOLT_SESSION_ID -> STABLE persistent target dir (survives across
    # sessions for warm incremental rebuilds), not a per-session cold dir.
    assert env["CARGO_TARGET_DIR"] == str(tmp_path.resolve() / "target")
    assert env["MOLT_DIFF_CARGO_TARGET_DIR"] == env["CARGO_TARGET_DIR"]
    # The run context leaves incremental to the Cargo profile (dev and dev-fast
    # build workspace crates incrementally); kache caches every crate.
    assert "CARGO_INCREMENTAL" not in env
    assert env["MOLT_CACHE"] == str(tmp_path.resolve() / ".molt_cache")
    # Scratch never lands in the source tree, even for a repo-local root.
    scratch = scratch_state_root(
        custody_layout.out_of_tree_scratch_root(tmp_path), owner=tmp_path, create=False
    )
    assert env["MOLT_DIFF_ROOT"] == str(scratch / "diff")
    assert env["MOLT_DIFF_TMPDIR"] == str(scratch)
    assert env["UV_CACHE_DIR"] == str(tmp_path.resolve() / ".uv-cache")
    assert "UV_PROJECT_ENVIRONMENT" not in env
    assert env["PIP_CACHE_DIR"] == str(tmp_path.resolve() / ".pip-cache")
    assert env["PYTHONPYCACHEPREFIX"] == str(scratch / "pycache")
    assert env["TMPDIR"] == str(scratch)
    assert env["TMP"] == env["TMPDIR"]
    assert env["TEMP"] == env["TMPDIR"]


def test_run_context_preserves_explicit_root_and_session(tmp_path: Path) -> None:
    explicit_root = tmp_path / "external"
    explicit_target = tmp_path / "target-custom"
    env = RunContext(tmp_path, session_prefix="test").canonical_env(
        {
            "MOLT_EXT_ROOT": str(explicit_root),
            "CARGO_TARGET_DIR": str(explicit_target),
            "CARGO_INCREMENTAL": "1",
            "MOLT_SESSION_ID": "caller-session",
        },
        create_dirs=False,
    )

    assert env["MOLT_EXT_ROOT"] == str(explicit_root.resolve())
    assert env["CARGO_TARGET_DIR"] == str(explicit_target)
    assert env["MOLT_DIFF_CARGO_TARGET_DIR"] == str(explicit_target)
    assert env["CARGO_INCREMENTAL"] == "1"
    assert env["MOLT_SESSION_ID"] == "caller-session"
    assert "MOLT_SESSION_ID_GENERATED" not in env


def test_target_dir_stable_by_default_session_scoped_only_when_pinned(
    tmp_path: Path,
) -> None:
    # The cold-every-session killer: without a caller-pinned MOLT_SESSION_ID the
    # Cargo target dir is STABLE (persistent incremental cache reused across
    # sessions/processes); a caller that pins MOLT_SESSION_ID (perf/bench/test-shard
    # isolation) still gets an isolated per-session dir. Regressing this to a
    # per-PID default reintroduces a full cold compile on every invocation.
    ctx = RunContext(tmp_path, session_prefix="test")
    stable = ctx.canonical_env({"PATH": "/usr/bin"}, create_dirs=False)
    assert stable["CARGO_TARGET_DIR"] == str(tmp_path.resolve() / "target")
    assert stable["MOLT_SESSION_ID_GENERATED"] == "1"

    reentered = ctx.canonical_env(
        {
            "PATH": "/usr/bin",
            "MOLT_SESSION_ID": stable["MOLT_SESSION_ID"],
            "MOLT_SESSION_ID_GENERATED": "1",
        },
        create_dirs=False,
    )
    assert reentered["CARGO_TARGET_DIR"] == str(tmp_path.resolve() / "target")

    pinned = ctx.canonical_env(
        {"PATH": "/usr/bin", "MOLT_SESSION_ID": "shard-7"}, create_dirs=False
    )
    assert pinned["CARGO_TARGET_DIR"] == str(
        tmp_path.resolve() / "target" / "sessions" / "shard-7"
    )
    assert "MOLT_SESSION_ID_GENERATED" not in pinned


def test_a_pinned_session_stamps_its_target_after_cargo_use(tmp_path: Path) -> None:
    # Idle session retirement reads last use (HF-313). A new selection has
    # nothing to retire. Once Cargo writes there, the guard stamps its use.
    from molt.checkout_state import LAST_USE_STAMP
    from molt.checkout_state import checkout_state_command_roots, checkout_state_use

    ctx = RunContext(tmp_path, session_prefix="test")
    lane = ctx.canonical_env({"PATH": "/usr/bin", "MOLT_SESSION_ID": "shard-7"})
    session = tmp_path.resolve() / "target" / "sessions" / "shard-7"
    assert Path(lane["CARGO_TARGET_DIR"]) == session
    assert not session.exists()
    roots = checkout_state_command_roots(
        tmp_path, lane, ("cargo", "build"), cwd=tmp_path
    )
    with checkout_state_use(roots):
        assert not session.exists()
        session.mkdir(parents=True)
        (session / "CACHEDIR.TAG").touch()
    assert (session / LAST_USE_STAMP).is_file()

    persistent = tmp_path / "persistent-target"
    explicit = ctx.canonical_env(
        {
            "PATH": "/usr/bin",
            "MOLT_SESSION_ID": "shard-7",
            "CARGO_TARGET_DIR": str(persistent),
        }
    )
    assert explicit["CARGO_TARGET_DIR"] == str(persistent.resolve())
    assert not (persistent / LAST_USE_STAMP).exists()

    # A generated session selects the checkout's own target: no session.
    ctx.canonical_env({"PATH": "/usr/bin"})
    assert [path.name for path in session.parent.iterdir()] == ["shard-7"]


def test_pinned_sessions_sharing_a_long_prefix_get_distinct_targets(
    tmp_path: Path,
) -> None:
    # Agent lanes are named `agent-<task>-<pid>`; a long task name pushes the
    # PID past character 32, where the old component cut every ID.
    first = "agent-unit-agent-440e87baa421421f9c0d6f2e-67518"
    second = "agent-unit-agent-440e87baa421421f9c0d6f2e-67519"
    assert first[:32] == second[:32]
    ctx = RunContext(tmp_path, session_prefix="test")

    targets = {
        ctx.canonical_env(
            {"PATH": "/usr/bin", "MOLT_SESSION_ID": session}, create_dirs=False
        )["CARGO_TARGET_DIR"]
        for session in (first, second)
    }

    assert len(targets) == 2
    for target in targets:
        path = Path(target)
        assert path.parent == tmp_path.resolve() / "target" / "sessions"
        assert len(path.name) <= 32
        assert set(path.name) <= set(
            "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_"
        )


@pytest.mark.parametrize(
    ("session_id", "component"),
    [
        ("shard-7", "shard-7"),
        ("a" * 32, "a" * 32),
        # Rewritten IDs keep 15 sanitized characters, then 16 hex digits of
        # sha256(session ID): printf %s 'alpha/session:beta' | shasum -a 256.
        ("alpha/session:beta", "alpha_session_b-575cb2aec94ffa27"),
        # A safe ID that already has the digest shape cannot pass through, or
        # it could name another session's directory.
        ("dev-0123456789abcdef", "dev-0123456789a-f728f81103144400"),
    ],
)
def test_session_artifact_component_keeps_short_safe_ids_and_digests_the_rest(
    session_id: str, component: str
) -> None:
    assert dx.session_artifact_component(session_id) == component


def test_explicit_development_session_overrides_outer_generated_provenance(
    tmp_path: Path,
) -> None:
    env = development_artifact_env(
        tmp_path,
        {
            "PATH": "/usr/bin",
            "MOLT_SESSION_ID": "guard-outer",
            "MOLT_SESSION_ID_GENERATED": "1",
        },
        session_id="proof-shard",
        create_dirs=False,
    )

    assert env["MOLT_SESSION_ID"] == "proof-shard"
    assert "MOLT_SESSION_ID_GENERATED" not in env
    assert env["CARGO_TARGET_DIR"] == str(
        tmp_path.resolve() / "target" / "sessions" / "proof-shard"
    )


def test_repassed_outer_generated_session_keeps_shared_target_provenance(
    tmp_path: Path,
) -> None:
    env = development_artifact_env(
        tmp_path,
        {
            "PATH": "/usr/bin",
            "MOLT_SESSION_ID": "guard-outer",
            "MOLT_SESSION_ID_GENERATED": "1",
        },
        session_id="guard-outer",
        create_dirs=False,
    )

    assert env["MOLT_SESSION_ID"] == "guard-outer"
    assert env["MOLT_SESSION_ID_GENERATED"] == "1"
    assert env["CARGO_TARGET_DIR"] == str(tmp_path.resolve() / "target")


def test_live_dx_docs_do_not_reintroduce_session_scoped_default() -> None:
    repo = Path(__file__).resolve().parents[1]
    docs = [
        repo / "AGENTS.md",
        repo / "docs" / "agent" / "AGENTS.full.md",
        repo / "docs" / "agent" / "CLAUDE.full.md",
        repo / "docs" / "agent" / "PROOF_QUEUE.md",
        repo / "docs" / "ops" / "INTEGRATION.md",
        repo / "docs" / "design" / "foundation" / "56_dx_buildspeed_tooling.md",
        repo
        / "docs"
        / "design"
        / "foundation"
        / "73_efficient_builds_toolchain_provisioning_binary_cdn.md",
        repo / "docs" / "OPERATIONS.md",
    ]
    forbidden = [
        "MOLT_SESSION_ID` **must be set BEFORE",
        "Default Cargo output is session-scoped",
        "Cargo output remains session-scoped",
        "ALWAYS set `MOLT_SESSION_ID` before ANY build command",
        'CARGO_TARGET_DIR="${MOLT_EXT_ROOT:?}/target/sessions/$MOLT_SESSION_ID"',
        "Agents **MUST** use `export MOLT_SESSION_ID",
    ]

    offenders: list[str] = []
    for path in docs:
        text = path.read_text(encoding="utf-8")
        for needle in forbidden:
            if needle in text:
                offenders.append(f"{path.relative_to(repo)}: {needle}")

    assert offenders == []


def test_development_artifact_env_session_id_overrides_ambient_session(
    tmp_path: Path,
) -> None:
    env = development_artifact_env(
        tmp_path,
        {
            "MOLT_SESSION_ID": "pytest-ambient",
        },
        session_prefix="test",
        session_id="stable-proof",
        create_dirs=False,
    )

    assert env["MOLT_SESSION_ID"] == "stable-proof"
    assert env["CARGO_TARGET_DIR"] == str(
        Path(env["MOLT_EXT_ROOT"]) / "target" / "sessions" / "stable-proof"
    )


def test_canonical_env_stamps_shared_checkout_state_with_its_owner(
    tmp_path: Path,
) -> None:
    from molt import checkout_state

    repo_root = tmp_path / "repo"
    external_root = tmp_path / "external-ssd" / "Molt"
    repo_root.mkdir()
    context = RunContext(
        repo_root, session_prefix="test", prefer_external_artifacts=True
    )
    base = {
        "MOLT_EXTERNAL_ARTIFACT_ROOTS": str(external_root),
        "MOLT_EXTERNAL_MIN_FREE_GB": "0",
        "TMPDIR": "/var/folders/example/T/",
    }
    env = context.canonical_env(base, create_dirs=True)
    target = Path(env["CARGO_TARGET_DIR"])
    owner = checkout_state.CheckoutOwner(repo_root.resolve(), "cargo-target")
    artifact = Path(env["MOLT_EXT_ROOT"])
    assert not target.exists()
    assert checkout_state.bound_checkout_owner(target, artifact) is None
    target.mkdir(parents=True)
    (target / "CACHEDIR.TAG").touch()
    context.canonical_env(base, create_dirs=True)
    # A checkout target's owner is its artifact record's lease (HF-1047).
    assert checkout_state.bound_checkout_owner(target, artifact) == owner
    assert "UV_PROJECT_ENVIRONMENT" not in env
    shared = shared_environment(tmp_path, repo_root, Path(env["MOLT_EXT_ROOT"]))
    image_env = {
        **base,
        "UV_PROJECT_ENVIRONMENT": str(shared),
        "PYTHONPYCACHEPREFIX": str(tmp_path / "foreign-cache"),
        "PYTHONDONTWRITEBYTECODE": "1",
    }
    selected = context.canonical_env(image_env, create_dirs=True)
    assert selected["PYTHONPYCACHEPREFIX"] == str(shared.parent / ".bytecode")
    assert "PYTHONDONTWRITEBYTECODE" not in selected
    borrowed = context.canonical_env(
        {**image_env, "MOLT_VENV": str(tmp_path / "external-borrower")},
        create_dirs=False,
    )
    assert borrowed["PYTHONPYCACHEPREFIX"] == image_env["PYTHONPYCACHEPREFIX"]
    # Every checkout shares the environment: no checkout owns or retires it.
    assert checkout_state.read_checkout_owner(shared) is None
    from molt.build_state_layout import build_state_root

    control = build_state_root(
        project_root=repo_root, cargo_target=target, environment=env
    )
    control.mkdir(parents=True)
    context.canonical_env(base, create_dirs=True)
    assert checkout_state.read_checkout_owner(control) == (
        checkout_state.CheckoutOwner(target.resolve(), "build-control")
    )
    # A plain clone keeps its target inside the checkout: nothing to bind.
    local = RunContext(tmp_path / "clone", session_prefix="test")
    (tmp_path / "clone").mkdir()
    local_env = local.canonical_env({"PATH": "/usr/bin"}, create_dirs=True)
    assert not (
        Path(local_env["CARGO_TARGET_DIR"]) / checkout_state.OWNER_RECORD
    ).exists()


def test_run_context_prefers_healthy_external_artifact_root(tmp_path: Path) -> None:
    repo_root = tmp_path / "repo"
    external_root = tmp_path / "external-ssd" / "Molt"
    repo_root.mkdir()
    env = RunContext(
        repo_root,
        session_prefix="test",
        prefer_external_artifacts=True,
    ).canonical_env(
        {
            "MOLT_EXTERNAL_ARTIFACT_ROOTS": str(external_root),
            "MOLT_EXTERNAL_MIN_FREE_GB": "0",
            "TMPDIR": "/var/folders/example/T/",
        },
        create_dirs=True,
    )

    resolved_external = external_root.resolve()
    assert env["MOLT_EXT_ROOT"] == str(resolved_external)
    assert env["CARGO_TARGET_DIR"] == str(
        resolved_external / "target" / "checkouts" / dx.checkout_component(repo_root)
    )
    assert env["MOLT_DIFF_TMPDIR"] == str(
        scratch_state_root(resolved_external / "tmp", owner=repo_root, create=False)
    )
    assert resolved_external.is_dir()


def test_run_context_prefers_windows_external_drive_artifact_root_by_default(
    monkeypatch,
    tmp_path: Path,
) -> None:
    repo_root = tmp_path / "repo"
    external_root = tmp_path / "external-drive" / "Molt"
    repo_root.mkdir()

    env = RunContext(
        repo_root,
        session_prefix="test",
        prefer_external_artifacts=True,
    ).canonical_env(
        {
            "MOLT_EXTERNAL_ARTIFACT_ROOTS": str(external_root),
            "MOLT_EXTERNAL_MIN_FREE_GB": "0",
        },
        create_dirs=True,
    )

    resolved_external = external_root.resolve()
    assert env["MOLT_EXT_ROOT"] == str(resolved_external)
    assert env["CARGO_TARGET_DIR"] == str(
        resolved_external / "target" / "checkouts" / dx.checkout_component(repo_root)
    )
    assert env["MOLT_DIFF_TMPDIR"] == str(
        scratch_state_root(resolved_external / "tmp", owner=repo_root, create=False)
    )
    assert env["TMPDIR"] == str(
        scratch_state_root(resolved_external / "tmp", owner=repo_root, create=False)
    )
    assert resolved_external.is_dir()


def test_run_context_skips_unhealthy_windows_external_candidate(
    monkeypatch,
    tmp_path: Path,
) -> None:
    repo_root = tmp_path / "repo"
    unhealthy = tmp_path / "unhealthy" / "Molt"
    healthy = tmp_path / "healthy" / "Molt"
    repo_root.mkdir()

    def fake_accepts_child_dirs(path: Path, *, create_dirs: bool) -> bool:
        del create_dirs
        return path != unhealthy

    monkeypatch.setattr(
        dx, "_artifact_root_accepts_child_dirs", fake_accepts_child_dirs
    )

    env = RunContext(
        repo_root,
        session_prefix="test",
        prefer_external_artifacts=True,
    ).canonical_env(
        {
            "MOLT_EXTERNAL_ARTIFACT_ROOTS": os.pathsep.join(
                (str(unhealthy), str(healthy))
            ),
            "MOLT_EXTERNAL_MIN_FREE_GB": "0",
        },
        create_dirs=True,
    )

    resolved_external = healthy.resolve()
    assert env["MOLT_EXT_ROOT"] == str(resolved_external)
    assert env["TMPDIR"] == str(
        scratch_state_root(resolved_external / "tmp", owner=repo_root, create=False)
    )


def test_an_artifact_root_proves_child_creation_once(tmp_path: Path) -> None:
    root = tmp_path / "external" / "Molt"
    assert dx._artifact_root_accepts_child_dirs(root, create_dirs=True)
    assert [entry.name for entry in root.iterdir()] == [dx._ARTIFACT_ROOT_MARKER]

    # Later checks read the proof: a build lists the root, and an entry added
    # and removed there on each check would change it during every build.
    before = root.stat().st_mtime_ns
    assert dx._artifact_root_accepts_child_dirs(root, create_dirs=True)
    assert [entry.name for entry in root.iterdir()] == [dx._ARTIFACT_ROOT_MARKER]
    assert root.stat().st_mtime_ns == before


@pytest.mark.skipif(
    os.name == "nt" or os.geteuid() == 0,
    reason="POSIX permission bits do not bind Windows ACLs or root",
)
def test_an_artifact_root_without_proof_must_accept_a_child(tmp_path: Path) -> None:
    root = tmp_path / "read-only"
    root.mkdir()
    root.chmod(0o500)
    try:
        assert not dx._artifact_root_accepts_child_dirs(root, create_dirs=True)
    finally:
        root.chmod(0o700)
    assert list(root.iterdir()) == []


@pytest.mark.parametrize("suffix", ["", "build"])
def test_run_context_external_requirement_refuses_checkout_outputs(tmp_path, suffix):
    repo = tmp_path / "repo"
    repo.mkdir()
    with pytest.raises(
        dx.DxConfigError, match="MOLT_EXT_ROOT must be outside the checkout"
    ):
        RunContext(repo).canonical_env(
            {
                "MOLT_EXT_ROOT": str(repo / suffix),
                "MOLT_REQUIRE_EXTERNAL_ARTIFACTS": "1",
            },
            create_dirs=False,
        )


def test_run_context_prefers_external_without_rejecting_explicit_user_output_root(
    monkeypatch,
    tmp_path: Path,
) -> None:
    repo_root = tmp_path / "repo"
    user_output_root = repo_root / "build" / "wasm" / "case"
    repo_root.mkdir()

    env = RunContext(
        repo_root,
        session_prefix="test",
        prefer_external_artifacts=True,
    ).canonical_env(
        {
            "MOLT_EXT_ROOT": str(user_output_root),
            "MOLT_EXTERNAL_MIN_FREE_GB": "0",
        },
        create_dirs=False,
    )

    resolved_output_root = user_output_root.resolve()
    assert env["MOLT_EXT_ROOT"] == str(resolved_output_root)
    assert env["CARGO_TARGET_DIR"] == str(
        resolved_output_root / "target" / "checkouts" / dx.checkout_component(repo_root)
    )


def test_run_context_require_external_artifacts_forces_candidate(
    monkeypatch,
    tmp_path: Path,
) -> None:
    repo_root = tmp_path / "repo"
    external_root = tmp_path / "external-drive" / "Molt"
    repo_root.mkdir()

    env = RunContext(repo_root, session_prefix="test").canonical_env(
        {
            "MOLT_REQUIRE_EXTERNAL_ARTIFACTS": "1",
            "MOLT_EXTERNAL_ARTIFACT_ROOTS": str(external_root),
            "MOLT_EXTERNAL_MIN_FREE_GB": "0",
        },
        create_dirs=True,
    )

    assert env["MOLT_EXT_ROOT"] == str(external_root.resolve())
    assert env["CARGO_TARGET_DIR"] == str(
        external_root.resolve()
        / "target"
        / "checkouts"
        / dx.checkout_component(repo_root)
    )


def test_development_artifacts_requested_is_explicit_dev_control_plane() -> None:
    assert not development_artifacts_requested({})
    assert not development_artifacts_requested({"MOLT_REQUIRE_EXTERNAL_ARTIFACTS": ""})
    assert development_artifacts_requested({"MOLT_REQUIRE_EXTERNAL_ARTIFACTS": "1"})
    assert development_artifacts_requested({"MOLT_PREFER_EXTERNAL_ARTIFACTS": "true"})
    assert development_artifacts_requested({"MOLT_PREFER_EXTERNAL_ARTIFACTS": "yes"})


@pytest.mark.parametrize(
    "key", ["CARGO_TARGET_DIR", "MOLT_CACHE", "UV_CACHE_DIR", "TMPDIR"]
)
def test_run_context_external_requirement_checks_explicit_output_consumers(
    tmp_path, key
):
    repo = tmp_path / "repo"
    repo.mkdir()
    with pytest.raises(dx.DxConfigError, match=f"{key} must be outside the checkout"):
        RunContext(repo).canonical_env(
            {
                "MOLT_EXT_ROOT": str(tmp_path / "outside"),
                "MOLT_REQUIRE_EXTERNAL_ARTIFACTS": "1",
                key: str(repo / "output"),
            },
            create_dirs=False,
        )


def test_run_context_preserves_nonambient_tmpdir_with_external_root(
    tmp_path: Path,
) -> None:
    repo_root = tmp_path / "repo"
    external_root = tmp_path / "external-ssd" / "Molt"
    explicit_tmp = tmp_path / "explicit-tmp"
    repo_root.mkdir()
    env = RunContext(
        repo_root,
        session_prefix="test",
        prefer_external_artifacts=True,
    ).canonical_env(
        {
            "MOLT_EXTERNAL_ARTIFACT_ROOTS": str(external_root),
            "MOLT_EXTERNAL_MIN_FREE_GB": "0",
            "TMPDIR": str(explicit_tmp),
        },
        create_dirs=False,
    )

    assert env["MOLT_EXT_ROOT"] == str(external_root.resolve())
    assert env["TMPDIR"] == str(explicit_tmp)


def test_run_context_can_force_repo_defaults_except_explicit_keys(
    tmp_path: Path,
) -> None:
    ambient_root = tmp_path / "ambient"
    explicit_cache = tmp_path / "cache"
    forced_keys = tuple(key for key in CANONICAL_RUN_ENV_KEYS if key != "MOLT_CACHE")
    env = RunContext(tmp_path, session_prefix="forced").canonical_env(
        {
            "MOLT_EXT_ROOT": str(ambient_root),
            "MOLT_CACHE": str(explicit_cache),
            "MOLT_SESSION_ID": "ambient-session",
        },
        create_dirs=False,
        force_default_keys=forced_keys,
    )

    assert env["MOLT_EXT_ROOT"] == str(tmp_path.resolve())
    assert env["MOLT_SESSION_ID"].startswith("forced-")
    assert env["CARGO_TARGET_DIR"] == str(
        tmp_path.resolve() / "target" / "sessions" / env["MOLT_SESSION_ID"]
    )
    assert env["MOLT_CACHE"] == str(explicit_cache)


def test_run_context_shell_exports_are_eval_safe(tmp_path: Path) -> None:
    env = RunContext(tmp_path, session_prefix="quote").canonical_env(
        {
            "MOLT_SESSION_ID": 'session-"$`\\',
        },
        create_dirs=False,
    )

    shell = run_context_env.emit_shell_exports(env, ("MOLT_SESSION_ID",))

    assert shell == 'export MOLT_SESSION_ID="session-\\"\\$\\`\\\\"'


def test_run_context_env_dx_uses_stable_uv_project_environment(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    _clear_run_context_env(monkeypatch)
    _without_compiler_wasm_toolchain(monkeypatch)
    ambient_pythonpath = tmp_path / "ambient-pythonpath"
    monkeypatch.setenv("PYTHONPATH", str(ambient_pythonpath))

    assert (
        run_context_env.main(
            [
                "--root",
                str(tmp_path),
                "--dx",
                "--format",
                "json",
            ]
        )
        == 0
    )

    payload = json.loads(capsys.readouterr().out)
    env = payload["env"]
    assert env["MOLT_SESSION_ID"].startswith("run-")
    assert env["MOLT_SESSION_ID_GENERATED"] == "1"
    assert "UV_PROJECT_ENVIRONMENT" not in env
    assert env["PYTHONPATH"].split(os.pathsep) == [
        str(tmp_path.resolve() / "src"),
        str(ambient_pythonpath),
    ]


def test_run_context_env_session_id_scopes_cargo_not_uv_project_environment(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    _clear_run_context_env(monkeypatch)
    _without_compiler_wasm_toolchain(monkeypatch)

    assert (
        run_context_env.main(
            [
                "--root",
                str(tmp_path),
                "--session-id",
                "witness-warm",
                "--dx",
                "--format",
                "json",
            ]
        )
        == 0
    )

    payload = json.loads(capsys.readouterr().out)
    env = payload["env"]
    assert env["MOLT_SESSION_ID"] == "witness-warm"
    assert "MOLT_SESSION_ID_GENERATED" not in env
    assert env["CARGO_TARGET_DIR"] == str(
        tmp_path.resolve() / "target" / "sessions" / "witness-warm"
    )
    assert "UV_PROJECT_ENVIRONMENT" not in env


def test_run_context_env_preserves_explicit_uv_project_environment(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    _without_compiler_wasm_toolchain(monkeypatch)
    explicit = tmp_path / "custom-venv"
    monkeypatch.setenv("UV_PROJECT_ENVIRONMENT", str(explicit))

    assert (
        run_context_env.main(
            [
                "--root",
                str(tmp_path),
                "--dx",
                "--format",
                "json",
            ]
        )
        == 0
    )

    payload = json.loads(capsys.readouterr().out)
    env = payload["env"]
    assert env["UV_PROJECT_ENVIRONMENT"] == str(explicit.resolve())


@pytest.mark.parametrize("projection", ["canonical", "dx", "cli", "dev", "setup"])
def test_shared_bytecode_cache_survives_environment_projections(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    projection: str,
) -> None:
    import argparse
    import shlex
    import sys

    from molt.cli import dx_cli, setup_readiness
    from tests.process_guard_common import run_custody_subject_process
    from tools import dev

    _clear_run_context_env(monkeypatch)
    _without_compiler_wasm_toolchain(monkeypatch)
    repo = tmp_path / "repo"
    artifacts = tmp_path / "artifacts"
    shared = shared_environment(tmp_path, repo, artifacts)
    monkeypatch.setenv("MOLT_EXT_ROOT", str(artifacts))
    monkeypatch.setenv("UV_PROJECT_ENVIRONMENT", str(shared))
    monkeypatch.setenv("PYTHONDONTWRITEBYTECODE", "1")
    monkeypatch.delenv("MOLT_VENV", raising=False)

    if projection in {"canonical", "dx"}:
        args = ["--root", str(repo), "--format", "json"]
        if projection == "dx":
            args.append("--dx")
        assert run_context_env.main(args) == 0
        exported = json.loads(capsys.readouterr().out)["env"]
    elif projection == "cli":
        monkeypatch.setattr(dx_cli, "_dx_project_from_cwd", lambda: DxProject(repo))
        assert (
            dx_cli._handle_env(
                argparse.Namespace(create_dirs=False, json=True, format="json")
            )
            == 0
        )
        exported = json.loads(capsys.readouterr().out)["env"]
    elif projection == "setup":
        exported = setup_readiness._canonical_env_defaults(repo)
    else:
        dev._print_canonical_env(DxProject(repo).dx_env(os.environ, create_dirs=False))
        exported = dict(
            shlex.split(line)[1].split("=", 1)
            for line in capsys.readouterr().out.splitlines()
        )

    prefix = str(shared.parent / ".bytecode")
    assert exported["PYTHONPYCACHEPREFIX"] == prefix
    assert "PYTHONDONTWRITEBYTECODE" not in exported
    # The serialized environment alone sets startup policy: a child started
    # from it writes bytecode, into the shared cache.
    completed = run_custody_subject_process(
        [
            sys.executable,
            "-S",
            "-c",
            "import sys; print(int(sys.dont_write_bytecode), sys.pycache_prefix)",
        ],
        env={
            **{k: v for k, v in os.environ.items() if k != "PYTHONDONTWRITEBYTECODE"},
            **exported,
        },
        capture_output=True,
        text=True,
        check=True,
    )
    assert completed.stdout == f"0 {prefix}\n"


@pytest.mark.parametrize(
    ("format", "expected"),
    [
        ("dotenv", "PYTHONDONTWRITEBYTECODE=1"),
        ("posix", 'export PYTHONDONTWRITEBYTECODE="1"'),
        ("powershell", "$env:PYTHONDONTWRITEBYTECODE = '1'"),
        ("cmd", 'set "PYTHONDONTWRITEBYTECODE=1"'),
    ],
)
def test_shell_exports_retain_bytecode_write_policy(format, expected) -> None:
    assert render_env({"PYTHONDONTWRITEBYTECODE": "1"}, DX_ENV_KEYS, format) == expected


def test_run_context_dx_env_installs_cross_platform_tool_defaults(
    tmp_path: Path, short_cargo_cache: Path
) -> None:
    env = RunContext(tmp_path, session_prefix="dx").dx_env(
        {
            "MOLT_BACKEND_DAEMON_SOCKET_ROOT": str(tmp_path / "sockets"),
            "MOLT_EXT_ROOT": str(short_cargo_cache.parent),
        },
        create_dirs=False,
    )

    assert env["MOLT_BACKEND_DAEMON_SOCKET_DIR"].startswith(
        str((tmp_path / "sockets").resolve())
    )
    # The compiler cache is selected at the Cargo boundary, never exported.
    assert "RUSTC_WRAPPER" not in env and "KACHE_CACHE_DIR" not in env
    assert env["MOLT_CACHE_MAX_GB"] == "30"
    assert env["MOLT_CACHE_MAX_AGE_DAYS"] == "30"


@pytest.mark.skipif(os.name != "posix", reason="Unix socket transport")
def test_dx_default_socket_directory_supports_actual_unix_bind(tmp_path: Path) -> None:
    import socket
    import uuid

    # macOS temporary roots and guarded command roots can exceed sun_path
    # before DX adds the checkout directory and the CLI adds its socket name.
    directory = dx.backend_daemon_socket_dir(
        tmp_path, {"TMPDIR": str(tmp_path / ("long-temporary-root-" * 12))}
    )
    directory.mkdir(parents=True, exist_ok=True)
    path = directory / f"moltbd.{uuid.uuid4().hex[:16]}.sock"
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as endpoint:
        endpoint.bind(str(path))
        try:
            assert path.is_socket()
        finally:
            path.unlink()


@pytest.mark.skipif(os.name != "posix", reason="Unix daemon default")
@pytest.mark.parametrize("alias", [False, True])
def test_dx_default_socket_root_outlives_guarded_command_scratch(
    tmp_path: Path, alias: bool
) -> None:
    scratch = tmp_path / "command-scratch"
    scratch.mkdir()
    selected = scratch
    if alias:
        selected = tmp_path / "scratch-alias"
        selected.symlink_to(scratch, target_is_directory=True)
    env = {key: str(selected) for key in ("TMPDIR", "TMP", "TEMP")}
    env["MOLT_GUARD_SCRATCH_ROOT"] = str(scratch)

    root = dx._backend_daemon_socket_root(env)

    assert not host_path_is_within(root, scratch)


def test_dx_keeps_explicit_socket_directory_without_deriving_a_default(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    def unexpected_default(*_args):
        pytest.fail("an explicit socket directory needs no default resolution")

    monkeypatch.setattr(dx, "backend_daemon_socket_dir", unexpected_default)
    env = RunContext(tmp_path).dx_env(
        {
            "MOLT_BACKEND_DAEMON_SOCKET_DIR": "operator-selected",
            "MOLT_RUST_COMPILER_CACHE": "off",
        },
        create_dirs=False,
    )

    assert env["MOLT_BACKEND_DAEMON_SOCKET_DIR"] == "operator-selected"


def test_dx_env_sets_uv_copy_link_mode_for_windows_exfat_root(
    monkeypatch,
    tmp_path: Path,
) -> None:
    repo_root = tmp_path / "repo"
    external_root = tmp_path / "external" / "Molt"
    repo_root.mkdir()
    monkeypatch.setattr(dx, "_artifact_root_is_windows_exfat", lambda _path: True)

    env = RunContext(
        repo_root,
        session_prefix="test",
        prefer_external_artifacts=True,
    ).dx_env(
        {
            "MOLT_EXTERNAL_ARTIFACT_ROOTS": str(external_root),
            "MOLT_EXTERNAL_MIN_FREE_GB": "0",
        },
        create_dirs=True,
    )

    assert env["MOLT_EXT_ROOT"] == str(external_root.resolve())
    assert env["UV_LINK_MODE"] == "copy"


def test_dx_env_preserves_explicit_uv_link_mode_on_exfat_root(
    monkeypatch,
    tmp_path: Path,
) -> None:
    repo_root = tmp_path / "repo"
    external_root = tmp_path / "external" / "Molt"
    repo_root.mkdir()
    monkeypatch.setattr(dx, "_artifact_root_is_windows_exfat", lambda _path: True)

    env = RunContext(
        repo_root,
        session_prefix="test",
        prefer_external_artifacts=True,
    ).dx_env(
        {
            "MOLT_EXTERNAL_ARTIFACT_ROOTS": str(external_root),
            "MOLT_EXTERNAL_MIN_FREE_GB": "0",
            "UV_LINK_MODE": "hardlink",
        },
        create_dirs=True,
    )

    assert env["UV_LINK_MODE"] == "hardlink"


def test_dx_env_renders_shell_neutral_and_powershell(tmp_path: Path) -> None:
    env = RunContext(tmp_path, session_prefix="quote").dx_env(
        {
            "MOLT_SESSION_ID": "session-'value'",
        },
        create_dirs=False,
    )

    dotenv = render_env(env, ("MOLT_SESSION_ID",), "dotenv")
    powershell = render_env(env, ("MOLT_SESSION_ID",), "powershell")

    assert dotenv == "MOLT_SESSION_ID=session-'value'"
    assert powershell == "$env:MOLT_SESSION_ID = 'session-''value'''"


def test_dx_project_preserves_explicit_root_with_external_defaults(
    tmp_path: Path,
) -> None:
    project_root = tmp_path / "repo"
    project_root.mkdir()
    (project_root / "pyproject.toml").write_text(
        """
[tool.molt.dx]
prefer_external_artifacts = true

[tool.molt.dx.env]
MOLT_EXT_ROOT = "{artifact_root}"
MOLT_CACHE = "{artifact_root}/.molt_cache"
UV_CACHE_DIR = "{artifact_root}/.uv-cache"
PYTHONPATH = "{root}/src"
""".lstrip(),
        encoding="utf-8",
    )
    explicit_root = tmp_path / "operator-root"

    env = DxProject(project_root).canonical_env(
        {
            "PATH": "/usr/bin",
            "MOLT_EXT_ROOT": str(explicit_root),
        },
        create_dirs=False,
    )

    resolved_root = explicit_root.resolve()
    assert env["MOLT_EXT_ROOT"] == str(resolved_root)
    assert env["CARGO_TARGET_DIR"] == str(
        resolved_root / "target" / "checkouts" / dx.checkout_component(project_root)
    )
    assert env["MOLT_CACHE"] == str(resolved_root / ".molt_cache")
    assert env["PYTHONPATH"] == str(project_root / "src")


@pytest.mark.parametrize("key", ["TMPDIR", "MOLT_DIFF_ROOT", "PYTHONPYCACHEPREFIX"])
def test_dx_project_rejects_templated_scratch_roots(tmp_path: Path, key: str) -> None:
    project_root = tmp_path / "repo"
    project_root.mkdir()
    (project_root / "pyproject.toml").write_text(
        f'[tool.molt.dx.env]\n{key} = "{{artifact_root}}/tmp"\n', encoding="utf-8"
    )
    with pytest.raises(dx.DxConfigError, match=f"must not set {key}: scratch roots"):
        DxProject(project_root).canonical_env({"PATH": "/usr/bin"}, create_dirs=False)


def test_dx_project_scratch_stays_out_of_an_in_checkout_artifact_root() -> None:
    root = DxProject.from_current_repo().root
    env = DxProject(root).canonical_env(
        {"PATH": "/usr/bin", "MOLT_EXT_ROOT": str(root)}, create_dirs=False
    )
    scratch = scratch_state_root(
        custody_layout.scratch_root(root, root), owner=root, create=False
    )
    assert not scratch.is_relative_to(root)
    # Every scratch key agrees with the one layout authority.
    assert {key: env[key] for key in ("TMPDIR", "MOLT_DIFF_TMPDIR")} == {
        "TMPDIR": str(scratch),
        "MOLT_DIFF_TMPDIR": str(scratch),
    }
    assert env["MOLT_DIFF_ROOT"] == str(scratch / "diff")
    assert env["PYTHONPYCACHEPREFIX"] == str(scratch / "pycache")


def test_dx_project_dx_env_uses_same_key_authority(
    short_cargo_cache: Path, tmp_path: Path
) -> None:
    # POSIX keeps the fixture short for Unix sockets. Windows has no such
    # socket and keeps that fixture inside the checkout, where a nested
    # project's custody root is promoted past the checkout (custody_layout);
    # its pytest root lies outside every checkout.
    parent = short_cargo_cache.parent if os.name == "posix" else tmp_path
    project_root = parent / "repo"
    project_root.mkdir()
    (project_root / "pyproject.toml").write_text(
        "[tool.molt.dx]\nprefer_external_artifacts = false\n",
        encoding="utf-8",
    )

    env = DxProject(project_root).dx_env({"PATH": "/usr/bin"}, create_dirs=False)

    assert tuple(key for key in DX_ENV_KEYS if key in env)
    assert env["MOLT_EXT_ROOT"] == str(project_root.resolve())
    assert env["PYTHONPATH"] == str(project_root.resolve() / "src")


def test_bind_repo_src_pythonpath_deletes_ambient_import_authority(
    tmp_path: Path,
) -> None:
    repo_root = tmp_path / "repo"
    ambient = tmp_path / "unrelated-src"
    env = {"PYTHONPATH": os.pathsep.join((str(ambient), "relative-src"))}

    bind_repo_src_pythonpath(repo_root, env)

    assert env["PYTHONPATH"] == str(repo_root.resolve() / "src")


def test_default_artifact_root_is_the_custody_root(
    monkeypatch,
    tmp_path: Path,
) -> None:
    # The checkout-family root is the only automatic root on every OS. Capacity-
    # selected volumes may be explicit outputs, but never custody by label.
    primary = tmp_path / "primary"
    repo_root = primary / "molt-src"
    repo_root.mkdir(parents=True)
    monkeypatch.setattr(
        dx, "_host_scratch_roots", lambda: ((tmp_path / "ambient").resolve(),)
    )
    monkeypatch.setattr(
        dx,
        "canonical_molt_root",
        lambda _root, *, require_exists=True: primary.resolve(),
    )

    roots = dx._default_external_artifact_roots(repo_root)

    assert roots == (primary,)


def test_clone_outside_a_checkout_family_keeps_scratch_out_of_the_source_tree(
    monkeypatch,
    tmp_path: Path,
) -> None:
    # A plain clone is its own custody root, so artifacts stay repo-local (the
    # Cargo norm). Scratch, temp, and bytecode must still never land in the
    # source tree, where runtime fixtures reject them.
    repo_root = tmp_path / "clone"
    repo_root.mkdir()
    monkeypatch.setattr(
        dx, "_host_scratch_roots", lambda: ((tmp_path / "ambient").resolve(),)
    )
    monkeypatch.setattr(
        dx,
        "canonical_molt_root",
        lambda root, *, require_exists=True: Path(root).resolve(),
    )

    env = RunContext(
        repo_root, session_prefix="test", prefer_external_artifacts=True
    ).canonical_env({"MOLT_EXTERNAL_MIN_FREE_GB": "0"}, create_dirs=False)

    source = repo_root.resolve()
    assert Path(env["MOLT_EXT_ROOT"]) == source
    for key in (
        "TMPDIR",
        "TMP",
        "TEMP",
        "MOLT_DIFF_TMPDIR",
        "MOLT_DIFF_ROOT",
        "PYTHONPYCACHEPREFIX",
    ):
        scratch = Path(env[key])
        assert source not in (scratch, *scratch.parents), (key, scratch)
    assert Path(env["TMPDIR"]) == scratch_state_root(
        custody_layout.out_of_tree_scratch_root(repo_root),
        owner=repo_root,
        create=False,
    )


@pytest.fixture
def family_layout(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> tuple[Path, Path]:
    """A `<family>/worktrees/lane` checkout family; returns (family, lane).

    The host temp root is pinned away from ``tmp_path``: a session inside a
    run context has ``TMPDIR`` at the family's run scratch, which holds the
    pytest temp root, and would make every fixture project "explicit scratch".
    """
    monkeypatch.setattr(
        dx, "_host_scratch_roots", lambda: ((tmp_path / "ambient").resolve(),)
    )
    family = tmp_path / "Molt"
    lane = family / "worktrees" / "lane"
    lane.mkdir(parents=True)
    return family.resolve(), lane.resolve()


def test_artifact_root_is_what_canonical_env_exports(
    tmp_path: Path, family_layout: tuple[Path, Path]
) -> None:
    family, lane = family_layout
    explicit = tmp_path / "external"

    # Unset: the family root, never the worktree.
    assert dx.artifact_root(lane, {}) == family
    # Set: the operator's root; a relative value anchors at the checkout.
    assert dx.artifact_root(lane, {"MOLT_EXT_ROOT": str(explicit)}) == (
        explicit.resolve()
    )
    assert dx.artifact_root(lane, {"MOLT_EXT_ROOT": "out"}) == lane / "out"
    for env in ({}, {"MOLT_EXT_ROOT": str(explicit)}):
        exported = RunContext(lane).canonical_env(env, create_dirs=False)
        assert Path(exported["MOLT_EXT_ROOT"]) == dx.artifact_root(lane, env)


def test_root_env_enters_only_the_family_molt_roots(
    tmp_path: Path, family_layout: tuple[Path, Path]
) -> None:
    """A test session builds where a developer run does (HF-114)."""
    family, lane = family_layout
    caller = {
        "TMPDIR": str(tmp_path / "caller-tmp"),
        "UV_PROJECT_ENVIRONMENT": str(tmp_path / "caller-venv"),
        "MOLT_SESSION_ID": "pytest-41",
        "MOLT_SESSION_ID_GENERATED": "1",
    }

    env = RunContext(lane, session_prefix="pytest").root_env(caller)

    # Only the Molt roots enter; tool caches, scratch and the session stay.
    assert set(env) == set(caller) | set(dx.MOLT_ROOT_ENV_KEYS)
    assert {key: env[key] for key in caller} == caller
    assert env["MOLT_EXT_ROOT"] == str(family)
    # A generated session id never scopes the target: this checkout's stable one.
    assert env["CARGO_TARGET_DIR"] == str(
        family / "target" / "checkouts" / dx.checkout_component(lane)
    )
    assert env["MOLT_DIFF_CARGO_TARGET_DIR"] == str(
        family / "target" / "checkouts" / dx.checkout_component(lane)
    )
    for key in dx.MOLT_ROOT_ENV_KEYS:
        path = Path(env[key])
        assert lane not in (path, *path.parents), (key, path)
    assert not (family / "target").exists()


def test_root_env_keeps_explicit_roots_and_pinned_sessions(
    tmp_path: Path, family_layout: tuple[Path, Path]
) -> None:
    family, lane = family_layout
    explicit = tmp_path / "explicit-target"

    kept = RunContext(lane).root_env({"CARGO_TARGET_DIR": str(explicit)})
    pinned = RunContext(lane).root_env({"MOLT_SESSION_ID": "shard-a"})

    assert kept["CARGO_TARGET_DIR"] == str(explicit.resolve())
    assert kept["MOLT_DIFF_CARGO_TARGET_DIR"] == str(explicit.resolve())
    assert pinned["CARGO_TARGET_DIR"] == str(
        family
        / "target"
        / "checkouts"
        / dx.checkout_component(lane)
        / "sessions"
        / "shard-a"
    )
    assert pinned["MOLT_SESSION_ID"] == "shard-a"


def test_root_env_gives_a_plain_clone_its_own_unscoped_target(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(
        dx, "_host_scratch_roots", lambda: ((tmp_path / "ambient").resolve(),)
    )
    clone = tmp_path / "src" / "clone"
    clone.mkdir(parents=True)
    generated = {"MOLT_SESSION_ID": "pytest-41", "MOLT_SESSION_ID_GENERATED": "1"}

    env = RunContext(clone.resolve()).root_env(generated)

    # A plain clone is its own artifact root and builds in its own target,
    # as a developer run does, but never under a generated session.
    assert env["MOLT_EXT_ROOT"] == str(clone.resolve())
    assert env["CARGO_TARGET_DIR"] == str(clone.resolve() / "target")
    # Differential scratch still leaves the checkout.
    for key in ("MOLT_DIFF_ROOT", "MOLT_DIFF_TMPDIR"):
        path = Path(env[key])
        assert clone.resolve() not in (path, *path.parents), (key, path)


def test_configured_artifact_root_is_none_when_unset_or_blank(tmp_path: Path) -> None:
    assert dx.configured_artifact_root({}, relative_to=tmp_path) is None
    assert dx.configured_artifact_root(
        {"MOLT_EXT_ROOT": " "}, relative_to=tmp_path
    ) is (None)
    assert (
        dx.configured_artifact_root({"MOLT_EXT_ROOT": "rel"}, relative_to=tmp_path)
        == (tmp_path / "rel").resolve()
    )


@pytest.fixture
def bound_artifact_family(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    from molt import disk_capacity

    main = tmp_path / "family" / "molt-src"
    main.mkdir(parents=True)
    _git(main, "init", "-q", "-b", "main")
    _git(main, "commit", "-q", "--allow-empty", "-m", "family")
    # Git common-directory membership, rather than naming convention, binds
    # this checkout. A linked worktree can live anywhere on every host.
    lane = tmp_path / "other-parent" / "linked-checkout"
    _git(main, "worktree", "add", "-q", "--detach", str(lane))
    artifacts = tmp_path / "artifacts"
    artifacts.mkdir()
    monkeypatch.setattr(
        disk_capacity, "_default_measure_free_bytes", lambda _: 64 * 1024**3
    )
    dx.set_artifact_root_binding(main, artifacts, {})
    return main.resolve(), lane.resolve(), artifacts.resolve()


def test_family_binding_enforces_raw_hot_headroom_at_writer_boundaries(
    bound_artifact_family: tuple[Path, Path, Path],
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from molt import default_paths, disk_capacity, temporary_artifacts
    from molt.cargo_execution_policy import require_cargo_build_capacity
    from molt.exact_json import write_exact

    _main, lane, artifact = bound_artifact_family
    hot = tmp_path / "hot"
    hot.mkdir()
    write_exact(
        artifact / default_paths.HOT_STATE_RECORD,
        {
            "schema": default_paths.HOT_STATE_SCHEMA,
            "root": str(hot),
            "budget_bytes": 1 << 20,
        },
    )
    floor = default_paths.HOT_STATE_MIN_FREE_BYTES
    monkeypatch.setattr(
        disk_capacity,
        "_default_measure_free_bytes",
        lambda path: floor - 1 if path.is_relative_to(hot) else floor,
    )

    def reject_estimate(path: Path) -> int:
        pytest.fail(f"raw admission queried a purgeable estimate at {path}")

    monkeypatch.setattr(disk_capacity, "_darwin_important_usage_bytes", reject_estimate)
    # An explicitly selected hot target must still pay that device's reserve.
    cargo_target = hot / "target" / "checkouts" / dx.checkout_component(lane)
    token = "a" * 32
    scratch_env = {
        "MOLT_MEMORY_GUARD_TOKEN": token,
        "MOLT_MEMORY_GUARD_MARKER": str(artifact / "guard.json"),
        "MOLT_SCRATCH_STORAGE": f"disk:{hot}",
    }
    for admit in (
        lambda: require_cargo_build_capacity(
            ("cargo", "build"),
            cwd=lane,
            env={"CARGO_TARGET_DIR": str(cargo_target)},
        ),
        lambda: temporary_artifacts.acquire_guard_scratch(lane, scratch_env),
    ):
        with pytest.raises(disk_capacity.DiskCapacityError) as failure:
            admit()
        probe = failure.value.diagnostic["probes"][0]
        assert probe["free_bytes"] == floor - 1
        assert probe["required_bytes"] == floor
    assert not cargo_target.exists()
    assert not (temporary_artifacts.scratch_root(lane, scratch_env) / token).exists()


@pytest.mark.parametrize("name_rule", [NameRule.EXACT, NameRule.WINDOWS])
def test_artifact_binding_is_family_wide_without_shell_environment(
    bound_artifact_family, name_rule
):
    main, lane, artifacts = bound_artifact_family
    environment = ProcessEnvironment({}, rule=name_rule)
    assert dx.artifact_root_binding_path(main) == (
        main / ".git" / "molt" / "artifact-root.v2.json"
    )
    assert dx.artifact_root_binding_path(lane) == dx.artifact_root_binding_path(main)
    for checkout in (main, lane):
        selection = dx.artifact_root_selection(checkout, environment)
        assert (selection.root, selection.source) == (artifacts, "family-binding")
        assert (
            dx.configured_artifact_root(environment, relative_to=checkout) == artifacts
        )
        assert dx.artifact_root(checkout, environment) == artifacts
        assert dx.project_cargo_target_base(checkout, environment) == artifacts
        assert dx.project_cargo_target_dir(checkout, environment).parent.parent == (
            artifacts / "target"
        )
        for context in (RunContext(checkout), DxProject(checkout)):
            selected = context.canonical_env(environment, create_dirs=False)
            assert selected["MOLT_EXT_ROOT"] == str(artifacts)
            assert selected["MOLT_CACHE"] == str(artifacts / ".molt_cache")
        forced = RunContext(checkout).canonical_env(
            {"MOLT_EXT_ROOT": str(main.parent / "ambient-root")},
            create_dirs=False,
            force_default_keys=dx.MOLT_ROOT_ENV_KEYS,
        )
        assert forced["MOLT_EXT_ROOT"] == str(artifacts)
        assert not (checkout / "target").exists()


@pytest.mark.parametrize(
    "state", ["missing", "replaced", "file", "full", "unmeasurable", "unwritable"]
)
def test_bound_root_failure_never_selects_a_fallback(
    bound_artifact_family, monkeypatch, state
):
    from molt import disk_capacity

    main, lane, artifacts = bound_artifact_family
    # Establish the cached record before media changes: live health must
    # still be checked even though configuration bytes are read just once.
    assert dx.artifact_root(main, {}) == artifacts
    if state in {"missing", "replaced", "file"}:
        artifacts.rename(artifacts.with_name("retained-artifacts"))
        if state == "replaced":
            artifacts.mkdir()
        elif state == "file":
            artifacts.write_bytes(b"not a directory")
    elif state == "unwritable":
        original_access = os.access
        # A private os view keeps the fake out of every other module.
        install_module_view(
            monkeypatch,
            "os",
            os,
            dx,
            access=lambda path, mode: (
                False if path == artifacts else original_access(path, mode)
            ),
        )
    else:

        def measure(_):
            if state == "unmeasurable":
                raise OSError("fixture measurement refused")
            return 20 * 1024**3 - 1

        monkeypatch.setattr(disk_capacity, "_default_measure_free_bytes", measure)
        monkeypatch.setattr(disk_capacity, "_darwin_important_usage_bytes", measure)
    env = {
        "MOLT_EXTERNAL_ARTIFACT_ROOTS": str(main.parent),
        "MOLT_PREFER_EXTERNAL_ARTIFACTS": "1",
    }
    for select in (
        lambda: dx.artifact_root(lane, env),
        lambda: dx.configured_artifact_root(env, relative_to=lane),
        lambda: dx.project_cargo_target_base(lane, env),
        lambda: RunContext(lane).canonical_env(env, create_dirs=False),
        lambda: DxProject(lane).canonical_env(env, create_dirs=False),
    ):
        with pytest.raises(dx.DxConfigError) as refused:
            select()
        diagnostic = str(refused.value)
        assert str(artifacts) in diagnostic
        assert "artifact-root --bind" in diagnostic and "--clear" in diagnostic
        if state in {"full", "unmeasurable"}:
            assert "capacity=" in diagnostic and "required=" in diagnostic
        elif state == "replaced":
            assert "identity changed" in diagnostic
    assert not (lane / "target").exists()


@pytest.mark.parametrize("name_rule", [NameRule.EXACT, NameRule.WINDOWS])
def test_explicit_root_precedes_even_a_broken_binding(bound_artifact_family, name_rule):
    main, lane, artifacts = bound_artifact_family
    artifacts.rename(artifacts.with_name("offline"))
    override = main.parent.parent / "override"
    key = "molt_ext_root" if name_rule == NameRule.WINDOWS else "MOLT_EXT_ROOT"
    env = ProcessEnvironment({key: str(override)}, rule=name_rule)
    selection = dx.artifact_root_selection(lane, env)
    assert (selection.root, selection.source) == (override, "explicit-env")
    assert dx.configured_artifact_root(env, relative_to=lane) == override


def test_plain_clone_default_is_reported_and_creates_no_binding(tmp_path):
    clone = tmp_path / "plain-clone"
    clone.mkdir()
    _git(clone, "init", "-q", "-b", "main")
    selection = dx.artifact_root_selection(clone, {})
    assert (selection.root, selection.source) == (
        clone.resolve(),
        "plain-clone-default",
    )
    assert dx.configured_artifact_root({}, relative_to=clone) is None
    assert dx.project_cargo_target_base(clone, {}) == clone
    assert not (clone / ".git" / "molt").exists()


def test_family_binding_is_read_once_across_threads_and_checkouts(
    bound_artifact_family, monkeypatch
):
    from concurrent.futures import ThreadPoolExecutor
    from molt import exact_json

    main, lane, artifacts = bound_artifact_family
    original = exact_json.read_exact
    reads = []

    def read(path, **kwargs):
        reads.append(path)
        return original(path, **kwargs)

    monkeypatch.setattr(exact_json, "read_exact", read)
    with ThreadPoolExecutor(max_workers=4) as workers:
        selected = list(
            workers.map(
                lambda checkout: dx.artifact_root(checkout, {}), [main, lane] * 4
            )
        )
    assert selected == [artifacts] * 8
    assert reads == [main / ".git" / "molt" / "artifact-root.v2.json"]


def test_fresh_process_resolves_the_family_binding_without_root_variables(
    bound_artifact_family,
):
    _, lane, artifacts = bound_artifact_family
    code = """\
import json, sys
from pathlib import Path
from molt import disk_capacity
from molt.dx import artifact_root_selection
disk_capacity._default_measure_free_bytes = lambda _: 64 * 1024**3
selected = artifact_root_selection(Path(sys.argv[1]), {})
print(json.dumps([str(selected.root), selected.source]))
"""
    completed = run_guarded_test_process(
        [sys.executable, "-c", code, str(lane)],
        env={
            **os.environ,
            "PYTHONPATH": str(Path(__file__).resolve().parents[1] / "src"),
        },
        timeout=60,
    )
    assert completed.returncode == 0, completed.stderr
    assert json.loads(completed.stdout) == [str(artifacts), "family-binding"]


@pytest.mark.parametrize(
    "contents", ["{}", '{"schema":1,"schema":2}', "x" * (16 * 1024 + 1)]
)
def test_invalid_binding_refuses_and_can_be_cleared(tmp_path, contents):
    clone = tmp_path / "clone"
    clone.mkdir()
    _git(clone, "init", "-q", "-b", "main")
    record = clone / ".git" / "molt" / "artifact-root.v2.json"
    record.parent.mkdir()
    record.write_text(contents, encoding="utf-8")
    explicit = tmp_path / "operator-override"
    assert dx.artifact_root(clone, {"MOLT_EXT_ROOT": str(explicit)}) == explicit
    with pytest.raises(dx.DxConfigError, match="cannot read artifact-root binding"):
        dx.artifact_root(clone, {})
    dx.set_artifact_root_binding(clone, None, {})
    assert not record.exists()
    assert dx.artifact_root(clone, {}) == clone


def test_a_binding_record_written_again_at_its_path_is_read_again(
    tmp_path: Path,
) -> None:
    """The binding cache is keyed by the record's file identity, not its path:
    a record removed and written again (another process's provisioning, a
    reused directory) must not return the earlier record's verdict."""
    clone = tmp_path / "clone"
    clone.mkdir()
    _git(clone, "init", "-q", "-b", "main")
    record = clone / ".git" / "molt" / "artifact-root.v2.json"
    record.parent.mkdir()
    assert dx.artifact_root(clone, {}) == clone  # absent: cached as absent
    record.write_text('{"schema":1,"schema":2}', encoding="utf-8")
    with pytest.raises(dx.DxConfigError, match="duplicate JSON key"):
        dx.artifact_root(clone, {})
    record.unlink()
    assert dx.artifact_root(clone, {}) == clone


def test_artifact_root_refuses_the_checkout_when_external_is_required(
    tmp_path: Path,
) -> None:
    clone = tmp_path / "clone"
    clone.mkdir()
    with pytest.raises(dx.DxConfigError, match="outside the checkout"):
        dx.artifact_root(
            clone,
            {"MOLT_EXT_ROOT": str(clone), "MOLT_REQUIRE_EXTERNAL_ARTIFACTS": "1"},
        )


def test_scratch_dir_and_tmpdir_share_one_root(
    family_layout: tuple[Path, Path],
) -> None:
    family, lane = family_layout

    scratch = scratch_state_root(family / "tmp", owner=lane, create=False)
    assert dx.scratch_root(lane, {}) == scratch
    assert not scratch.exists(), "selection must remain read-only"
    assert dx.scratch_dir(lane, "bench", {}) == scratch / "bench"
    assert (
        dx.scratch_dir(lane, "runtime_safety/miri", {})
        == scratch / "runtime_safety" / "miri"
    )
    exported = RunContext(lane).canonical_env({}, create_dirs=False)
    assert Path(exported["TMPDIR"]) == dx.scratch_root(lane, {})


@pytest.mark.parametrize("purpose", ["", "/abs", "a/../b", "a//b", ".", "a\\b"])
def test_scratch_purpose_must_be_a_relative_name(tmp_path: Path, purpose: str) -> None:
    with pytest.raises(ValueError, match="relative name"):
        dx.scratch_dir(tmp_path, purpose, {})


def test_scratch_never_lands_in_a_plain_clone(tmp_path: Path) -> None:
    clone = tmp_path / "src" / "clone"
    clone.mkdir(parents=True)
    for env in ({}, {"MOLT_EXT_ROOT": str(clone)}):
        for path in (
            dx.scratch_root(clone, env),
            dx.scratch_dir(clone, "bench", env),
            dx.control_state_dir(clone, "memory_guard", env),
            dx.proof_scratch_root(clone, env),
        ):
            assert clone.resolve() not in (path, *path.parents), (env, path)


@pytest.mark.parametrize("prefix", ["", "disk:"])
def test_selected_storage_moves_scratch_but_not_control_state(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    family_layout: tuple[Path, Path],
    prefix: str,
) -> None:
    family, lane = family_layout
    ram = tmp_path / "ram"
    ram.mkdir()
    env = {"MOLT_SCRATCH_STORAGE": prefix + str(ram)}

    selected = dx.scratch_storage(env)
    assert selected.mode == ("disk" if prefix else "memory")
    assert selected.root == ram.resolve()

    scratch = dx.scratch_root(lane, env)
    assert scratch.parent.parent == ram.resolve()
    assert dx.scratch_dir(lane, "gs", env) == scratch.parent / "gs"
    # Locks and guard markers stay where every process looks for them.
    assert dx.control_state_dir(lane, "memory_guard", env) == (
        family / "tmp" / "memory_guard"
    )
    exported = RunContext(lane).canonical_env(env, create_dirs=False)
    assert Path(exported["TMPDIR"]) == scratch
    assert Path(exported["MOLT_DIFF_ROOT"]) == scratch / "diff"

    shm = tmp_path / "shm"
    shm.mkdir()
    monkeypatch.setattr(dx, "SHARED_MEMORY_ROOT", shm)
    assert dx.scratch_root(lane, {"MOLT_SCRATCH_STORAGE": "memory"}).parent.parent == (
        shm.resolve()
    )


@pytest.mark.parametrize("raw", ["", "disk"])
def test_disk_storage_is_the_default(raw: str) -> None:
    storage = dx.scratch_storage({"MOLT_SCRATCH_STORAGE": raw})
    assert storage.mode == "disk"
    assert storage.root is None


def test_memory_storage_never_creates_a_ram_disk(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    missing = tmp_path / "not-mounted"
    with pytest.raises(dx.DxConfigError, match="never creates or mounts"):
        dx.scratch_storage({"MOLT_SCRATCH_STORAGE": str(missing)})
    assert not missing.exists()
    monkeypatch.setattr(dx, "SHARED_MEMORY_ROOT", missing)
    with pytest.raises(dx.DxConfigError, match="does not have"):
        dx.scratch_storage({"MOLT_SCRATCH_STORAGE": "memory"})
    with pytest.raises(dx.DxConfigError, match="absolute path"):
        dx.scratch_storage({"MOLT_SCRATCH_STORAGE": "ram"})


@pytest.mark.parametrize("prefix", ["", "disk:"])
def test_selected_storage_inside_the_checkout_is_refused(
    family_layout: tuple[Path, Path],
    prefix: str,
) -> None:
    _family_root, lane = family_layout
    inside = lane / "ram"
    inside.mkdir()
    with pytest.raises(dx.DxConfigError, match="outside the checkout"):
        dx.scratch_root(lane, {"MOLT_SCRATCH_STORAGE": prefix + str(inside)})


@pytest.mark.parametrize("raw", ["disk:", "disk:relative"])
def test_explicit_disk_storage_requires_an_absolute_directory(raw: str) -> None:
    with pytest.raises(dx.DxConfigError, match="absolute path"):
        dx.scratch_storage({"MOLT_SCRATCH_STORAGE": raw})


def test_explicit_disk_storage_never_creates_the_selected_root(tmp_path: Path) -> None:
    missing = tmp_path / "not-created"
    with pytest.raises(dx.DxConfigError, match="not a directory"):
        dx.scratch_storage({"MOLT_SCRATCH_STORAGE": f"disk:{missing}"})
    assert not missing.exists()


def test_proof_scratch_root_prefers_the_queue_issued_root(
    tmp_path: Path, family_layout: tuple[Path, Path]
) -> None:
    family, lane = family_layout
    issued = tmp_path / "queue" / "scratch"

    assert dx.proof_scratch_root(lane, {}) == scratch_state_root(
        family / "tmp", owner=lane, create=False
    )
    assert dx.proof_scratch_root(lane, {"MOLT_PROOF_SCRATCH_ROOT": str(issued)}) == (
        issued.resolve()
    )


def test_run_context_keeps_explicit_d_scratch_out_of_toolchain_custody(
    monkeypatch,
    tmp_path: Path,
) -> None:
    repo_root = tmp_path / "repo"
    repo_root.mkdir()
    if os.name != "nt":
        pytest.skip("concrete drive-path resolution requires a Windows host")
    env = RunContext(
        repo_root,
        session_prefix="test",
        prefer_external_artifacts=True,
    ).canonical_env({"MOLT_EXT_ROOT": r"D:\scratch"}, create_dirs=False)

    assert env["MOLT_EXT_ROOT"] == str(Path(r"D:\scratch").resolve())
    assert env["MOLT_TARGET_ROOT"] == str(dx.checkout_custody(repo_root).toolchain_root)


def test_run_context_projects_selected_artifact_root(
    monkeypatch,
    tmp_path: Path,
) -> None:
    primary = tmp_path / "Molt"
    repo_root = primary / "molt-src"
    repo_root.mkdir(parents=True)
    monkeypatch.setattr(
        dx, "_host_scratch_roots", lambda: ((tmp_path / "ambient").resolve(),)
    )
    monkeypatch.setattr(
        dx,
        "canonical_molt_root",
        lambda _root, *, require_exists=True: primary.resolve(),
    )

    env = RunContext(
        repo_root,
        session_prefix="test",
        prefer_external_artifacts=True,
    ).dx_env(
        {
            "PATH": "/usr/bin",
            "MOLT_EXTERNAL_ARTIFACT_ROOTS": str(primary),
            "MOLT_EXTERNAL_MIN_FREE_GB": "0",
        },
        create_dirs=False,
    )
    payload = dx.dx_env_payload(env, DX_ENV_KEYS)["env"]
    assert payload["MOLT_EXT_ROOT"] == env["MOLT_EXT_ROOT"]

    assert env["MOLT_EXT_ROOT"] == str(primary.resolve())


def test_run_context_fallback_preserves_checkout_family_artifact_custody(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    custody_root = tmp_path / "Molt"
    worktree = custody_root / "worktrees" / "lane"
    is_dir = Path.is_dir
    monkeypatch.setattr(
        Path, "is_dir", lambda path: path == custody_root or is_dir(path)
    )
    monkeypatch.setattr(
        dx, "_host_scratch_roots", lambda: ((tmp_path / "ambient").resolve(),)
    )
    monkeypatch.setattr(
        dx, "require_external_artifact_root", lambda *args, **kwargs: None
    )

    env = RunContext(
        worktree,
        session_prefix="proof-rust",
        prefer_external_artifacts=True,
    ).dx_env({}, create_dirs=False)

    assert env["MOLT_EXT_ROOT"] == str(custody_root.resolve())
    assert env["CARGO_TARGET_DIR"] == str(
        custody_root.resolve()
        / "target"
        / "checkouts"
        / dx.checkout_component(worktree)
    )


def test_plain_tree_toolchain_root_is_child_of_its_custody_root(tmp_path: Path) -> None:
    custody = tmp_path / "custody"
    worktree = custody / "worktrees" / "lane"
    worktree.mkdir(parents=True)
    resolved = dx.checkout_custody(worktree)
    assert (
        resolved.toolchain_root
        == resolved.custody_root / dx.DEFAULT_TARGET_ROOT_DIRNAME
    )


@pytest.mark.parametrize("name", ["OneDrive", "ordinary"])
def test_canonical_custody_uses_checkout_family_not_directory_brand(tmp_path, name):
    family = tmp_path / name
    checkout = family / "molt-src"
    checkout.mkdir(parents=True)
    assert dx.canonical_molt_root(checkout) == family.resolve()


@pytest.mark.parametrize(
    ("runner_source", "runner_temp", "runner_custody"),
    [
        (
            r"D:\a\molt\molt",
            r"D:\a\_temp",
            r"D:\a\_temp\molt-proof-queue-windows",
        ),
        (
            "/home/runner/work/molt/molt",
            "/home/runner/work/_temp",
            "/home/runner/work/_temp/molt-proof-queue-linux",
        ),
        (
            "/Users/runner/work/molt/molt",
            "/Users/runner/work/_temp",
            "/Users/runner/work/_temp/molt-proof-queue-macos",
        ),
    ],
    ids=("windows", "linux", "macos"),
)
def test_path_roles_distinguish_hosted_runner_matrix_from_durable_authority(
    runner_source: str,
    runner_temp: str,
    runner_custody: str,
) -> None:
    assert pure_path_is_within(runner_custody, runner_temp)
    assert host_path_is_within(runner_custody, runner_temp)


def test_verified_github_checkout_separates_source_from_execution_custody(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    repo_root = tmp_path / "runner-work" / "molt" / "molt"
    repo_root.mkdir(parents=True)
    runner_temp = tmp_path / "runner-temp"
    sha = "b" * 40
    env = _github_actions_custody_env(repo_root, runner_temp, sha=sha)
    monkeypatch.setattr(dx, "git_checkout_head", lambda _root: sha)

    custody = dx.checkout_custody(repo_root, env)
    resolved = RunContext(
        repo_root, session_prefix="queue", prefer_external_artifacts=True
    ).canonical_env(env, create_dirs=True)

    assert custody.kind == "github-actions-ephemeral"
    assert custody.source_root == repo_root.resolve()
    assert custody.custody_root == (runner_temp / "molt-custody").resolve()
    assert Path(resolved["MOLT_EXT_ROOT"]) == custody.custody_root
    assert Path(resolved["MOLT_TARGET_ROOT"]) == custody.toolchain_root
    for key in dx.CANONICAL_ROOT_ENV_KEYS:
        value = resolved.get(key)
        if value:
            assert not dx._path_is_within(Path(value), repo_root), key


def test_github_actions_flag_alone_cannot_self_attest_custody(tmp_path: Path) -> None:
    custody = dx.checkout_custody(
        tmp_path,
        {"GITHUB_ACTIONS": "true", "CI": "true"},
    )

    assert custody.kind in {"durable", "explicit-scratch"}
    assert custody.kind != "github-actions-ephemeral"
    assert custody.custody_root == tmp_path.resolve()


def test_explicit_scratch_preserves_explicit_external_artifact_authority(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    repo_root = tmp_path / "repo"
    external_root = tmp_path / "external" / "Molt"
    repo_root.mkdir()
    external_root.mkdir(parents=True)
    monkeypatch.setattr(dx.tempfile, "gettempdir", lambda: str(tmp_path))

    custody = dx.checkout_custody(repo_root)
    env = RunContext(
        repo_root,
        session_prefix="scratch",
        prefer_external_artifacts=True,
    ).canonical_env(
        {
            "MOLT_EXTERNAL_ARTIFACT_ROOTS": str(external_root),
            "MOLT_EXTERNAL_MIN_FREE_GB": "0",
        },
        create_dirs=True,
    )

    assert custody.kind == "explicit-scratch"
    assert not custody.source_only
    assert env["MOLT_EXT_ROOT"] == str(external_root.resolve())


def test_workflow_issued_scratch_root_does_not_depend_on_tempfile_cache(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    workspace = tmp_path / "workspace"
    workspace.mkdir()
    runner_temp = tmp_path / "runner-temp"
    env = _github_actions_custody_env(workspace, runner_temp)
    issued_root = Path(env[dx.GITHUB_ACTIONS_EPHEMERAL_ROOT_ENV])
    repo_root = issued_root / "tmp" / "pytest" / "repo"
    repo_root.mkdir(parents=True)
    monkeypatch.setattr(dx.tempfile, "gettempdir", lambda: str(tmp_path / "ambient"))
    monkeypatch.setenv("GITHUB_ACTIONS", "true")
    monkeypatch.setenv("CI", "true")
    monkeypatch.setenv("RUNNER_TEMP", str(runner_temp))

    custody = dx.checkout_custody(repo_root, {})

    assert custody.kind == "explicit-scratch"
    assert custody.custody_root == repo_root.resolve()


def test_child_environment_cannot_fabricate_scratch_custody(monkeypatch, tmp_path):
    repo = tmp_path / "untrusted" / "repo"
    repo.mkdir(parents=True)
    monkeypatch.setattr(
        dx, "_host_scratch_roots", lambda: (tmp_path / "real-host-temp",)
    )
    custody = dx.checkout_custody(
        repo,
        {
            "GITHUB_ACTIONS": "true",
            "CI": "true",
            "RUNNER_TEMP": str(repo.parent),
        },
    )
    assert custody.kind == "durable"
    assert custody.custody_root == repo.resolve()


@pytest.mark.parametrize(
    ("key", "value", "message"),
    [
        ("GITHUB_WORKSPACE", "wrong-workspace", "GITHUB_WORKSPACE"),
        ("GITHUB_SHA", "c" * 40, "checkout HEAD mismatch"),
        ("GITHUB_REPOSITORY", "attacker/fork", "checked-in workflow ref"),
        ("RUNNER_OS", "wrong-os", "RUNNER_OS"),
    ],
)
def test_github_checkout_custody_rejects_mismatched_reserved_facts(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    key: str,
    value: str,
    message: str,
) -> None:
    repo_root = tmp_path / "repo"
    repo_root.mkdir()
    runner_temp = tmp_path / "runner-temp"
    sha = "d" * 40
    env = _github_actions_custody_env(repo_root, runner_temp, sha=sha)
    env[key] = value
    monkeypatch.setattr(dx, "git_checkout_head", lambda _root: sha)

    with pytest.raises(dx.DxConfigError, match=message):
        dx.checkout_custody(repo_root, env)


def test_github_checkout_custody_rejects_root_outside_runner_temp(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    repo_root = tmp_path / "repo"
    repo_root.mkdir()
    runner_temp = tmp_path / "runner-temp"
    sha = "e" * 40
    env = _github_actions_custody_env(repo_root, runner_temp, sha=sha)
    env[dx.GITHUB_ACTIONS_EPHEMERAL_ROOT_ENV] = str(tmp_path / "outside")
    monkeypatch.setattr(dx, "git_checkout_head", lambda _root: sha)

    with pytest.raises(dx.DxConfigError, match="child of RUNNER_TEMP"):
        dx.checkout_custody(repo_root, env)


@pytest.mark.parametrize("key", ["MOLT_TARGET_ROOT", "MOLT_EXT_ROOT"])
@pytest.mark.parametrize("symlinked", [False, True])
def test_ephemeral_checkout_rejects_canonical_root_inside_source_tree(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, key: str, symlinked: bool
) -> None:
    repo_root = tmp_path / "repo"
    repo_root.mkdir()
    runner_temp = tmp_path / "runner-temp"
    sha = "f" * 40
    env = _github_actions_custody_env(repo_root, runner_temp, sha=sha)
    selected = repo_root
    if symlinked:
        selected = tmp_path / "repo-alias"
        try:
            selected.symlink_to(repo_root, target_is_directory=True)
        except OSError as exc:
            pytest.skip(f"directory symlinks are unavailable: {exc}")
    env[key] = str(selected / "artifacts")
    monkeypatch.setattr(dx, "git_checkout_head", lambda _root: sha)

    with pytest.raises(dx.DxConfigError, match=f"cannot own {key}"):
        RunContext(repo_root).canonical_env(env, create_dirs=False)


@pytest.mark.skipif(os.name != "nt", reason="drive-letter semantics are Windows-only")
def test_verified_github_checkout_on_d_is_source_only(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    fixture_repo = tmp_path / "fixture-repo"
    fixture_repo.mkdir()
    sha = "1" * 40
    env = _github_actions_custody_env(fixture_repo, tmp_path / "fixture-temp", sha=sha)
    source_root = Path(r"D:\a\molt\molt")
    runner_temp = Path(r"D:\a\_temp")
    env["GITHUB_WORKSPACE"] = str(source_root)
    env["RUNNER_TEMP"] = str(runner_temp)
    env[dx.GITHUB_ACTIONS_EPHEMERAL_ROOT_ENV] = str(
        runner_temp / "molt-proof-queue-12345-2-windows-2022"
    )
    monkeypatch.setattr(dx, "git_checkout_head", lambda _root: sha)

    custody = dx._github_actions_checkout_custody(
        source_root, env, require_exists=False
    )

    assert custody is not None
    assert custody.kind == "github-actions-ephemeral"
    assert custody.source_root == source_root.resolve()
    assert custody.custody_root != custody.source_root


@pytest.mark.skipif(os.name != "nt", reason="drive-letter semantics are Windows-only")
def test_verified_windows_ci_keeps_d_toolchain_cache_ephemeral(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    repo_root = tmp_path / "repo"
    repo_root.mkdir()
    sha = "2" * 40
    env = _github_actions_custody_env(repo_root, tmp_path / "runner-temp", sha=sha)
    env["RUNNER_TOOL_CACHE"] = r"D:\hostedtoolcache\windows"
    monkeypatch.setattr(dx, "git_checkout_head", lambda _root: sha)

    custody = dx.checkout_custody(repo_root, env, require_exists=False)

    assert custody.ephemeral
    assert (
        custody.toolchain_root == custody.custody_root / dx.DEFAULT_TARGET_ROOT_DIRNAME
    )


def test_canonical_env_preserves_explicit_toolchain_root_and_adds_ruff_cache(
    monkeypatch,
    tmp_path: Path,
) -> None:
    repo_root = tmp_path / "repo"
    external_root = tmp_path / "external" / "Molt"
    custody_root = tmp_path / "custody"
    repo_root.mkdir()
    custody_root.mkdir()
    monkeypatch.setattr(
        dx,
        "checkout_custody",
        lambda _root, _env=None, require_exists=True: dx.CheckoutCustody(
            source_root=repo_root.resolve(),
            custody_root=custody_root.resolve(),
            toolchain_root=custody_root.resolve() / dx.DEFAULT_TARGET_ROOT_DIRNAME,
            kind="durable",
        ),
    )
    monkeypatch.setattr(
        dx,
        "_default_external_artifact_roots",
        lambda _root, _env=None: (external_root,),
    )

    explicit_toolchain = tmp_path / "explicit-toolchain"
    env = RunContext(
        repo_root, session_prefix="test", prefer_external_artifacts=True
    ).canonical_env(
        {"MOLT_EXTERNAL_MIN_FREE_GB": "0", "MOLT_TARGET_ROOT": str(explicit_toolchain)},
        create_dirs=True,
    )

    resolved_output = external_root.resolve()
    assert env["MOLT_TARGET_ROOT"] == str(explicit_toolchain.resolve())
    assert env["RUFF_CACHE_DIR"] == str(resolved_output / ".ruff-cache")


@pytest.mark.parametrize("rule", [NameRule.EXACT, NameRule.WINDOWS])
@pytest.mark.parametrize(
    "producer",
    ["context", "roots", "context_dx", "project", "project_dx", "development", "uv"],
)
def test_explicit_toolchain_root_is_preserved_independent_of_artifact_root(
    tmp_path, rule, producer
):
    repo = tmp_path / "repo"
    repo.mkdir()
    tools = tmp_path / "separate tools"
    alias_tools = tmp_path / "alias tools"
    outputs = tmp_path / "builds"
    env = ProcessEnvironment(
        {
            "MOLT_TARGET_ROOT": str(tools),
            "molt_target_root": str(alias_tools),
            "MOLT_EXT_ROOT": str(outputs),
            "MOLT_RUST_COMPILER_CACHE": "off",
            "pythonhome": "caller alias",
            "Uv_Project_Environment": str(tmp_path / "python environment"),
        },
        rule=rule,
    )
    original = dict(env)
    context = RunContext(repo)
    project = DxProject(repo)
    if producer == "context":
        resolved = context.canonical_env(env, create_dirs=False)
    elif producer == "roots":
        resolved = context.root_env(env)
    elif producer == "context_dx":
        resolved = context.dx_env(env, create_dirs=False)
    elif producer == "project":
        resolved = project.canonical_env(env, create_dirs=False)
    elif producer == "project_dx":
        resolved = project.dx_env(env, create_dirs=False)
    elif producer == "development":
        resolved = development_artifact_env(repo, env, create_dirs=False)
    else:
        shared = shared_environment(tmp_path, repo, tmp_path / "images")
        env = env.updated({"UV_PROJECT_ENVIRONMENT": str(shared)})
        original = dict(env)
        resolved = project.normalized_uv_run_env(env)
    selected_tools = tools if rule is NameRule.EXACT else alias_tools
    assert isinstance(resolved, ProcessEnvironment) and resolved.rule is rule
    assert Path(resolved["MOLT_TARGET_ROOT"]) == selected_tools
    assert (
        dx.canonical_toolchain_root(repo, env, require_exists=False) == selected_tools
    )
    assert resolved["MOLT_EXT_ROOT"] == str(outputs)
    if producer in {"project", "project_dx", "uv"}:
        assert ("pythonhome" in resolved) is (rule is NameRule.EXACT)
    if rule is NameRule.WINDOWS and producer not in {"roots", "uv"}:
        assert resolved["UV_PROJECT_ENVIRONMENT"] == str(
            tmp_path / "python environment"
        )
    assert dict(env) == original
    assert not tools.exists() and not alias_tools.exists() and not outputs.exists()


def test_uv_project_env_is_stable_across_sessions(tmp_path: Path) -> None:
    # The path getter returns the one shared environment whatever the
    # session, and never syncs: no uv runs after the environment exists.
    from tests.uv_environment_test_support import fake_uv_environ, uv_calls

    shared = shared_environment(tmp_path, tmp_path / "repo", tmp_path / "artifacts")
    environ, log = fake_uv_environ(tmp_path / "getter")
    ctx = RunContext(tmp_path / "repo", session_prefix="proof")
    base = {**environ, "MOLT_EXT_ROOT": str(tmp_path / "artifacts")}
    env_a = ctx.uv_project_env_dir({**base, "MOLT_SESSION_ID": "sess-aaa-111"})
    env_b = ctx.uv_project_env_dir({**base, "MOLT_SESSION_ID": "sess-bbb-222"})
    assert env_a == env_b == shared
    assert uv_calls(log) == []


def test_uv_project_env_explicit_override_is_honored(tmp_path: Path) -> None:
    ctx = RunContext(tmp_path, session_prefix="proof")
    explicit = tmp_path / "explicit-venv"
    env = ctx.uv_project_env_dir(
        {"MOLT_EXT_ROOT": str(tmp_path), "UV_PROJECT_ENVIRONMENT": str(explicit)}
    )
    assert env == explicit.resolve()


@pytest.mark.parametrize("name", ["OneDrive", "OneDrive - Example Org"])
def test_run_context_preserves_explicit_named_roots(tmp_path, name):
    repo = tmp_path / name / "repo"
    repo.mkdir(parents=True)
    output = tmp_path / name / "output"
    toolchain = tmp_path / name / "tools"
    env = RunContext(repo).canonical_env(
        {
            "MOLT_EXT_ROOT": str(output),
            "MOLT_TARGET_ROOT": str(toolchain),
            "MOLT_REQUIRE_EXTERNAL_ARTIFACTS": "1",
        },
        create_dirs=False,
    )
    assert env["MOLT_EXT_ROOT"] == str(output.resolve())
    assert env["MOLT_TARGET_ROOT"] == str(toolchain.resolve())


def test_render_env_spells_hyphenated_names_per_shell() -> None:
    env = {
        "CC_wasm32-wasip1": "/sdk/clang",
        "CC_wasm32_wasip1": "/sdk/clang",
        "MOLT_EXT_ROOT": "/root",
    }
    keys = tuple(env)

    posix = dx.render_env(env, keys, "posix")
    assert "CC_wasm32-wasip1" not in posix  # not a POSIX shell name
    assert "export CC_wasm32_wasip1=" in posix
    assert "export MOLT_EXT_ROOT=" in posix

    powershell = dx.render_env(env, keys, "powershell")
    assert "${env:CC_wasm32-wasip1} = " in powershell
    assert "$env:MOLT_EXT_ROOT = " in powershell

    with pytest.raises(dx.DxConfigError, match="no underscore spelling"):
        dx.render_env({"ORPHAN-NAME": "x"}, ("ORPHAN-NAME",), "posix")


def _git(repo: Path, *args: str) -> str:
    # Git fixture setup has its own artifact custody even when the test clears
    # the session roots to observe an unconfigured developer host.
    artifacts = repo.parent / "git-command-artifacts"
    artifacts.mkdir(exist_ok=True)
    completed = run_guarded_test_process(
        ["git", "-C", str(repo), *args],
        env={
            **os.environ,
            "MOLT_EXT_ROOT": str(artifacts),
            "CARGO_TARGET_DIR": str(artifacts / "target"),
            "MOLT_DIFF_CARGO_TARGET_DIR": str(artifacts / "target"),
            "MOLT_BUILD_STATE_DIR": str(artifacts / "build-control"),
            "MOLT_CACHE": str(artifacts / ".molt_cache"),
            "UV_CACHE_DIR": str(artifacts / ".uv-cache"),
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_AUTHOR_NAME": "t",
            "GIT_AUTHOR_EMAIL": "t@example.invalid",
            "GIT_COMMITTER_NAME": "t",
            "GIT_COMMITTER_EMAIL": "t@example.invalid",
        },
        timeout=60,
    )
    assert completed.returncode == 0, completed.stderr
    return completed.stdout.strip()


@pytest.mark.parametrize("layout", ["branch", "packed", "detached", "worktree"])
def test_checkout_head_is_read_from_git_files_without_git_on_path(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, layout: str
) -> None:
    if shutil.which("git") is None:
        pytest.skip("git is required to build the oracle repository")
    repo = tmp_path / "repo"
    repo.mkdir()
    _git(repo, "init", "-q", "-b", "main")
    (repo / "a.txt").write_text("a\n", encoding="utf-8")
    _git(repo, "add", "a.txt")
    _git(repo, "commit", "-q", "-m", "a")
    checkout = repo
    if layout == "packed":
        _git(repo, "pack-refs", "--all")
        assert not (repo / ".git" / "refs" / "heads" / "main").exists()
    elif layout == "detached":
        _git(repo, "checkout", "-q", "--detach")
    elif layout == "worktree":
        checkout = tmp_path / "linked"
        _git(repo, "worktree", "add", "-q", "-b", "lane", str(checkout))
        (checkout / "b.txt").write_text("b\n", encoding="utf-8")
        _git(checkout, "add", "b.txt")
        _git(checkout, "commit", "-q", "-m", "b")
    oracle = _git(checkout, "rev-parse", "HEAD")
    # Reading HEAD must not depend on a git executable.
    monkeypatch.setenv("PATH", str(tmp_path / "empty"))
    assert dx.git_checkout_head(checkout) == oracle


@pytest.mark.parametrize("placement", ["durable", "scratch", "explicit", "hosted"])
def test_nested_checkout_root_selection_preserves_execution_overrides(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, placement: str
) -> None:
    primary = tmp_path / "family" / "molt-src"
    primary.mkdir(parents=True)
    _git(primary, "init", "-q", "-b", "main")
    (primary / "tracked").write_text("source\n", encoding="utf-8")
    _git(primary, "add", "tracked")
    _git(primary, "commit", "-q", "-m", "source")
    source = primary / ".claude" / "worktrees" / "agent"
    _git(primary, "worktree", "add", "-q", "--detach", str(source))
    monkeypatch.setattr(
        dx,
        "_host_scratch_roots",
        lambda: (tmp_path if placement == "scratch" else tmp_path / "host-temp",),
    )
    selected = {"PATH": os.environ.get("PATH", "")}
    expected = primary.parent
    if placement == "scratch":
        expected = source
    elif placement == "explicit":
        expected = tmp_path / "operator-artifacts"
        selected.update(
            MOLT_EXT_ROOT=str(expected),
            CARGO_TARGET_DIR=str(tmp_path / "caller-target"),
        )
    elif placement == "hosted":
        selected = _github_actions_custody_env(
            source, tmp_path / "runner-temp", sha=_git(source, "rev-parse", "HEAD")
        )
        expected = Path(selected[dx.GITHUB_ACTIONS_EPHEMERAL_ROOT_ENV])
    resolved = RunContext(source, prefer_external_artifacts=True).canonical_env(
        selected, create_dirs=False
    )
    assert Path(resolved["MOLT_EXT_ROOT"]) == expected
    if placement == "explicit":
        assert Path(resolved["CARGO_TARGET_DIR"]) == tmp_path / "caller-target"
    elif placement == "scratch":
        assert Path(resolved["CARGO_TARGET_DIR"]) == source / "target"
    else:
        assert Path(resolved["CARGO_TARGET_DIR"]).is_relative_to(expected)
    assert not Path(resolved["TMPDIR"]).is_relative_to(source)


def test_checkout_head_refuses_an_unreadable_layout(tmp_path: Path) -> None:
    (tmp_path / ".git").write_text("not a gitdir pointer\n", encoding="utf-8")
    assert dx.git_checkout_head(tmp_path) is None
    assert dx.git_checkout_head(tmp_path / "missing") is None
    with pytest.raises(dx.DxConfigError, match="malformed Git checkout metadata"):
        dx.canonical_molt_root(tmp_path)


@pytest.mark.parametrize("layout", ["bundle", "wheel", "damaged-bundle"])
def test_installed_toolchain_default_is_home_state_not_source(
    tmp_path, monkeypatch, layout
):
    from molt import source_root

    bundle = tmp_path / "readonly-install"
    source = bundle / "source"
    source.mkdir(parents=True)
    home = tmp_path / "mutable home"
    env = {"MOLT_HOME": str(home)}
    if layout == "bundle":
        (source / source_root.MANIFEST_NAME).write_text(
            "content admission is separate", encoding="utf-8"
        )
    elif layout == "damaged-bundle":
        env["MOLT_BUNDLE_ROOT"] = str(bundle)
    else:
        monkeypatch.setattr(source_root, "packaged_distribution_root", lambda: bundle)
    assert (
        dx.canonical_toolchain_root(source, env, require_exists=False)
        == home / "target-root"
    )
    assert not home.exists()
    assert not (source / "target-root").exists()
    assert dx.canonical_molt_root(source) == source


def test_installed_toolchain_default_reuses_shared_home_and_refuses_nested_state(
    tmp_path, monkeypatch
):
    from molt import default_paths, source_root

    bundle = tmp_path / "bundle"
    source = bundle / "source"
    source.mkdir(parents=True)
    (source / source_root.MANIFEST_NAME).write_text(
        "invalid manifest must not imply development", encoding="utf-8"
    )
    monkeypatch.setattr(
        default_paths, "_default_home_str", lambda _environ=None: str(tmp_path / "user")
    )
    env = {"XDG_CACHE_HOME": str(tmp_path / "user-cache")}
    expected = default_paths._default_molt_home(environ=env) / "target-root"
    assert dx.canonical_toolchain_root(source, env, require_exists=False) == expected
    for values in (
        {"MOLT_HOME": str(bundle)},
        {"MOLT_TARGET_ROOT": str(source / "tools")},
    ):
        with pytest.raises(dx.DxConfigError, match="outside the immutable bundle"):
            dx.canonical_toolchain_root(source, values, require_exists=False)
    assert not expected.exists()


def test_toolchain_selector_preserves_relative_paths_and_rejects_file_roots(tmp_path):
    project = tmp_path / "project"
    project.mkdir()
    selected = dx.canonical_toolchain_root(
        project,
        {"MOLT_TARGET_ROOT": "relative tools"},
        cwd=tmp_path,
        require_exists=False,
    )
    assert selected == tmp_path / "relative tools"
    selected.write_text("not a directory", encoding="utf-8")
    with pytest.raises(dx.DxConfigError, match="not a directory"):
        dx.canonical_toolchain_root(
            project, {"MOLT_TARGET_ROOT": str(selected)}, require_exists=False
        )


@pytest.mark.parametrize("selector", ["MOLT_TARGET_ROOT", "MOLT_HOME", "MOLT_CACHE"])
def test_installed_tool_state_expands_selected_child_home(
    tmp_path, monkeypatch, selector
):
    source = tmp_path / "bundle/source"
    source.mkdir(parents=True)
    (source / "release-compiler-source.json").write_text(
        "layout only", encoding="utf-8"
    )
    key = "USERPROFILE" if os.name == "nt" else "HOME"
    monkeypatch.setenv(key, str(tmp_path / "ambient"))
    child_home = tmp_path / "selected home"
    env = {key: str(child_home), selector: "~/state"}
    expected = child_home / "state"
    if selector == "MOLT_HOME":
        expected /= "target-root"
    elif selector == "MOLT_CACHE":
        expected /= "home/target-root"
    assert dx.canonical_toolchain_root(source, env, require_exists=False) == expected
    assert not child_home.exists()


def test_relative_known_bundle_uses_request_cwd_and_rejects_nested_tool_state(tmp_path):
    cwd = tmp_path / "caller"
    source = cwd / "bundle/source"
    source.mkdir(parents=True)
    env = {"MOLT_BUNDLE_ROOT": "bundle", "MOLT_HOME": "mutable"}
    assert (
        dx.canonical_toolchain_root(source, env, cwd=cwd, require_exists=False)
        == cwd / "mutable/target-root"
    )
    with pytest.raises(dx.DxConfigError, match="outside the immutable bundle"):
        dx.canonical_toolchain_root(
            source, {**env, "MOLT_HOME": "bundle/state"}, cwd=cwd, require_exists=False
        )


def test_managed_membership_preserves_aliases_but_admits_only_selected_state(tmp_path):
    real = tmp_path / "real" / "state"
    real.mkdir(parents=True)
    alias = tmp_path / "state-alias"
    try:
        alias.symlink_to(real, target_is_directory=True)
    except OSError:
        pytest.skip("directory symlink unavailable")
    member = real / "toolchains/bin/tool"
    env = {"MOLT_TARGET_ROOT": str(alias)}
    assert dx.selected_toolchain_contains(tmp_path, member, env)
    assert not dx.selected_toolchain_contains(tmp_path, tmp_path / "external/tool", env)
    # Admission resolves the selected alias to the one physical state root.
    assert dx.canonical_toolchain_root(tmp_path, env, require_exists=False) == (
        real.resolve()
    )


@pytest.mark.parametrize("rule", list(NameRule))
def test_tool_state_and_bundle_keys_use_captured_host_environment_semantics(
    tmp_path, rule
):
    source = tmp_path / "bundle/source"
    source.mkdir(parents=True)
    env = ProcessEnvironment(
        {
            "molt_bundle_root": str(source.parent),
            "molt_target_root": str(tmp_path / "selected"),
            "MOLT_HOME": str(tmp_path / "home"),
        },
        rule=rule,
    )
    windows = rule is NameRule.WINDOWS
    actual = dx.canonical_toolchain_root(source, env, require_exists=False)
    assert actual == (tmp_path / "selected" if windows else source / "target-root")
    env = env.without(("molt_target_root",))
    assert dx.canonical_toolchain_root(source, env, require_exists=False) == (
        tmp_path / "home/target-root" if windows else source / "target-root"
    )
    # Full child environments preserve the first spelling and last value;
    # declaration/receipt ambiguity checks belong to their admission authority.
    roots = ProcessEnvironment(
        {
            **env,
            "MOLT_TARGET_ROOT": str(tmp_path / "first"),
            "molt_target_root": str(tmp_path / "second"),
        },
        rule=rule,
    )
    assert dx.canonical_toolchain_root(source, roots, require_exists=False) == (
        tmp_path / ("second" if windows else "first")
    )
    other_bundle = env.updated({"MOLT_BUNDLE_ROOT": str(tmp_path / "different")})
    assert dx.canonical_toolchain_root(source, other_bundle, require_exists=False) == (
        source / "target-root"
    )


@pytest.mark.parametrize("session", [None, "same-pinned-session"])
def test_sibling_checkouts_reuse_only_their_own_cargo_intermediates(
    tmp_path, session, short_cargo_cache
):
    artifact = short_cargo_cache.parent / "artifacts"
    first, second = tmp_path / "a", tmp_path / "b"
    # Each checkout is its own custody root, which must exist.
    first.mkdir()
    second.mkdir()
    caller = {"MOLT_EXT_ROOT": str(artifact), "MOLT_PREFER_EXTERNAL_ARTIFACTS": "1"}
    if session:
        caller["MOLT_SESSION_ID"] = session
    a = RunContext(first).canonical_env(caller, create_dirs=False)
    b = RunContext(second).canonical_env(caller, create_dirs=False)
    again = RunContext(first, session_prefix="another-process").canonical_env(
        caller, create_dirs=False
    )
    assert a["CARGO_TARGET_DIR"] != b["CARGO_TARGET_DIR"]
    assert a["CARGO_TARGET_DIR"] == again["CARGO_TARGET_DIR"]
    assert a["MOLT_DIFF_CARGO_TARGET_DIR"] == a["CARGO_TARGET_DIR"]
    assert a["MOLT_CACHE"] == b["MOLT_CACHE"]
    assert dx.storage_path(first, "kache", caller) == dx.storage_path(
        second, "kache", caller
    )
    assert dx.project_cargo_target_dir(first, caller) == Path(a["CARGO_TARGET_DIR"])
    assert dx.project_cargo_target_dir(second, caller) == Path(b["CARGO_TARGET_DIR"])


@pytest.mark.slow
def test_workspace_targets_execute_own_cargo_sources(tmp_path):
    """HF-45: identical package names and old mtimes must not select a sibling."""
    import time

    cargo = shutil.which("cargo")
    if cargo is None:
        pytest.skip("real Cargo execution requires Cargo")
    artifact = tmp_path / "artifacts"
    roots = {name: tmp_path / name for name in ("a", "b")}
    environments = {}
    for name, value in (("a", "11"), ("b", "22")):
        root = roots[name]
        (root / "src").mkdir(parents=True)
        (root / "Cargo.toml").write_text(
            '[package]\nname="workspace-target-oracle"\nversion="0.1.0"\nedition="2021"\n[workspace]\n',
            encoding="utf-8",
        )
        source = root / "src/main.rs"
        source.write_text(f'fn main() {{ println!("{value}"); }}\n', encoding="utf-8")
        os.utime(source, (1_600_000_000, 1_600_000_000))
        caller = {
            key: value
            for key, value in os.environ.items()
            if key not in CANONICAL_RUN_ENV_KEYS
            and not key.startswith("CARGO_")
            and key not in {"RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER"}
        }
        caller.update(
            MOLT_EXT_ROOT=str(artifact),
            CARGO_INCREMENTAL="0",
            CARGO_LOG="cargo::core::compiler::fingerprint=info",
            MOLT_RUST_COMPILER_CACHE="off",
            # Two registry-free workspace fixtures own this measured budget.
            MOLT_DISK_GUARD_HIGH_WATER_GB="1",
        )
        # Launch as consumers do: the linker needs the context's TMP to exist
        # (MSVC link.exe writes its response file there).
        environments[name] = RunContext(root).canonical_env(caller, create_dirs=True)

    def build_and_run(name, expected, *, fresh):
        env = environments[name]
        cold_timeout = resolve_test_process_timeout(
            "MOLT_PYTEST", GuardedProcessRole.BUILD, env
        )
        built = run_guarded_test_process(
            [cargo, "build", "--offline", "--message-format=json"],
            cwd=roots[name],
            env=env,
            timeout=cold_timeout,
        )
        assert built.returncode == 0, built.stderr
        records = [json.loads(line) for line in built.stdout.splitlines()]
        binary = next(
            row
            for row in records
            if row.get("reason") == "compiler-artifact" and row.get("executable")
        )
        assert binary["fresh"] is fresh, (
            f"Cargo freshness: expected {fresh!r}, observed {binary['fresh']!r}\n"
            f"workspace={roots[name]}, target_dir={env['CARGO_TARGET_DIR']!r}\n"
            f"Cargo stdout:\n{built.stdout}\nCargo stderr:\n{built.stderr}"
        )
        ran = run_guarded_test_process(
            [binary["executable"]],
            cwd=roots[name],
            env=env,
            # The preceding assertions establish this fixture's exact sequence:
            # fresh=False owns a new image; fresh=True already completed here.
            timeout=10 if fresh else cold_timeout,
        )
        assert (ran.returncode, ran.stdout, ran.stderr) == (0, expected + "\n", "")

    build_and_run("a", "11", fresh=False)
    build_and_run("b", "22", fresh=False)
    build_and_run("a", "11", fresh=True)
    build_and_run("b", "22", fresh=True)
    # A normal edit in the same workspace must invalidate Cargo's warm artifact.
    source = roots["a"] / "src/main.rs"
    source.write_text('fn main() { println!("33"); }\n', encoding="utf-8")
    # Timestamp resolution varies across filesystems; put the input after its build.
    changed = time.time() + 2
    os.utime(source, (changed, changed))
    build_and_run("a", "33", fresh=False)
    build_and_run("b", "22", fresh=True)


@pytest.mark.parametrize(
    "estimated", [0, 20 * 1024**3 - 1, 20 * 1024**3, OSError("capacity unavailable")]
)
def test_external_root_uses_native_capacity_at_its_own_budget(
    tmp_path, monkeypatch, estimated
):
    from molt import disk_capacity
    from types import SimpleNamespace

    repo = tmp_path / "repo"
    external = tmp_path / "external"
    repo.mkdir()
    external.mkdir()
    monkeypatch.setattr(disk_capacity, "sys", SimpleNamespace(platform="darwin"))
    monkeypatch.setattr(disk_capacity, "_default_measure_free_bytes", lambda path: 7)

    def native(path):
        if isinstance(estimated, Exception):
            raise estimated
        return estimated

    monkeypatch.setattr(disk_capacity, "_darwin_important_usage_bytes", native)
    selected = dx.select_external_artifact_root(
        repo,
        {"MOLT_EXTERNAL_ARTIFACT_ROOTS": str(external)},
        create_dirs=False,
        prefer_external=True,
    )
    assert selected == (external.resolve() if estimated == 20 * 1024**3 else None)


@pytest.mark.parametrize(
    "configured", ["invalid", "-1", "NaN", "inf", "-inf", "1e999", "8589934592"]
)
def test_external_capacity_setting_rejects_invalid_value_before_selection(
    tmp_path, monkeypatch, configured
):
    monkeypatch.setattr(
        dx,
        "_candidate_roots",
        lambda *args: pytest.fail("invalid budget reached candidate selection"),
    )
    with pytest.raises(dx.DxConfigError, match="invalid MOLT_EXTERNAL_MIN_FREE_GB"):
        dx.select_external_artifact_root(
            tmp_path,
            {"MOLT_EXTERNAL_MIN_FREE_GB": configured},
            create_dirs=False,
            prefer_external=True,
        )


@pytest.mark.parametrize(
    "configured, expected",
    [(None, 21474836480), ("  ", 21474836480), ("0", 0), ("0.0000000005", 1)],
)
def test_external_capacity_setting_preserves_default_zero_and_fractional_bytes(
    tmp_path, monkeypatch, configured, expected
):
    from molt.disk_capacity import DiskCapacityProbe

    repo = tmp_path / "repo"
    external = tmp_path / "external"
    repo.mkdir()
    external.mkdir()
    observed = []

    def probe(path, *, required_bytes):
        observed.append(required_bytes)
        return DiskCapacityProbe(path, path, expected, required_bytes)

    monkeypatch.setattr(dx, "probe_capacity", probe)
    env = {"MOLT_EXTERNAL_ARTIFACT_ROOTS": str(external)}
    if configured is not None:
        env["MOLT_EXTERNAL_MIN_FREE_GB"] = configured
    assert (
        dx.select_external_artifact_root(
            repo, env, create_dirs=False, prefer_external=True
        )
        == external.resolve()
    )
    assert observed == [expected]


@pytest.mark.parametrize("explicit", [False, True])
def test_capsule_selected_session_records_only_its_canonical_checkout_state(
    tmp_path, monkeypatch, explicit
):
    from molt import checkout_state

    _clear_run_context_env(monkeypatch)
    source = tmp_path / "source"
    source.mkdir()
    _git(source, "init", "-q", "-b", "main")
    ext = tmp_path / "artifacts"
    base = {
        "MOLT_EXT_ROOT": str(ext),
        "MOLT_SESSION_ID": "perf/shared",
        "MOLT_RUST_COMPILER_CACHE": "off",
    }
    selected = dx.cargo_target_dir_for_environment(ext, base, source_root=source)
    if explicit:
        base["CARGO_TARGET_DIR"] = str(selected)
    # Capsule creation projects the same authority without materializing state.
    capsule = development_artifact_env(source, base, create_dirs=False)
    assert Path(capsule["CARGO_TARGET_DIR"]) == selected
    assert not selected.exists()
    actual = RunContext(source).canonical_env(capsule, create_dirs=True)
    assert Path(actual["CARGO_TARGET_DIR"]) == selected
    assert not selected.exists()
    assert checkout_state.bound_checkout_owner(selected, ext) is None
    # Incremental retirement requires the session's bound owner immediately
    # after the guard closes, without another RunContext materialization.
    roots = checkout_state.checkout_state_command_roots(
        source, actual, ("cargo", "build"), cwd=source
    )
    with checkout_state.checkout_state_use(roots):
        assert not selected.exists()
        selected.mkdir(parents=True)
        (selected / "CACHEDIR.TAG").touch()
    assert checkout_state.bound_checkout_owner(selected, ext).path == source.resolve()
    assert (selected / checkout_state.LAST_USE_STAMP).is_file()
    RunContext(source).canonical_env(capsule, create_dirs=True)
    assert (
        checkout_state.bound_checkout_owner(selected.parent.parent, ext).path
        == source.resolve()
    )
    # The enclosing checkout target's use lives in its artifact record.
    from molt import artifact_index

    assert artifact_index.recorded_lease(selected.parent.parent, ext) == (
        source.resolve()
    )
    assert not (ext / "target" / ".disk_guard" / "registry.jsonl").exists(), (
        "managed sessions have no second TTL owner"
    )
    foreign = tmp_path / "caller-owned-output"
    RunContext(source).canonical_env(
        {**base, "CARGO_TARGET_DIR": str(foreign)}, create_dirs=True
    )
    assert not foreign.exists()


def test_scratch_writers_bind_the_root_before_allocating(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt.checkout_state import read_checkout_owner

    source = tmp_path / "source"
    source.mkdir()
    artifact = tmp_path / "artifact"
    environment = {"MOLT_EXT_ROOT": str(artifact)}
    for key in (
        "MOLT_DIFF_TMPDIR",
        "TMPDIR",
        "TMP",
        "TEMP",
        "MOLT_PROOF_SCRATCH_ROOT",
    ):
        monkeypatch.delenv(key, raising=False)
    monkeypatch.setenv("MOLT_EXT_ROOT", str(artifact))
    selected = dx.scratch_root(source, environment)
    assert not selected.exists()
    assert dx.proof_scratch_root(source, environment) == selected
    assert not selected.exists(), "a projection must remain read-only"
    assert dx.proof_scratch_root(source, environment, create=True) == selected
    owner = read_checkout_owner(selected)
    assert owner is not None and owner.kind == "scratch" and owner.path == source
    assert (selected / ".molt-last-use").is_file()


def test_developer_host_default_cache_uses_a_per_test_user_cache_base(
    tmp_path_factory: pytest.TempPathFactory,
    unbound_checkout_family: None,
) -> None:
    """Without MOLT_CACHE a developer host's Molt cache is the user cache base;
    the fixture gives each test its own, so no test writes the real home cache
    (HF-562)."""
    from molt.default_paths import _default_molt_cache

    cache = _default_molt_cache()
    assert cache.is_relative_to(tmp_path_factory.getbasetemp())
    assert not cache.is_relative_to(Path.home() / ".cache")


def test_a_build_outside_any_checkout_caches_under_the_compilers_family(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A build run from a scratch directory or a user project, with no
    MOLT_CACHE or MOLT_EXT_ROOT, uses the artifact root bound to the checkout
    the compiler runs from, never the user cache home (11 GB of compile cache
    had spilled onto a 94%-full internal disk, 2026-11-29). An unbound or
    installed compiler keeps the user cache home."""
    from molt import default_paths

    work = tmp_path / "work"
    work.mkdir()
    compiler = tmp_path / "compiler-checkout"
    family = tmp_path / "family-root"
    home = tmp_path / "home"
    if os.name == "nt":
        env = {"USERPROFILE": str(home)}
        user_cache = home / "AppData" / "Local" / "Molt"
    else:
        env = {"HOME": str(home)}
        user_cache = home / ".cache" / "molt"
    bindings: dict[Path, Path] = {}

    def configured(_env: object, *, relative_to: Path) -> Path | None:
        return bindings.get(relative_to)

    monkeypatch.setattr(dx, "configured_artifact_root", configured)
    monkeypatch.setattr(default_paths, "_compiler_checkout", lambda: (compiler,))

    def cache() -> Path:
        default_paths._default_user_state_cached.cache_clear()
        return default_paths.user_state_location(
            "compile-cache", environ=env, cwd=work
        ).path

    assert cache() == user_cache
    bindings[compiler] = family
    expected = family.joinpath(*default_paths.storage_rule("compile-cache").relative)
    assert cache() == expected
    monkeypatch.setattr(default_paths, "_compiler_checkout", lambda: ())
    assert cache() == user_cache


def test_matching_legacy_binding_upgrades_through_canonical_selection(
    bound_artifact_family,
):
    main, _, artifacts = bound_artifact_family
    record = dx.artifact_root_binding_path(main)
    record.unlink()
    legacy_path = record.with_name("artifact-root.json")
    metadata = artifacts.stat()
    legacy_path.write_text(
        json.dumps(
            {
                "schema": "molt.artifact-root-binding.v1",
                "root": str(artifacts),
                "device": metadata.st_dev,
                "inode": metadata.st_ino,
            }
        ),
        encoding="utf-8",
    )
    dx._ARTIFACT_BINDING_CACHE.clear()
    dx.provision_artifact_root_binding(main, {})
    assert dx.artifact_root_selection(main, {}).root == artifacts
    saved = json.loads(record.read_text(encoding="utf-8"))
    assert set(saved) == {"schema", "root", "identity"}
    assert saved["schema"] == "molt.artifact-root-binding.v2"
    # POSIX records the inode as hex; Windows records FILE_ID_INFO's 16 FileId
    # bytes, which CPython reads as a little-endian st_ino.
    file_id = saved["identity"]["file_id"]
    recorded = (
        int.from_bytes(bytes.fromhex(file_id), "little")
        if os.name == "nt"
        else int(file_id, 16)
    )
    assert recorded == metadata.st_ino


def test_renumbered_legacy_binding_refuses_with_explicit_bind_remedy(
    bound_artifact_family,
):
    main, _, artifacts = bound_artifact_family
    record = dx.artifact_root_binding_path(main)
    record.unlink()
    legacy_path = record.with_name("artifact-root.json")
    metadata = artifacts.stat()
    legacy = {
        "schema": "molt.artifact-root-binding.v1",
        "root": str(artifacts),
        "device": metadata.st_dev + 1,
        "inode": metadata.st_ino,
    }
    legacy_path.write_text(json.dumps(legacy), encoding="utf-8")
    dx._ARTIFACT_BINDING_CACHE.clear()
    with pytest.raises(
        dx.DxConfigError, match="identity-unverifiable.*artifact-root --bind"
    ):
        dx.provision_artifact_root_binding(main, {})
    assert json.loads(legacy_path.read_text(encoding="utf-8")) == legacy


def _renumber_stat_devices(monkeypatch):
    """Simulate one coherent new mount session, including held descriptors."""
    import stat

    def renumber(original):
        def query(*args, **kwargs):
            metadata = original(*args, **kwargs)
            fields = list(metadata)
            fields[stat.ST_DEV] += 1000
            extra = {
                name: getattr(metadata, name)
                for name in (
                    "st_atime_ns",
                    "st_mtime_ns",
                    "st_ctime_ns",
                    "st_birthtime",
                    "st_birthtime_ns",
                    "st_file_attributes",
                    "st_reparse_tag",
                    "st_rdev",
                )
                if hasattr(metadata, name)
            }
            # A block node's rdev names the device being renumbered, whereas
            # its dev names the filesystem containing /dev. Keep both sides
            # of the filesystem-device -> UUID-node relation coherent.
            if stat.S_ISBLK(metadata.st_mode):
                extra["st_rdev"] += 1000
            return os.stat_result(fields, extra)

        return query

    for name in ("stat", "lstat", "fstat"):
        monkeypatch.setattr(os, name, renumber(getattr(os, name)))


def _replay_artifact_root_stat(monkeypatch, artifacts):
    """Substitute the reboot's stat source; volume queries keep their real authority."""
    import stat
    from molt import durable_file_identity as durable

    actual = artifacts.stat()
    actual_stat = os.stat
    live = {"device": 16777240, "inode": 5983296}

    def replay(original):
        def query(*args, **kwargs):
            metadata = original(*args, **kwargs)
            if (metadata.st_dev, metadata.st_ino) != (actual.st_dev, actual.st_ino):
                return metadata
            fields = list(metadata)
            fields[stat.ST_DEV] = live["device"]
            fields[stat.ST_INO] = live["inode"]
            extra = {
                name: getattr(metadata, name)
                for name in (
                    "st_atime_ns",
                    "st_mtime_ns",
                    "st_ctime_ns",
                    "st_birthtime",
                    "st_birthtime_ns",
                    "st_file_attributes",
                    "st_reparse_tag",
                )
                if hasattr(metadata, name)
            }
            return os.stat_result(fields, extra)

        return query

    for name in ("stat", "lstat", "fstat"):
        monkeypatch.setattr(os, name, replay(getattr(os, name)))
    if sys.platform == "darwin":
        native_leaf = durable._apple_leaf

        def replay_leaf(fd, leaf):
            captured = native_leaf(fd, leaf)
            metadata = actual_stat(leaf, dir_fd=fd, follow_symlinks=False)
            if (metadata.st_dev, metadata.st_ino) == (actual.st_dev, actual.st_ino):
                return durable._AppleLeaf(captured.device, live["inode"])
            return captured

        monkeypatch.setattr(durable, "_apple_leaf", replay_leaf)
    if sys.platform.startswith("linux"):
        # Replaying the stat device allocation must retain the UUID mapping of
        # this real test filesystem. The mount itself has not been substituted.
        real_volume = durable._linux_volume
        monkeypatch.setattr(
            durable,
            "_linux_volume",
            lambda device: real_volume(
                actual.st_dev if device == live["device"] else device
            ),
        )
    return live


def test_durable_binding_survives_new_device_number(bound_artifact_family, monkeypatch):
    main, lane, artifacts = bound_artifact_family
    live = _replay_artifact_root_stat(monkeypatch, artifacts)
    # Publish the original durable binding before replaying the reboot.
    record = dx.set_artifact_root_binding(main, artifacts, {})
    before = artifacts.stat()
    assert (before.st_dev, before.st_ino) == (16777240, 5983296)
    saved = record.read_bytes()
    live["device"] = 16777246
    dx._ARTIFACT_BINDING_CACHE.clear()
    after = artifacts.stat()
    assert (after.st_dev, after.st_ino) == (16777246, 5983296)
    assert dx.artifact_root_selection(lane, {}).root == artifacts
    assert RunContext(lane).canonical_env({}, create_dirs=False)[
        "MOLT_EXT_ROOT"
    ] == str(artifacts)
    assert record.read_bytes() == saved
    # Execute a real guarded child with the environment projected from the
    # replayed binding; neither the user nor the guard repairs its record.
    selected = RunContext(lane).canonical_env({}, create_dirs=True)
    completed = run_guarded_test_process(
        [sys.executable, "-B", "-c", "print('reboot replay')"],
        cwd=lane,
        env={**os.environ, **selected},
        timeout=60,
    )
    assert completed.returncode == 0, completed.stderr
    assert completed.stdout.strip() == "reboot replay"
    assert record.read_bytes() == saved


def test_durable_binding_refuses_same_inode_on_another_volume(
    bound_artifact_family, monkeypatch
):
    from molt import durable_file_identity as durable

    main, _, artifacts = bound_artifact_family
    _replay_artifact_root_stat(monkeypatch, artifacts)
    record = dx.set_artifact_root_binding(main, artifacts, {})
    saved = record.read_bytes()
    bound = dx._load_artifact_root_binding(record)
    assert isinstance(bound, dx._ArtifactRootBinding)
    original = dx.file_identity

    def replaced_volume(path, *, expected=None):
        identity = original(path, expected=expected)
        if path != artifacts:
            return identity
        return durable.DurableFileIdentity(
            identity.kind,
            ("0" if identity.volume[0] != "0" else "1") + identity.volume[1:],
            identity.file_id,
        )

    # Same live stat pair, path and file ID, with a substituted volume authority.
    monkeypatch.setattr(dx, "file_identity", replaced_volume)
    assert (artifacts.stat().st_dev, artifacts.stat().st_ino) == (16777240, 5983296)
    dx._ARTIFACT_BINDING_CACHE.clear()
    with pytest.raises(
        dx.DxConfigError, match="identity changed.*artifact-root --bind"
    ):
        dx.artifact_root_selection(main, {})
    assert record.read_bytes() == saved


def test_artifact_binding_refused_state_cannot_be_revived():
    with pytest.raises(
        dx.DxConfigError, match="illegal artifact-root binding transition"
    ):
        dx.apply_artifact_binding_event(
            dx.ArtifactBindingState.REFUSED,
            dx.ArtifactBindingEvent.IDENTITY_MATCHES,
        )


@pytest.mark.parametrize("replacement", ["directory", "volume", "unmounted"])
def test_durable_binding_refuses_replacement_or_unmount(
    bound_artifact_family, monkeypatch, replacement
):
    from molt import durable_file_identity as durable

    main, _, artifacts = bound_artifact_family
    if replacement == "volume":
        if sys.platform == "darwin":
            native_volume = durable._apple_volume
            monkeypatch.setattr(
                durable,
                "_apple_volume",
                lambda fd: durable._AppleVolume(native_volume(fd).device, "f" * 32),
            )
        elif sys.platform.startswith("linux"):
            monkeypatch.setattr(
                durable, "_linux_volume", lambda device: "another-filesystem"
            )
        else:
            real = durable._windows_identity
            monkeypatch.setattr(
                durable,
                "_windows_identity",
                lambda fd: durable.DurableFileIdentity(
                    durable.VolumeKind.WINDOWS_SERIAL, "f" * 16, real(fd).file_id
                ),
            )
    else:
        artifacts.rename(artifacts.with_name("original-artifacts"))
        if replacement == "directory":
            artifacts.mkdir()
    dx._ARTIFACT_BINDING_CACHE.clear()
    with pytest.raises(dx.DxConfigError, match="artifact-root --bind"):
        dx.artifact_root_selection(main, {})


def test_linux_volume_uuid_uses_block_device_number_and_refuses_ambiguity(
    tmp_path, monkeypatch
):
    import stat
    from molt import durable_file_identity as durable

    by_uuid = tmp_path / "by-uuid"
    by_uuid.mkdir()
    (by_uuid / "ABCD-1234").touch()
    (by_uuid / "unrelated").touch()
    devices = {"ABCD-1234": 91, "unrelated": 92}
    original = os.stat
    native_stat_result = os.stat_result

    class LinuxStat:
        # Windows' native stat_result has no st_rdev. Model the Linux boundary
        # explicitly while retaining CPython's tuple layout and other fields.
        def __init__(self, fields, extra):
            self._stat = native_stat_result(fields, extra)
            self.__dict__.update(extra)

        def __iter__(self):
            return iter(self._stat)

        def __getattr__(self, name):
            return getattr(self._stat, name)

    def query(path, *args, **kwargs):
        if isinstance(path, (str, os.PathLike)) and Path(path).parent == by_uuid:
            return os.stat_result(
                (stat.S_IFBLK, 42, 55, 1, 0, 0, 0, 1, 2, 3),
                {
                    "st_rdev": devices[Path(path).name],
                    "st_atime_ns": 1_000_000_001,
                    "st_mtime_ns": 2_000_000_002,
                    "st_ctime_ns": 3_000_000_003,
                },
            )
        return original(path, *args, **kwargs)

    # Keep the synthetic block-device namespace local to this test module;
    # the shared renumber helper then wraps that same private OS boundary.
    install_module_view(
        monkeypatch,
        "os",
        os,
        sys.modules[__name__],
        stat=query,
        stat_result=LinuxStat,
    )
    monkeypatch.setattr(Path, "stat", lambda path, *a, **kw: os.stat(path, *a, **kw))
    assert durable._linux_volume(91, by_uuid) == "ABCD-1234"
    with pytest.raises(durable.IdentityUnavailable, match="absent.*udev"):
        durable._linux_volume(55, by_uuid)

    before = (by_uuid / "ABCD-1234").stat()
    ordinary = tmp_path.stat()
    _renumber_stat_devices(monkeypatch)
    after = (by_uuid / "ABCD-1234").stat()
    assert after.st_dev == before.st_dev + 1000
    assert after.st_rdev == before.st_rdev + 1000
    assert (after.st_ino, after.st_mode) == (before.st_ino, before.st_mode)
    assert (after.st_atime_ns, after.st_mtime_ns, after.st_ctime_ns) == (
        before.st_atime_ns,
        before.st_mtime_ns,
        before.st_ctime_ns,
    )
    assert getattr(tmp_path.stat(), "st_rdev", None) == getattr(
        ordinary, "st_rdev", None
    )
    assert durable._linux_volume(1091, by_uuid) == "ABCD-1234"
    with pytest.raises(durable.IdentityUnavailable, match="absent.*udev"):
        durable._linux_volume(91, by_uuid)
    devices["alias"] = 91
    (by_uuid / "alias").touch()
    with pytest.raises(durable.IdentityUnavailable, match="ambiguous.*udev"):
        durable._linux_volume(1091, by_uuid)


def test_windows_file_id_info_preserves_high_file_id_bits():
    from molt import durable_file_identity as durable

    payload = struct.pack("<Q", 0xFEDCBA9876543210) + bytes.fromhex(
        "102030405060708090a0b0c0d0e0f001"
    )
    identity = durable._windows_file_id_info(payload)
    assert identity.payload() == {
        "kind": "windows-serial",
        "volume": "fedcba9876543210",
        "file_id": "102030405060708090a0b0c0d0e0f001",
    }
    for malformed in (payload[:16], payload + b"x", payload[:8] + b"\0" * 16):
        with pytest.raises(durable.IdentityUnavailable):
            durable._windows_file_id_info(malformed)


@pytest.mark.parametrize("filesystem_type", [0x01021994, 0x858458F6])
def test_linux_volatile_identity_expires_with_the_kernel_boot(
    monkeypatch, filesystem_type
):
    from types import SimpleNamespace
    from molt import durable_file_identity as durable

    install_module_view(monkeypatch, "sys", sys, durable, platform="linux")
    monkeypatch.setattr(durable, "_linux_filesystem_type", lambda fd: filesystem_type)
    mount = 101
    monkeypatch.setattr(durable, "_linux_unique_mount_id", lambda fd: mount)
    boot = "12345678-1234-4567-8123-123456789abc"
    original = Path.read_text
    monkeypatch.setattr(
        Path,
        "read_text",
        lambda path, **kw: (
            boot
            if path.as_posix() == "/proc/sys/kernel/random/boot_id"
            else original(path, **kw)
        ),
    )
    monkeypatch.setattr(
        durable,
        "_linux_volume",
        lambda device: pytest.fail("volatile content must use its boot authority"),
    )
    metadata = SimpleNamespace(st_dev=91, st_ino=17)
    first = durable.identity_from_fd(-1, metadata=metadata)
    assert first.payload() == {
        "kind": "boot-scoped",
        "volume": "12345678123445678123123456789abc.mnt-0000000000000065",
        "file_id": "00000000000000000000000000000011",
    }
    assert durable.DurableFileIdentity.from_payload(first.payload()) == first
    assert durable.identity_from_fd(-1, metadata=metadata) == first
    # Same boot, device and inode; a replacement mount has a unique ID.
    mount = 102
    assert durable.identity_from_fd(-1, metadata=metadata) != first
    boot = "87654321-1234-4567-8123-123456789abc"
    assert durable.identity_from_fd(-1, metadata=metadata) != first
    boot = "bad-boot-id"
    with pytest.raises(durable.IdentityUnavailable, match="boot ID is invalid"):
        durable.identity_from_fd(-1, metadata=metadata)


def test_linux_persistent_filesystem_cannot_use_boot_identity(tmp_path, monkeypatch):
    from types import SimpleNamespace
    from molt import durable_file_identity as durable

    install_module_view(monkeypatch, "sys", sys, durable, platform="linux")
    monkeypatch.setattr(durable, "_linux_filesystem_type", lambda fd: 0xEF53)
    query = durable._linux_volume
    monkeypatch.setattr(
        durable, "_linux_volume", lambda device: query(device, tmp_path / "absent")
    )
    monkeypatch.setattr(
        durable,
        "_linux_boot_volume",
        lambda device: pytest.fail("unidentified persistent content must refuse"),
    )
    with pytest.raises(
        durable.IdentityUnavailable,
        match="provide a unique filesystem UUID mapping.*udev.*host prerequisite",
    ):
        durable.identity_from_fd(-1, metadata=SimpleNamespace(st_dev=91, st_ino=17))


@pytest.mark.parametrize(
    "returned_mask,mount,expected",
    [
        (0x4000, 0xFEDCBA9876543210, 0xFEDCBA9876543210),
        (0x1000, 100, None),
        (0, 0, None),
    ],
)
def test_statx_unique_mount_uses_the_linux_68_abi(
    monkeypatch, returned_mask, mount, expected
):
    import ctypes
    from types import SimpleNamespace
    from molt import durable_file_identity as durable

    seen = []

    class Query:
        def __call__(self, fd, path, flags, requested, output):
            seen.append((fd, path, flags, requested))
            # Independent UAPI byte offsets, not the implementation's fields.
            raw = bytearray(256)
            struct.pack_into("=I", raw, 0, returned_mask)
            struct.pack_into("=Q", raw, 0x90, mount)
            ctypes.memmove(output, bytes(raw), len(raw))
            return 0

    install_module_view(
        monkeypatch,
        "ctypes",
        ctypes,
        durable,
        CDLL=lambda *a, **kw: SimpleNamespace(statx=Query()),
    )
    if expected is None:
        with pytest.raises(durable.UniqueMountIdentityUnavailable) as error:
            durable._linux_unique_mount_id(42)
        assert error.value.reason == "unique-mount-id-unavailable"
        assert error.value.remedy == "MOLT_SCRATCH_STORAGE=disk"
    else:
        assert durable._linux_unique_mount_id(42) == expected
    assert seen == [(42, b"", 0x1000, 0x4000)]


def test_statx_missing_from_libc_has_the_disk_remedy(monkeypatch):
    import ctypes
    from types import SimpleNamespace
    from molt import durable_file_identity as durable

    install_module_view(
        monkeypatch, "ctypes", ctypes, durable, CDLL=lambda *a, **kw: SimpleNamespace()
    )
    with pytest.raises(
        durable.UniqueMountIdentityUnavailable, match="MOLT_SCRATCH_STORAGE=disk"
    ):
        durable._linux_unique_mount_id(42)


@pytest.mark.skipif(sys.platform != "darwin", reason="native macOS parent capture")
def test_apple_identity_ancestor_aba_never_combines_two_volumes(tmp_path, monkeypatch):
    """Replay c4-apple-ancestor-aba.json with both native volume authorities."""
    import tempfile
    from molt import durable_file_identity as durable

    parent = tmp_path / "original-parent"
    parent.mkdir()
    subject = parent / "leaf"
    subject.write_bytes(b"original volume")
    parked = parent.with_name("held-original-parent")
    with tempfile.TemporaryDirectory(
        prefix="molt-identity-aba-", dir="/private/tmp"
    ) as name:
        foreign = Path(name) / "foreign-parent"
        foreign.mkdir()
        foreign_subject = foreign / subject.name
        foreign_subject.write_bytes(b"foreign volume")
        before = durable.file_identity(subject)
        other = durable.file_identity(foreign_subject)
        if before.volume == other.volume:
            pytest.skip("native ancestor ABA requires two distinct volume UUIDs")
        expected = subject.lstat()
        native_volume = durable._apple_volume
        observed = []

        def swap_ancestor(fd):
            assert isinstance(fd, int), "capture must query the held parent descriptor"
            parent.rename(parked)
            try:
                parent.symlink_to(foreign, target_is_directory=True)
                assert subject.read_bytes() == b"foreign volume"
                # The path now addresses B, while fd retains A's real vnode.
                captured = native_volume(fd)
                observed.append(captured.uuid)
                return captured
            finally:
                if parent.is_symlink():
                    parent.unlink()
                parked.rename(parent)

        monkeypatch.setattr(durable, "_apple_volume", swap_ancestor)
        try:
            captured = durable.file_identity(subject, expected=expected)
        except durable.ParentCaptureUnavailable as refused:
            assert refused.remedy and refused.reason in durable.ParentCaptureReason
        else:
            assert captured == before
            assert captured != durable.DurableFileIdentity(
                before.kind, other.volume, before.file_id
            ), "a foreign UUID must never be joined to the original inode"
        assert observed and all(volume == before.volume for volume in observed)
        assert subject.read_bytes() == b"original volume"
        assert foreign_subject.read_bytes() == b"foreign volume"
        assert not parent.is_symlink() and not parked.exists()


@pytest.mark.skipif(sys.platform != "darwin", reason="native macOS parent capture")
@pytest.mark.parametrize("kind", ["file", "directory"])
def test_apple_identity_mode_zero_leaf_needs_no_leaf_open(tmp_path, monkeypatch, kind):
    from molt import durable_file_identity as durable

    parent = tmp_path / "searchable-parent"
    parent.mkdir()
    subject = parent / "mode-zero-leaf"
    if kind == "file":
        subject.write_bytes(b"metadata only")
    else:
        subject.mkdir()
    before = durable.file_identity(subject)
    native_open = os.open
    opened = []

    def open_parent(path, flags, *args, **kwargs):
        assert Path(path) == parent, "identity capture must not open the mode-zero leaf"
        opened.append(Path(path))
        return native_open(path, flags, *args, **kwargs)

    install_module_view(monkeypatch, "os", os, durable, open=open_parent)
    subject.chmod(0)
    try:
        assert durable.file_identity(subject) == before
    finally:
        subject.chmod(0o600 if kind == "file" else 0o700)
    assert opened


@pytest.mark.skipif(
    sys.platform != "darwin" or (os.name != "nt" and os.geteuid() == 0),
    reason="native macOS search permissions as an unprivileged user",
)
def test_apple_identity_unsearchable_parent_refuses_with_typed_remedy(tmp_path):
    from molt import durable_file_identity as durable

    parent = tmp_path / "unsearchable-parent"
    parent.mkdir()
    subject = parent / "leaf"
    subject.write_bytes(b"retained")
    parent.chmod(0)
    try:
        with pytest.raises(durable.ParentCaptureUnavailable) as caught:
            durable.file_identity(subject)
        assert caught.value.reason is durable.ParentCaptureReason.UNAVAILABLE
        assert "searchable parent" in caught.value.remedy
        assert str(subject) in str(caught.value)
    finally:
        parent.chmod(0o700)
    assert subject.read_bytes() == b"retained"


@pytest.mark.skipif(
    sys.platform != "darwin", reason="native macOS real device attributes"
)
def test_apple_identity_refuses_a_masked_cross_mount_leaf(tmp_path, monkeypatch):
    from molt import durable_file_identity as durable

    subject = tmp_path / "leaf"
    subject.write_bytes(b"retained")
    metadata = subject.lstat()
    # Ordinary metadata claims one device, as a virtual/firmlink view may do.
    assert metadata.st_dev == tmp_path.stat().st_dev
    native_leaf = durable._apple_leaf
    captured_devices = []

    def other_real_mount(fd, leaf):
        captured = native_leaf(fd, leaf)
        captured_devices.append(captured.device)
        return durable._AppleLeaf(captured.device ^ 0x80000000, captured.file_id)

    monkeypatch.setattr(durable, "_apple_leaf", other_real_mount)
    with pytest.raises(durable.ParentCaptureUnavailable) as caught:
        durable.file_identity(subject, expected=metadata)
    assert caught.value.reason is durable.ParentCaptureReason.CROSS_MOUNT
    assert "same volume as its parent" in caught.value.remedy
    assert captured_devices
    assert subject.read_bytes() == b"retained"


@pytest.mark.skipif(sys.platform != "darwin", reason="native macOS root capture")
def test_apple_identity_volume_root_uses_held_relative_dot(monkeypatch):
    from molt import durable_file_identity as durable

    root = Path("/")
    metadata = root.stat()
    native_leaf = durable._apple_leaf
    leaves = []

    def root_leaf(fd, leaf):
        leaves.append(leaf)
        return native_leaf(fd, leaf)

    monkeypatch.setattr(durable, "_apple_leaf", root_leaf)
    captured = durable.file_identity(root, expected=metadata)
    assert int(captured.file_id, 16) == metadata.st_ino
    assert leaves and all(leaf == "." for leaf in leaves)


def test_storage_admission_compares_windows_dos_and_verbatim_spellings(monkeypatch):
    """bat00, 2026-11-04: Windows cleanup removes long paths in the verbatim
    namespace (\\\\?\\C:\\...), and the claim that admits them is a DOS path;
    comparing spellings refused about 680 farm tests."""
    from molt import dx, path_custody

    tree = dx.StorageWriteClaim("scratch", Path("C:\\Molt\\tmp"))
    exact = dx.StorageWriteClaim("scratch", Path("C:\\Molt\\state.json"), exact=True)
    check = dx._StorageWriteCheck([tree, exact], (), "", False, [])
    spellings = {
        "\\\\?\\C:\\Molt\\tmp\\gs\\v2\\payload\\.molt-scratch-target.json": True,
        "c:\\molt\\TMP\\gs": True,  # Windows keys ignore case.
        "\\\\?\\C:\\Molt\\tmp": True,
        "\\\\?\\C:\\Molt\\state.json": True,
        "\\\\?\\C:\\Molt\\state.json\\child": False,  # exact: no descendants
        "\\\\?\\C:\\Molt\\tmpx\\file": False,  # a sibling sharing a prefix
        "\\\\?\\D:\\Molt\\tmp\\file": False,
    }
    # Apply Windows' host key (path_custody owns it) only around these pure
    # comparisons: the live storage audit guards this very test process.
    with monkeypatch.context() as patch:
        patch.setattr(
            dx,
            "resolved_host_path_key",
            lambda path: path_custody._windows_path_key(str(path)),
        )
        observed = {
            spelling: dx._storage_write_admitted(check, Path(spelling))
            for spelling in spellings
        }
    assert observed == spellings


def test_declared_proof_fixture_roots_are_explicit_storage_outputs(tmp_path):
    """bat00, 2026-11-04: the trunk worker declares proof fixture roots outside
    the artifact root, and the test storage authority refused 45 writes there."""
    from molt import dx
    from tests.conftest import declared_proof_fixture_roots

    metadata, cargo = tmp_path / "trunk-metadata", tmp_path / "trunk-cargo"
    assert declared_proof_fixture_roots({}) == ()
    assert declared_proof_fixture_roots({"MOLT_PROOF_TEST_METADATA_ROOT": ""}) == ()
    claims = declared_proof_fixture_roots(
        {
            "MOLT_PROOF_TEST_METADATA_ROOT": str(metadata),
            "MOLT_PROOF_TEST_CARGO_OUTPUT_ROOT": str(cargo),
            "UNRELATED": str(tmp_path / "other"),
        }
    )
    check = dx._StorageWriteCheck(list(claims), (), "", False, [])
    for path, admitted in (
        (metadata / "v2" / "0123" / "receipts", True),
        (cargo / "v2" / "0123" / "molt-proof-output", True),
        (tmp_path / "other" / "file", False),
        (tmp_path / "trunk-metadata-sibling", False),
    ):
        target = path.resolve(strict=False)
        assert dx._storage_write_admitted(check, target) is admitted, path


def test_reclaimer_resolves_a_bound_root_below_the_capacity_floor(
    bound_artifact_family, monkeypatch
):
    """tools/disk_guard.py --ensure-free refused to run on a full volume
    (2026-11-07: 20.98 GB free against a 21.47 GB floor), because it resolved
    the root through the build-time health check, capacity included. A
    reclaimer exists to restore that floor; it still requires the bound
    directory's identity, so a replaced or unmounted root is never reclaimed."""
    from molt import disk_capacity
    from tests.tools.test_disk_guard import _checkout_state
    from tools import disk_guard, molt_dev_retire

    main, lane, artifacts = bound_artifact_family
    states = _checkout_state(artifacts, lane)
    monkeypatch.delenv("MOLT_EXT_ROOT", raising=False)
    monkeypatch.setattr(molt_dev_retire, "_release_guest_caches", lambda *_: None)

    def capacity(path: Path) -> int:
        return (1 if path == artifacts else 64) * 1024**3

    monkeypatch.setattr(disk_capacity, "_default_measure_free_bytes", capacity)
    monkeypatch.setattr(disk_capacity, "_darwin_important_usage_bytes", capacity)
    with pytest.raises(dx.DxConfigError, match="unavailable or unhealthy"):
        dx.configured_artifact_root({}, relative_to=main)
    assert dx.reclaimable_artifact_root({}, relative_to=main) == artifacts
    monkeypatch.chdir(main)
    assert disk_guard.resolve_root(None, env={}) == artifacts
    # An explicit root needs no binding at all.
    assert disk_guard.resolve_root(str(artifacts), env={}) == artifacts
    finish = molt_dev_retire._prepare_checkout_state_retirement(lane)
    _git(main, "worktree", "remove", str(lane))
    finish()
    assert all(not path.exists() for path in states.values())

    replaced = artifacts.with_name("artifacts-old")
    artifacts.rename(replaced)
    artifacts.mkdir()
    with pytest.raises(dx.DxConfigError, match="identity changed"):
        dx.reclaimable_artifact_root({}, relative_to=main)
