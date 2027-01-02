from molt.compilation_target import admit_target
from molt.tool_releases import run_command
import base64
import dataclasses
import importlib
import json
import os
import platform
import shutil
import shlex
import socketserver
import subprocess
import sys
import threading
import tempfile
import time
import zipfile
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import pytest
from molt.cli import build_output_layout as cli_build_output_layout
from molt.cli import toolchain_validation

from tests.cli.process_guard import run_cli_test_process
from tests.wasm_runtime_heavy_witnesses import (
    materialize_syntax_error_payload,
    syntax_error_run_arguments,
)
from tests.process_guard_common import install_module_view
from tests.runtime_profile_fixtures import process_profile_payload
from molt.cli import compiler_target as cli_compiler_target
from tools.compat import image_route

DEFAULT_PATHS = importlib.import_module("molt.default_paths")
SETUP_READINESS = importlib.import_module("molt.cli.setup_readiness")


ROOT = Path(__file__).resolve().parents[2]


def _base_env() -> dict[str, str]:
    # The pytest session already entered its Molt roots and shared Cargo
    # target (RunContext.root_env, HF-114); nested CLI builds keep them, so
    # they reuse the warm runtime and stay inside CI custody.
    env = os.environ.copy()
    env["PYTHONPATH"] = str(ROOT / "src")
    return env


def _cli_timeout() -> float | None:
    raw = os.environ.get("MOLT_CLI_TEST_TIMEOUT")
    if not raw:
        return None
    try:
        timeout = float(raw)
    except ValueError as exc:
        raise RuntimeError(f"Invalid MOLT_CLI_TEST_TIMEOUT value: {raw}") from exc
    if timeout <= 0:
        raise RuntimeError("MOLT_CLI_TEST_TIMEOUT must be greater than zero.")
    return timeout


def _run_cli(args: list[str]) -> subprocess.CompletedProcess[str]:
    cmd = [sys.executable, "-m", "molt.cli", *args]
    return run_cli_test_process(
        cmd,
        cwd=ROOT,
        env=_base_env(),
        capture_output=True,
        text=True,
        timeout=_cli_timeout(),
    )


def _run_cli_with_timeout(
    args: list[str], timeout: float
) -> subprocess.CompletedProcess[str]:
    cmd = [sys.executable, "-m", "molt.cli", *args]
    return run_cli_test_process(
        cmd,
        cwd=ROOT,
        env=_base_env(),
        capture_output=True,
        text=True,
        timeout=timeout,
    )


def _write_trust_policy(tmp_path: Path, key_sha: str) -> Path:
    policy_path = tmp_path / "trust_policy.toml"
    policy_path.write_text(
        "\n".join(
            [
                "[cosign]",
                "keys = [",
                f'  "sha256:{key_sha}",',
                "]",
                "",
            ]
        ),
        encoding="utf-8",
    )
    return policy_path


def _write_pgo_profile(tmp_path: Path, entrypoint: str = "script.py") -> Path:
    profile_path = tmp_path / "molt_profile.json"
    payload = {
        "molt_profile_version": "0.1",
        "created_at_utc": "2026-02-03T00:00:00Z",
        "python_implementation": "CPython",
        "python_version": "3.12.0",
        "platform": {
            "os": platform.system().lower(),
            "arch": platform.machine().lower() or "unknown",
        },
        "run_metadata": {
            "entrypoint": entrypoint,
            "argv": [],
            "env_fingerprint": "sha256:deadbeef",
            "inputs_fingerprint": "sha256:deadbeef",
            "duration_ms": 1,
        },
        "modules": {},
        "symbols": {},
        "call_sites": [],
        "types": {},
        "containers": {},
        "hotspots": [{"symbol": "pyinit.__main__", "score": 1}],
        "events": [],
        "redactions": {},
    }
    profile_path.write_text(json.dumps(payload), encoding="utf-8")
    return profile_path


def _write_runtime_feedback(tmp_path: Path) -> Path:
    feedback_path = tmp_path / "molt_runtime_feedback.json"
    payload = process_profile_payload()
    feedback_path.write_text(json.dumps(payload), encoding="utf-8")
    return feedback_path


def _inject_signature_metadata(package_path: Path, key_sha: str) -> None:
    signature_meta: dict[str, object] = {}
    with zipfile.ZipFile(package_path) as zf:
        entries = {
            name: zf.read(name) for name in zf.namelist() if name != "signature.json"
        }
    manifest = json.loads(entries["manifest.json"].decode("utf-8"))
    checksum = manifest.get("checksum")
    artifact_name = None
    artifact_entries = [name for name in entries if name.startswith("artifact/")]
    if artifact_entries:
        artifact_name = artifact_entries[0].split("/", 1)[1]
    signature_meta = {
        "schema_version": 1,
        "artifact": {
            "path": artifact_name or "artifact.bin",
            "sha256": checksum or "",
        },
        "status": "signed",
        "signature": {"status": "signed", "algorithm": "sha256"},
        "signer": {
            "tool": {"name": "cosign"},
            "key": {"sha256": f"sha256:{key_sha}"},
        },
    }
    with tempfile.NamedTemporaryFile(
        prefix=package_path.stem,
        suffix=".moltpkg",
        dir=package_path.parent,
        delete=False,
    ) as tmp_handle:
        tmp_path = Path(tmp_handle.name)
    try:
        with zipfile.ZipFile(tmp_path, mode="w") as zf:
            for name, data in entries.items():
                zf.writestr(name, data)
            zf.writestr("signature.json", json.dumps(signature_meta))
        tmp_path.replace(package_path)
    finally:
        if tmp_path.exists():
            tmp_path.unlink(missing_ok=True)
    sidecar = package_path.with_name(package_path.stem + ".sig.json")
    sidecar.write_text(json.dumps(signature_meta), encoding="utf-8")


def _start_registry_server() -> tuple[socketserver.TCPServer, list[dict[str, object]]]:
    uploads: list[dict[str, object]] = []

    class RegistryHandler(BaseHTTPRequestHandler):
        def do_PUT(self) -> None:  # noqa: N802
            length = int(self.headers.get("Content-Length", "0"))
            body = self.rfile.read(length)
            uploads.append(
                {
                    "path": self.path,
                    "headers": dict(self.headers),
                    "body": body,
                }
            )
            self.send_response(200)
            self.end_headers()

        def log_message(self, format: str, *args: object) -> None:  # noqa: A003
            return

    server = socketserver.TCPServer(("127.0.0.1", 0), RegistryHandler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server, uploads


def _cross_target_triple() -> str | None:
    system = platform.system()
    arch = platform.machine().lower()
    arch_map = {
        "arm64": "aarch64",
        "aarch64": "aarch64",
        "x86_64": "x86_64",
        "amd64": "x86_64",
    }
    mapped = arch_map.get(arch)
    if mapped is None:
        return None
    if system == "Darwin":
        return f"{mapped}-apple-darwin"
    if system == "Linux":
        return f"{mapped}-unknown-linux-gnu"
    return None


@pytest.mark.parametrize(
    ("triple", "expected"),
    [
        ("x86_64-unknown-linux-gnu", "x86_64-linux-gnu"),
        ("aarch64-apple-darwin", "aarch64-macos"),
        ("armv7-unknown-linux-gnueabihf", "armv7-linux-gnueabihf"),
        ("x86_64-w64-mingw32", "x86_64-windows-gnu"),
        ("x86_64-pc-windows-msvc", "x86_64-windows-msvc"),
        ("wasm32-unknown-unknown", "wasm32-freestanding"),
        ("wasm32-wasi", "wasm32-wasi"),
        ("arm64-apple-ios-simulator", "aarch64-ios-simulator"),
    ],
)
def test_zig_target_query_mapping(triple: str, expected: str) -> None:
    assert cli_compiler_target._zig_target_query(triple) == expected


def test_resolve_output_path_directory(tmp_path: Path) -> None:
    default = tmp_path / "default.bin"
    out_dir = tmp_path / "out"
    out_dir.mkdir()
    resolved = cli_build_output_layout._resolve_output_path(
        "out",
        default,
        out_dir=None,
        project_root=tmp_path,
    )
    assert resolved == out_dir / default.name


def test_resolve_output_path_trailing_sep(tmp_path: Path) -> None:
    default = tmp_path / "output.wasm"
    resolved = cli_build_output_layout._resolve_output_path(
        "dist" + os.sep,
        default,
        out_dir=None,
        project_root=tmp_path,
    )
    assert resolved == tmp_path / "dist" / default.name


def test_resolve_output_path_uses_out_dir(tmp_path: Path) -> None:
    default = tmp_path / "output.o"
    out_dir = tmp_path / "artifacts"
    out_dir.mkdir()
    resolved = cli_build_output_layout._resolve_output_path(
        "obj",
        default,
        out_dir=out_dir,
        project_root=tmp_path,
    )
    assert resolved == out_dir / "obj"


def test_resolve_output_roots_defaults_final_outputs_to_dist(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("MOLT_CACHE", str(tmp_path / ".molt_cache"))

    identity = cli_build_output_layout.artifacts_identity(
        project_root=tmp_path,
        source_path=tmp_path / "app.py",
        target=admit_target("native"),
        profile="dev",
        backend="cranelift",
    )
    with cli_build_output_layout.build_scope():
        artifacts_root, bin_root, output_root = (
            cli_build_output_layout._resolve_output_roots(
                tmp_path, None, "app", identity=identity
            )
        )

    assert artifacts_root == (
        cli_build_output_layout._default_build_base() / f"app-{identity}"
    )
    assert output_root == tmp_path / "dist"
    assert bin_root == DEFAULT_PATHS._default_molt_bin()
    # A default root exists only once a default destination is chosen: a build
    # that names its output leaves no empty dist/ behind (HF-286).
    assert not output_root.exists()


def test_resolve_output_path_creates_only_a_chosen_default_parent(
    tmp_path: Path,
) -> None:
    default = tmp_path / "dist" / "app"
    named = cli_build_output_layout._resolve_output_path(
        str(tmp_path / "elsewhere" / "app"),
        default,
        out_dir=None,
        project_root=tmp_path,
    )
    assert named == tmp_path / "elsewhere" / "app"
    assert not default.parent.exists()

    chosen = cli_build_output_layout._resolve_output_path(
        None, default, out_dir=None, project_root=tmp_path
    )
    assert chosen == default
    assert default.parent.is_dir()


def test_resolve_build_output_layout_defaults_wasm_outputs_to_dist(
    tmp_path: Path,
) -> None:
    layout = cli_build_output_layout._resolve_build_output_layout(
        target=admit_target("wasm"),
        trusted=False,
        require_linked=False,
        linked=False,
        linked_output=None,
        emit=None,
        output=None,
        emit_ir=None,
        artifacts_root=tmp_path / "artifacts",
        bin_root=tmp_path / "bin",
        output_root=tmp_path / "dist",
        output_base="app",
        out_dir_path=None,
        project_root=tmp_path,
    )

    assert layout.output_artifact == tmp_path / "dist" / "output.wasm"
    assert layout.linked_output_path == tmp_path / "dist" / "output_linked.wasm"


def test_resolve_build_output_layout_defaults_object_output_to_dist(
    tmp_path: Path,
) -> None:
    layout = cli_build_output_layout._resolve_build_output_layout(
        target=admit_target("native"),
        trusted=False,
        require_linked=False,
        linked=False,
        linked_output=None,
        emit="obj",
        output=None,
        emit_ir=None,
        artifacts_root=tmp_path / "artifacts",
        bin_root=tmp_path / "bin",
        output_root=tmp_path / "dist",
        output_base="app",
        out_dir_path=None,
        project_root=tmp_path,
    )

    assert layout.output_artifact == tmp_path / "dist" / "output.o"


def test_resolve_build_output_layout_allows_linked_output_for_default_wasm_linking(
    tmp_path: Path,
) -> None:
    layout = cli_build_output_layout._resolve_build_output_layout(
        target=admit_target("wasm-freestanding"),
        trusted=False,
        require_linked=False,
        linked=False,
        linked_output=str(tmp_path / "linked.wasm"),
        emit=None,
        output=None,
        emit_ir=None,
        artifacts_root=tmp_path / "artifacts",
        bin_root=tmp_path / "bin",
        output_root=tmp_path / "out",
        output_base="app",
        out_dir_path=None,
        project_root=tmp_path,
    )
    assert layout.is_wasm is True
    assert layout.is_wasm_freestanding is True
    assert layout.linked is True
    assert layout.linked_output_path == tmp_path / "linked.wasm"


def test_default_molt_home_uses_cache_root_when_unset(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    cache_root = tmp_path / "cache_root"
    monkeypatch.delenv("MOLT_HOME", raising=False)
    monkeypatch.setenv("MOLT_CACHE", str(cache_root))
    assert DEFAULT_PATHS._default_molt_home() == cache_root / "home"


def test_default_molt_home_prefers_explicit_override(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    cache_root = tmp_path / "cache_root"
    explicit_home = tmp_path / "custom_home"
    monkeypatch.setenv("MOLT_CACHE", str(cache_root))
    monkeypatch.setenv("MOLT_HOME", str(explicit_home))
    assert DEFAULT_PATHS._default_molt_home() == explicit_home


@pytest.mark.parametrize("selected", [None, "", "runtime", "~/runtime", "absolute"])
def test_installed_runtime_store_has_independent_path_ownership(tmp_path, selected):
    home_key = "USERPROFILE" if os.name == "nt" else "HOME"
    env = {home_key: str(tmp_path / "user"), "MOLT_HOME": "frontend"}
    if selected is not None:
        env["MOLT_INSTALLED_RUNTIME_STORE"] = (
            str(tmp_path / "absolute") if selected == "absolute" else selected
        )
    expected = (
        tmp_path / "frontend/installed-runtime"
        if not selected
        else tmp_path / "user/runtime"
        if selected == "~/runtime"
        else tmp_path / selected
    )
    assert (
        DEFAULT_PATHS._default_installed_runtime_store(environ=env, cwd=tmp_path)
        == expected
    )
    assert (
        DEFAULT_PATHS._default_molt_home(environ=env, cwd=tmp_path)
        == tmp_path / "frontend"
    )
    assert not expected.exists()


def test_default_molt_cache_uses_ext_root_when_home_is_unavailable(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    ext_root = tmp_path / "repo"
    ext_root.mkdir()
    monkeypatch.delenv("MOLT_CACHE", raising=False)
    monkeypatch.delenv("MOLT_HOME", raising=False)
    monkeypatch.delenv("XDG_CACHE_HOME", raising=False)
    monkeypatch.setenv("MOLT_EXT_ROOT", str(ext_root))
    monkeypatch.setattr(
        DEFAULT_PATHS.Path,
        "home",
        staticmethod(
            lambda: (_ for _ in ()).throw(
                RuntimeError("Could not determine home directory.")
            )
        ),
    )
    DEFAULT_PATHS._default_user_state_cached.cache_clear()
    DEFAULT_PATHS._default_molt_home_cached.cache_clear()
    DEFAULT_PATHS._default_molt_bin_cached.cache_clear()
    cli_build_output_layout._default_build_base_cached.cache_clear()
    cli_build_output_layout._resolve_cache_root_cached.cache_clear()

    assert DEFAULT_PATHS._default_molt_cache() == ext_root / ".molt_cache"
    assert DEFAULT_PATHS._default_molt_home() == ext_root / ".molt_cache" / "home"


@pytest.mark.parametrize("seed", [None, "0", "123", "random"])
def test_cli_entry_preserves_host_seed_without_restarting(seed: str | None) -> None:
    env = _base_env()
    if seed is None:
        env.pop("PYTHONHASHSEED", None)
    else:
        env["PYTHONHASHSEED"] = seed
    script = """
import atexit, json, os, sys
before = (os.getpid(), hash('molt-host-seed'), hash(b'molt-host-seed'), os.environ.get('PYTHONHASHSEED'))
from molt.cli.entrypoint import main
sys.argv = ['molt', '--help']
def reject(*args, **kwargs):
    raise AssertionError('CLI attempted a process restart')
os.execvpe = reject
os._exit = reject
atexit.register(lambda: print('normal-atexit'))
try:
    main()
except SystemExit as exc:
    assert exc.code == 0
else:
    raise AssertionError('--help did not exit normally')
after = (os.getpid(), hash('molt-host-seed'), hash(b'molt-host-seed'), os.environ.get('PYTHONHASHSEED'))
assert after == before
print('host-seed::' + json.dumps(after[1:]))
"""
    result = run_cli_test_process(
        [sys.executable, "-c", script],
        cwd=ROOT,
        env=env,
        capture_output=True,
        text=True,
        timeout=30,
    )
    assert result.returncode == 0, result.stderr
    assert "usage:" in result.stdout
    assert result.stdout.rstrip().endswith("normal-atexit")
    records = [
        line for line in result.stdout.splitlines() if line.startswith("host-seed::")
    ]
    assert len(records) == 1
    assert json.loads(records[0].removeprefix("host-seed::"))[-1] == seed


def test_cli_doctor_json() -> None:
    res = _run_cli(["doctor", "--json"])
    assert res.returncode == 0
    payload = json.loads(res.stdout)
    assert payload["schema_version"]
    assert payload["status"] in {"ok", "error"}
    checks = payload["data"].get("checks")
    assert isinstance(checks, list)
    names = {entry.get("name") for entry in checks if isinstance(entry, dict)}
    assert "kache" in names
    assert "backend-daemon" in names
    assert "cargo-target-dir" in names
    assert "molt-cache-dir" in names
    assert "wasm-link-cache" in names
    assert "cargo-upgrade" in names
    assert "llvm-backend-toolchain" in names


def test_cli_doctor_help_loads_complete_command_graph() -> None:
    res = _run_cli(["doctor", "--help"])

    assert res.returncode == 0, res.stderr
    assert "usage: molt" in res.stdout
    assert "doctor [-h]" in res.stdout


def test_cli_doctor_strict_treats_warning_only_dx_advice_as_nonfatal(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    report = SETUP_READINESS._ToolchainReport(
        checks=[
            {
                "name": "cargo-target-dir",
                "ok": False,
                "detail": f"defaulting to {ROOT / 'target'}",
                "level": "warning",
                "advice": [
                    "Maintainer/agent DX: use molt dx run -- <command> for the persistent checkout target"
                ],
            }
        ],
        warnings=["cargo-target-dir: defaulting to repo target. See advice."],
        errors=[],
        environment={},
        actions=[],
        backends={},
        profiles={},
    )

    monkeypatch.setattr(SETUP_READINESS, "compiler_source_root", lambda: ROOT)
    monkeypatch.setattr(
        SETUP_READINESS, "_build_toolchain_report", lambda _root: report
    )

    assert SETUP_READINESS.doctor(strict=True) == 0


def test_cli_update_check_json() -> None:
    res = _run_cli(["update", "--check", "--all", "--json"])
    assert res.returncode == 0
    payload = json.loads(res.stdout)
    assert payload["command"] == "update"
    assert payload["status"] == "ok"
    data = payload["data"]
    assert data["check_only"] is True
    steps = data.get("steps")
    assert isinstance(steps, list)
    names = {entry.get("name") for entry in steps if isinstance(entry, dict)}
    assert "rustup-install-pinned-toolchain" in names
    assert "rustup-update-stable" not in names
    assert "rustup-target-add-wasm32-unknown-unknown" not in names
    assert "rustup-target-add-wasm32-wasip1" not in names
    toolchain_step = next(
        entry
        for entry in steps
        if entry.get("name") == "rustup-install-pinned-toolchain"
    )
    cmd = toolchain_step.get("cmd")
    assert isinstance(cmd, list)
    assert "--target" in cmd
    assert "wasm32-wasip1" in cmd
    assert "cargo-update-root" in names
    assert "cargo-update-fuzz" in names
    assert "uv-lock-upgrade" in names
    assert "cargo-upgrade-root" in names
    assert "cargo-upgrade-fuzz" in names
    for operation in ("update", "upgrade"):
        commands = [
            entry["cmd"] for entry in steps if entry["cmd"][:2] == ["cargo", operation]
        ]
        assert [
            command[command.index("--manifest-path") + 1] for command in commands
        ] == [
            "Cargo.toml",
            "deploy/browser/simd-ops-rs/Cargo.toml",
            "fuzz/Cargo.toml",
            "runtime/molt-backend/fuzz/Cargo.toml",
            "runtime/molt-runtime/fuzz/Cargo.toml",
            "tools/proof_supervisor/Cargo.toml",
        ]
    npm = [*run_command("npm"), "update"]
    npm_steps = [entry for entry in steps if entry["cmd"][: len(npm)] == npm]
    assert [Path(entry["cwd"]).relative_to(ROOT).as_posix() for entry in npm_steps] == [
        "deploy/cloudflare",
        "examples/edgebox/packages/edgebox-cloudflare",
        "tools/browser_asset_graph",
    ]
    assert all(
        entry["cmd"][len(npm) :]
        == ["--package-lock-only", "--ignore-scripts", "--no-audit", "--no-fund"]
        for entry in npm_steps
    )
    assert any("not an attestation" in warning for warning in payload["warnings"])
    # Aged-out exemptions go first; the lock advisory audit runs last, so it
    # never stops a step before it.
    lock_steps = [entry for entry in steps if entry["category"] == "lock"]
    assert lock_steps[0]["name"] == "release-age-prune"
    assert lock_steps[0]["cmd"][1:] == ["tools/pin_freshness.py", "--prune-expired"]
    assert steps[-1]["name"] == "lock-advisory-audit"
    assert steps[-1]["category"] == "audit"
    assert steps[-1]["cmd"][1:] == ["tools/pin_freshness.py", "--audit"]


def test_required_llvm_backend_major_matches_manifest() -> None:
    assert SETUP_READINESS._required_llvm_backend_major(ROOT) == 22


def test_planned_update_steps_bootstrap_cargo_edit_when_missing(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    real_which = shutil.which

    def fake_which(name: str) -> str | None:
        if name == "cargo-upgrade":
            return None
        return real_which(name)

    install_module_view(
        monkeypatch, "shutil", shutil, toolchain_validation, which=fake_which
    )
    steps, warnings = toolchain_validation._planned_update_steps(
        ROOT,
        include_toolchains=False,
        include_locks=False,
        include_manifests=True,
    )
    assert warnings == []
    names = [step.name for step in steps]
    assert names[0] == "cargo-edit-bootstrap"
    assert "cargo-upgrade-root" in names
    assert "cargo-upgrade-fuzz" in names


@pytest.mark.long_pole
def test_cli_run_json(tmp_path: Path) -> None:
    script = tmp_path / "hello.py"
    script.write_text("print('ok')\n", encoding="utf-8")
    res = _run_cli(["run", "--json", str(script)])
    assert res.returncode == 0
    payload = json.loads(res.stdout)
    assert payload["data"]["returncode"] == 0
    assert "ok" in payload["data"].get("stdout", "")


def test_base_env_keeps_the_session_roots(tmp_path: Path, monkeypatch) -> None:
    target = tmp_path / "shared-target"
    monkeypatch.setenv("CARGO_TARGET_DIR", str(target))
    monkeypatch.setenv("MOLT_SESSION_ID", "pytest-session")

    env = _base_env()

    # Nested builds reuse the session's warm target instead of a cold
    # per-test one that CI custody would refuse (HF-114).
    assert env["CARGO_TARGET_DIR"] == str(target)
    assert env["MOLT_SESSION_ID"] == "pytest-session"
    assert env["PYTHONPATH"] == str(ROOT / "src")


@pytest.mark.long_pole
@pytest.mark.parametrize("profile", ["dev", "release"])
def test_cli_build_json_binary_executes_for_native_profiles(
    tmp_path: Path, profile: str, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.delenv("MOLT_BUILD_DIAGNOSTICS", raising=False)
    monkeypatch.delenv("MOLT_BUILD_DIAGNOSTICS_FILE", raising=False)
    script = tmp_path / "hello.py"
    script.write_text("print('ok')\n", encoding="utf-8")

    build = _run_cli(
        [
            "build",
            "--json",
            "--build-profile",
            profile,
            str(script),
            "--out-dir",
            str(tmp_path),
        ]
    )
    assert build.returncode == 0, build.stderr
    payload = json.loads(build.stdout)
    output = Path(payload["data"]["output"])
    assert output.exists()
    assert not list((tmp_path / ".molt_build").glob("*/module_registry.json"))

    run = run_cli_test_process(
        [str(output)],
        cwd=ROOT,
        env=_base_env(),
        capture_output=True,
        text=True,
        timeout=_cli_timeout(),
    )
    assert run.returncode == 0, run.stderr
    assert run.stdout.strip() == "ok"


@pytest.mark.long_pole
def test_cli_rebuild_without_changes_finishes_from_its_record(tmp_path: Path) -> None:
    # HF-250: an unchanged rebuild stats the inputs its record lists and stops.
    # Guarded children, temporary files, artifact-root checks and publication
    # once changed directories during every build, and no record was written.
    # A first build may still rebuild an input such as the backend binary,
    # which refuses its record; the next one records, and the third hits.
    from molt.file_hashing import DIGEST_RACY_WINDOW_NS
    from tests.build_record_launcher import stage_cli_launcher

    launcher, pythonpath = stage_cli_launcher(tmp_path / "launcher")
    source = tmp_path / "project" / "hello.py"
    out_dir = tmp_path / "out"
    source.parent.mkdir()
    out_dir.mkdir()
    source.write_text("print('ok')\n", encoding="utf-8")
    # An input written within the racy window of the build's start cannot
    # prove what the build read.
    # The start estimate is exact to a clock tick; the guest clock can step
    # about 160 ms, so the staged files sit 0.5 s outside the racy window.
    time.sleep(DIGEST_RACY_WINDOW_NS / 1e9 + 0.5)
    output = out_dir / "hello"
    command = [
        "build",
        "--build-profile",
        "dev",
        str(source),
        "--out-dir",
        str(out_dir),
        "--output",
        str(output),
        "--verbose",
    ]
    builds = [
        run_cli_test_process(
            [str(launcher), *command],
            cwd=ROOT,
            env={**_base_env(), "PYTHONPATH": pythonpath},
            capture_output=True,
            text=True,
            timeout=_cli_timeout(),
        )
        for _ in range(3)
    ]
    for build in builds:
        assert build.returncode == 0, build.stderr
    assert "(inputs unchanged)" in builds[2].stderr, "\n---\n".join(
        build.stderr for build in builds
    )

    run = run_cli_test_process(
        [str(output)],
        cwd=ROOT,
        env=_base_env(),
        capture_output=True,
        text=True,
        timeout=_cli_timeout(),
    )
    assert run.returncode == 0 and run.stdout == "ok\n", run.stdout + run.stderr


@pytest.mark.long_pole
def test_cli_run_reuses_and_invalidates_the_build_record(tmp_path: Path) -> None:
    from molt.file_hashing import DIGEST_RACY_WINDOW_NS
    from tests.build_record_launcher import stage_cli_launcher

    launcher, pythonpath = stage_cli_launcher(tmp_path / "launcher")
    project = tmp_path / "project"
    project.mkdir()
    (project / "pyproject.toml").write_text(
        "[project]\nname = 'launch-proof'\n", encoding="utf-8"
    )
    source = project / "app.py"
    source.write_text(
        "from run_provider import answer\nprint(answer)\n", encoding="utf-8"
    )
    early, late = tmp_path / "early", tmp_path / "late"
    early.mkdir()
    late.mkdir()
    provider = late / "run_provider.py"
    provider.write_text("answer = 'late'\n", encoding="utf-8")
    output = tmp_path / "run-output"
    env = {
        **_base_env(),
        "PYTHONPATH": pythonpath,
        "MOLT_HERMETIC_MODULE_ROOTS": "1",
        "MOLT_MODULE_ROOTS": os.pathsep.join(map(str, (early, late))),
        # A fresh checkout's first build creates its own cache directories;
        # its record must still be written (run 3, 2026-12-11).
        "PYTHONPYCACHEPREFIX": str(tmp_path / "bytecode"),
    }
    env.pop("PYTHONDONTWRITEBYTECODE", None)
    args = [
        str(launcher),
        "run",
        "--verbose",
        "--build-arg=--verbose",
        f"--build-arg=--output={output}",
        str(source),
    ]

    def invoke(answer: str) -> str:
        result = run_cli_test_process(
            args,
            cwd=project,
            env=env,
            capture_output=True,
            text=True,
            timeout=_cli_timeout(),
        )
        assert result.returncode == 0, result.stderr
        assert result.stdout == f"{answer}\n", result.stderr
        return result.stderr

    time.sleep(DIGEST_RACY_WINDOW_NS / 1e9 + 0.1)
    cold = invoke("late")
    assert "Build record: no record" in cold, cold
    assert "Build record not written" not in cold, cold
    (early / "unrelated.py").touch()
    ready = invoke("late")
    assert "Build record: hit" in ready, ready
    before = output.read_bytes()

    provider.write_text("answer = 'edit'\n", encoding="utf-8")
    edited = invoke("edit")
    assert "Build record: file changed" in edited, edited
    assert output.read_bytes() != before

    (early / provider.name).write_text("answer = 'shadow'\n", encoding="utf-8")
    shadowed = invoke("shadow")
    assert "Build record: lookup changed" in shadowed, shadowed
    assert str(early / provider.name) in shadowed, shadowed

    (early / provider.name).rename(early / provider.name.upper())
    renamed = invoke("edit")
    assert "Build record: hit" not in renamed, renamed
    assert "Build record: hit" in invoke("edit")
    assert not output.with_name(f"{output.name}.molt-run-cache.json").exists()


@pytest.mark.long_pole
def test_cli_compare_json(tmp_path: Path) -> None:
    script = tmp_path / "hello.py"
    script.write_text("print('ok')\n", encoding="utf-8")

    res = _run_cli(["compare", "--json", str(script)])
    assert res.returncode == 0, res.stderr
    payload = json.loads(res.stdout)
    assert payload["command"] == "compare"
    assert payload["data"]["returncodes"] == {"cpython": 0, "molt": 0, "build": 0}
    assert payload["data"]["match"] == {
        "stdout": True,
        "stderr": True,
        "exitcode": True,
    }
    assert payload["data"]["molt_stdout"] == "ok\n"
    policy = payload["data"]["python_startup_policy"]
    assert policy["bytecode_namespace"] == "fresh-empty-read-only"
    assert policy["timing_scope"] == "reference-process-with-empty-bytecode-cache"
    assert policy["command"][-3:-1] == ["-B", "-X"]
    assert policy["command"][-1].startswith("pycache_prefix=")
    prefix = Path(policy["command"][-1].split("=", 1)[1])
    assert prefix.name == "bytecode" and not prefix.parent.exists()


def test_cli_parity_run_json(tmp_path: Path) -> None:
    script = tmp_path / "hello.py"
    script.write_text("print('ok')\n", encoding="utf-8")
    res = _run_cli(["parity-run", "--json", str(script)])
    assert res.returncode == 0
    payload = json.loads(res.stdout)
    assert payload["command"] == "parity-run"
    assert payload["data"]["returncode"] == 0
    assert "ok" in payload["data"].get("stdout", "")


def test_cli_parity_run_timing_json(tmp_path: Path) -> None:
    script = tmp_path / "hello.py"
    script.write_text("print('ok')\n", encoding="utf-8")
    res = _run_cli(["parity-run", "--timing", "--json", str(script)])
    assert res.returncode == 0
    payload = json.loads(res.stdout)
    assert payload["command"] == "parity-run"
    assert payload["data"]["returncode"] == 0
    assert payload["data"]["timing"]["cpython_run_s"] >= 0


@pytest.mark.long_pole
@pytest.mark.parametrize(
    ("symbol", "invocation"),
    [("exec", "exec('value = 1')"), ("eval", "eval('1 + 1')")],
)
def test_cli_run_exec_eval_raise_not_implemented_error(
    tmp_path: Path, symbol: str, invocation: str
) -> None:
    script = tmp_path / f"{symbol}_direct.py"
    script.write_text(
        "\n".join(
            [
                invocation,
                "",
            ]
        ),
        encoding="utf-8",
    )
    res = _run_cli(["run", str(script)])
    assert res.returncode != 0
    assert "NotImplementedError: MOLT_COMPAT_ERROR:" in res.stderr
    assert f"{symbol}() is unsupported in compiled Molt binaries" in res.stderr
    assert "NameError" not in res.stderr
    assert "NameError" not in res.stdout


@pytest.mark.long_pole
def test_cli_run_refuses_each_text_the_build_did_not_compile(tmp_path: Path) -> None:
    script = tmp_path / "texts.py"
    script.write_text(
        """\
import collections


class Text(str):
    pass


class Mapping(dict):
    pass


def show(name, call):
    try:
        print(name, call(), sep=": ")
    except NotImplementedError as error:
        print(name, error, sep=": ")


def fixed():
    return collections.namedtuple("Fixed", "a b")(1, 2)


def through(source):
    return eval(source, {})


show("fixed", fixed)
show("literal", lambda: eval("1 + 1", {}))
fields = " ".join(["c", "d"] + [str()]).strip()
show("computed", lambda: collections.namedtuple("Computed", fields)(1, 2))
show("subclass", lambda: eval(Text("1 + 1"), {}))
show("locals", lambda: eval("p", {}, {"p": 1}))
show("mapping", lambda: eval("1 + 1", Mapping()))
show("program function", lambda: through("1 + 1"))
show("bytes", lambda: eval(b"1 + 1", {}))
show("module globals", lambda: eval("1 + 1", globals()))
collections.len = lambda names: 1
show("changed", fixed)
""",
        encoding="utf-8",
    )
    run = [sys.executable, "-I", "-S", "-B", str(script)]
    oracle = run_cli_test_process(run, check=True).stdout
    res = _run_cli(["run", str(script)])
    assert res.returncode == 0, res.stderr
    refused = {
        "computed": "The build compiled no such text for the call at line",
        "subclass": "The source is not an exact str.",
        "locals": "The call has locals of its own.",
        "mapping": "The globals are not an exact dict.",
        "program function": "The build compiled no such text for the call at line",
        "bytes": "The source is not an exact str.",
        "module globals": "The globals belong to a module.",
        "changed": "The build compiled no such text for the call at line",
    }
    answers = dict(line.split(": ", 1) for line in oracle.splitlines())
    lines = [line for line in res.stdout.splitlines() if ": " in line]
    assert len(lines) == len(answers) == 10, res.stdout
    for line in lines:
        name, answer = line.split(": ", 1)
        if name in refused:
            assert answer.startswith("MOLT_COMPAT_ERROR: eval() is unsupported"), line
            assert refused[name] in answer
        else:
            assert answer == answers[name]


def test_cli_vendor_dry_run_json() -> None:
    res = _run_cli(
        ["vendor", "--dry-run", "--allow-non-tier-a", "--deterministic-warn", "--json"]
    )
    assert res.returncode == 0
    payload = json.loads(res.stdout)
    assert payload["command"] == "vendor"
    assert "vendor" in payload["data"]


def test_cli_check_deterministic_warn_json(tmp_path: Path) -> None:
    script = tmp_path / "hello.py"
    script.write_text("print('ok')\n", encoding="utf-8")
    res = _run_cli(
        [
            "check",
            "--deterministic",
            "--deterministic-warn",
            "--json",
            "--output",
            str(tmp_path / "type_facts.json"),
            str(script),
        ]
    )
    assert res.returncode == 0
    payload = json.loads(res.stdout)
    assert payload["command"] == "check"
    assert payload["data"]["deterministic"] is True


def test_cli_vendor_deterministic_warn_json() -> None:
    res = _run_cli(
        [
            "vendor",
            "--dry-run",
            "--allow-non-tier-a",
            "--deterministic",
            "--deterministic-warn",
            "--json",
        ]
    )
    assert res.returncode == 0
    payload = json.loads(res.stdout)
    assert payload["command"] == "vendor"
    assert payload["data"]["deterministic"] is True


def test_cli_package_verify_roundtrip(tmp_path: Path) -> None:
    artifact = tmp_path / "artifact.bin"
    artifact.write_bytes(b"molt")
    manifest = {
        "name": "molt_test_pkg",
        "version": "0.0.1",
        "abi_version": "0.1",
        "target": "test",
        "capabilities": ["net"],
        "deterministic": True,
        "effects": ["nondet"],
        "exports": ["entry"],
    }
    manifest_path = tmp_path / "manifest.json"
    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    capabilities_path = tmp_path / "caps.json"
    capabilities_path.write_text(
        json.dumps(
            {
                "allow": ["net"],
                "deny": ["fs.write"],
                "effects": ["nondet"],
                "fs": {"read": ["/tmp/data"], "write": []},
                "packages": {
                    "molt_test_pkg": {"allow": ["net"], "effects": ["nondet"]}
                },
            }
        ),
        encoding="utf-8",
    )
    package_path = tmp_path / "pkg.moltpkg"

    res = _run_cli(
        [
            "package",
            str(artifact),
            str(manifest_path),
            "--output",
            str(package_path),
            "--capabilities",
            str(capabilities_path),
            "--json",
        ]
    )
    assert res.returncode == 0
    payload = json.loads(res.stdout)
    sbom_path = Path(payload["data"]["sbom"])
    signature_meta_path = Path(payload["data"]["signature_metadata"])
    assert sbom_path.exists()
    assert signature_meta_path.exists()
    signature_meta = json.loads(signature_meta_path.read_text(encoding="utf-8"))
    assert signature_meta["status"] == "unsigned"
    assert package_path.exists()

    res = _run_cli(
        [
            "verify",
            "--package",
            str(package_path),
            "--require-checksum",
            "--require-deterministic",
            "--capabilities",
            str(capabilities_path),
            "--json",
        ]
    )
    assert res.returncode == 0
    payload = json.loads(res.stdout)
    assert payload["status"] == "ok"


def test_cli_verify_requires_capabilities_allowlist(tmp_path: Path) -> None:
    artifact = tmp_path / "artifact.bin"
    artifact.write_bytes(b"molt")
    manifest = {
        "name": "molt_caps_pkg",
        "version": "0.0.1",
        "abi_version": "0.1",
        "target": "test",
        "capabilities": ["net"],
        "deterministic": True,
        "effects": ["nondet"],
        "exports": ["entry"],
    }
    manifest_path = tmp_path / "manifest.json"
    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    package_path = tmp_path / "pkg.moltpkg"

    res = _run_cli(
        [
            "package",
            str(artifact),
            str(manifest_path),
            "--output",
            str(package_path),
            "--json",
        ]
    )
    assert res.returncode == 0

    res = _run_cli(
        [
            "verify",
            "--package",
            str(package_path),
            "--json",
        ]
    )
    assert res.returncode != 0
    payload = json.loads(res.stdout)
    assert payload["status"] == "error"
    assert "capabilities allowlist required" in payload["errors"][0]


def test_cli_package_emits_sbom_and_signature(tmp_path: Path) -> None:
    artifact = tmp_path / "artifact.bin"
    artifact.write_bytes(b"molt")
    manifest = {
        "name": "molt_test_pkg",
        "version": "0.0.1",
        "abi_version": "0.1",
        "target": "test",
        "capabilities": [],
        "deterministic": True,
        "effects": [],
        "exports": ["entry"],
    }
    manifest_path = tmp_path / "manifest.json"
    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    package_path = tmp_path / "pkg.moltpkg"

    res = _run_cli(
        [
            "package",
            str(artifact),
            str(manifest_path),
            "--output",
            str(package_path),
            "--json",
        ]
    )
    assert res.returncode == 0
    sbom_path = package_path.with_name(package_path.stem + ".sbom.json")
    sig_meta_path = package_path.with_name(package_path.stem + ".sig.json")
    assert sbom_path.exists()
    assert sig_meta_path.exists()
    with zipfile.ZipFile(package_path) as zf:
        assert "sbom.json" in zf.namelist()
        assert "signature.json" in zf.namelist()


def test_cli_package_spdx_sbom(tmp_path: Path) -> None:
    artifact = tmp_path / "artifact.bin"
    artifact.write_bytes(b"molt")
    manifest = {
        "name": "molt_test_pkg",
        "version": "0.0.1",
        "abi_version": "0.1",
        "target": "test",
        "capabilities": [],
        "deterministic": True,
        "effects": [],
        "exports": ["entry"],
    }
    manifest_path = tmp_path / "manifest.json"
    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    package_path = tmp_path / "pkg.moltpkg"

    res = _run_cli(
        [
            "package",
            str(artifact),
            str(manifest_path),
            "--output",
            str(package_path),
            "--sbom-format",
            "spdx",
            "--json",
        ]
    )
    assert res.returncode == 0
    payload = json.loads(res.stdout)
    sbom_path = Path(payload["data"]["sbom"])
    sbom = json.loads(sbom_path.read_text(encoding="utf-8"))
    assert sbom["spdxVersion"] == "SPDX-2.3"
    assert sbom["dataLicense"] == "CC0-1.0"
    assert sbom["packages"]


def test_cli_publish_remote_with_auth(tmp_path: Path) -> None:
    artifact = tmp_path / "artifact.bin"
    artifact.write_bytes(b"molt")
    manifest = {
        "name": "molt_test_pkg",
        "version": "0.0.1",
        "abi_version": "0.1",
        "target": "test",
        "capabilities": [],
        "deterministic": True,
        "effects": [],
        "exports": ["entry"],
    }
    manifest_path = tmp_path / "manifest.json"
    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    package_path = tmp_path / "pkg.moltpkg"
    res = _run_cli(
        [
            "package",
            str(artifact),
            str(manifest_path),
            "--output",
            str(package_path),
            "--json",
        ]
    )
    assert res.returncode == 0
    key_sha = "0" * 64
    _inject_signature_metadata(package_path, key_sha)
    trust_policy = _write_trust_policy(tmp_path, key_sha)

    received: list[dict[str, str]] = []

    class Handler(BaseHTTPRequestHandler):
        def do_PUT(self) -> None:  # noqa: N802 - http.server naming convention
            length = int(self.headers.get("Content-Length", "0") or "0")
            if length:
                _ = self.rfile.read(length)
            received.append(
                {
                    "path": self.path,
                    "auth": self.headers.get("Authorization", ""),
                    "ctype": self.headers.get("Content-Type", ""),
                }
            )
            self.send_response(201)
            self.end_headers()

        def log_message(self, format: str, *args: object) -> None:
            return

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        registry_url = f"http://127.0.0.1:{server.server_port}/registry/"
        res = _run_cli(
            [
                "publish",
                str(package_path),
                "--registry",
                registry_url,
                "--registry-token",
                "test-token",
                "--require-signature",
                "--no-verify-signature",
                "--trusted-signers",
                str(trust_policy),
                "--json",
            ]
        )
        assert res.returncode == 0
        payload = json.loads(res.stdout)
        assert payload["data"]["remote"] is True
        assert payload["data"]["auth"]["mode"] == "bearer"
        expected_paths = {
            "/registry/pkg.moltpkg",
            "/registry/pkg.sbom.json",
            "/registry/pkg.sig.json",
        }
        for _ in range(50):
            if len(received) >= len(expected_paths):
                break
            time.sleep(0.02)
        assert {entry["path"] for entry in received} == expected_paths
        for entry in received:
            assert entry["auth"] == "Bearer test-token"
        content_types = {entry["path"]: entry["ctype"] for entry in received}
        assert content_types["/registry/pkg.moltpkg"] == "application/zip"
        assert content_types["/registry/pkg.sbom.json"] == "application/json"
        assert content_types["/registry/pkg.sig.json"] == "application/json"
    finally:
        server.shutdown()


def test_cli_publish_remote_basic_auth(tmp_path: Path) -> None:
    artifact = tmp_path / "artifact.bin"
    artifact.write_bytes(b"molt")
    manifest = {
        "name": "molt_test_pkg",
        "version": "0.0.1",
        "abi_version": "0.1",
        "target": "test",
        "capabilities": [],
        "deterministic": True,
        "effects": [],
        "exports": ["entry"],
    }
    manifest_path = tmp_path / "manifest.json"
    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    package_path = tmp_path / "pkg.moltpkg"
    res = _run_cli(
        [
            "package",
            str(artifact),
            str(manifest_path),
            "--output",
            str(package_path),
            "--json",
        ]
    )
    assert res.returncode == 0
    key_sha = "1" * 64
    _inject_signature_metadata(package_path, key_sha)
    trust_policy = _write_trust_policy(tmp_path, key_sha)

    received: list[str] = []

    class Handler(BaseHTTPRequestHandler):
        def do_PUT(self) -> None:  # noqa: N802 - http.server naming convention
            length = int(self.headers.get("Content-Length", "0") or "0")
            if length:
                _ = self.rfile.read(length)
            received.append(self.headers.get("Authorization", ""))
            self.send_response(200)
            self.end_headers()

        def log_message(self, format: str, *args: object) -> None:
            return

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        registry_url = f"http://127.0.0.1:{server.server_port}/registry/"
        res = _run_cli(
            [
                "publish",
                str(package_path),
                "--registry",
                registry_url,
                "--registry-user",
                "molt",
                "--registry-password",
                "secret",
                "--require-signature",
                "--no-verify-signature",
                "--trusted-signers",
                str(trust_policy),
                "--json",
            ]
        )
        assert res.returncode == 0
        payload = json.loads(res.stdout)
        assert payload["data"]["remote"] is True
        assert payload["data"]["auth"]["mode"] == "basic"
        expected = base64.b64encode(b"molt:secret").decode("ascii")
        for _ in range(50):
            if len(received) >= 1:
                break
            time.sleep(0.02)
        assert all(header == f"Basic {expected}" for header in received)
    finally:
        server.shutdown()


def test_cli_publish_remote_missing_password(tmp_path: Path) -> None:
    package_path = tmp_path / "pkg.moltpkg"
    package_path.write_bytes(b"molt")
    res = _run_cli(
        [
            "publish",
            str(package_path),
            "--registry",
            "http://127.0.0.1:1/registry/",
            "--registry-user",
            "molt",
            "--no-deterministic",
            "--no-require-signature",
            "--no-verify-signature",
            "--json",
        ]
    )
    assert res.returncode != 0
    payload = json.loads(res.stdout)
    assert payload["status"] == "error"
    assert any("Registry password is required" in msg for msg in payload["errors"])


def test_cli_publish_remote_requires_trust_policy(tmp_path: Path) -> None:
    package_path = tmp_path / "pkg.moltpkg"
    package_path.write_bytes(b"molt")
    res = _run_cli(
        [
            "publish",
            str(package_path),
            "--registry",
            "http://127.0.0.1:1/registry/",
            "--no-deterministic",
            "--json",
        ]
    )
    assert res.returncode != 0
    payload = json.loads(res.stdout)
    assert payload["status"] == "error"
    assert any(
        "Remote publish requires --trusted-signers" in msg for msg in payload["errors"]
    )


def test_cli_package_respects_denies(tmp_path: Path) -> None:
    artifact = tmp_path / "artifact.bin"
    artifact.write_bytes(b"molt")
    manifest = {
        "name": "molt_test_pkg",
        "version": "0.0.1",
        "abi_version": "0.1",
        "target": "test",
        "capabilities": ["fs.write"],
        "deterministic": True,
        "effects": [],
        "exports": ["entry"],
    }
    manifest_path = tmp_path / "manifest.json"
    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    capabilities_path = tmp_path / "caps.json"
    capabilities_path.write_text(
        json.dumps({"allow": ["fs"], "deny": ["fs.write"]}), encoding="utf-8"
    )
    package_path = tmp_path / "pkg.moltpkg"

    res = _run_cli(
        [
            "package",
            str(artifact),
            str(manifest_path),
            "--output",
            str(package_path),
            "--capabilities",
            str(capabilities_path),
            "--json",
        ]
    )
    assert res.returncode != 0
    payload = json.loads(res.stdout)
    assert payload["status"] == "error"
    assert "Capabilities missing from allowlist" in payload["errors"][0]


def test_cli_package_rejects_abi_mismatch(tmp_path: Path) -> None:
    artifact = tmp_path / "artifact.bin"
    artifact.write_bytes(b"molt")
    manifest = {
        "name": "molt_test_pkg",
        "version": "0.0.1",
        "abi_version": "0.2",
        "target": "test",
        "capabilities": [],
        "deterministic": True,
        "effects": [],
        "exports": ["entry"],
    }
    manifest_path = tmp_path / "manifest.json"
    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    package_path = tmp_path / "pkg.moltpkg"

    res = _run_cli(
        [
            "package",
            str(artifact),
            str(manifest_path),
            "--output",
            str(package_path),
            "--json",
        ]
    )
    assert res.returncode != 0
    payload = json.loads(res.stdout)
    assert payload["status"] == "error"
    assert "unsupported abi_version" in payload["errors"][0]


def test_cli_verify_requires_signature(tmp_path: Path) -> None:
    artifact = tmp_path / "artifact.bin"
    artifact.write_bytes(b"molt")
    manifest = {
        "name": "molt_test_pkg",
        "version": "0.0.1",
        "abi_version": "0.1",
        "target": "test",
        "capabilities": [],
        "deterministic": True,
        "effects": [],
        "exports": ["entry"],
    }
    manifest_path = tmp_path / "manifest.json"
    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    package_path = tmp_path / "pkg.moltpkg"

    res = _run_cli(
        [
            "package",
            str(artifact),
            str(manifest_path),
            "--output",
            str(package_path),
            "--json",
        ]
    )
    assert res.returncode == 0

    res = _run_cli(
        [
            "verify",
            "--package",
            str(package_path),
            "--require-signature",
            "--json",
        ]
    )
    assert res.returncode != 0
    payload = json.loads(res.stdout)
    assert payload["status"] == "error"
    assert "signature required" in payload["errors"][0]


def test_cli_verify_accepts_signature_file(tmp_path: Path) -> None:
    artifact = tmp_path / "artifact.bin"
    artifact.write_bytes(b"molt")
    manifest = {
        "name": "molt_test_pkg",
        "version": "0.0.1",
        "abi_version": "0.1",
        "target": "test",
        "capabilities": [],
        "deterministic": True,
        "effects": [],
        "exports": ["entry"],
    }
    manifest_path = tmp_path / "manifest.json"
    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    signature = tmp_path / "artifact.sig"
    signature.write_text("signed", encoding="utf-8")
    package_path = tmp_path / "pkg.moltpkg"

    res = _run_cli(
        [
            "package",
            str(artifact),
            str(manifest_path),
            "--signature",
            str(signature),
            "--output",
            str(package_path),
            "--json",
        ]
    )
    assert res.returncode == 0
    key_sha = "2" * 64
    _inject_signature_metadata(package_path, key_sha)
    _write_trust_policy(tmp_path, key_sha)

    res = _run_cli(
        [
            "verify",
            "--package",
            str(package_path),
            "--require-signature",
            "--json",
        ]
    )
    assert res.returncode == 0
    payload = json.loads(res.stdout)
    assert payload["status"] == "ok"


def test_cli_publish_remote_registry(tmp_path: Path) -> None:
    artifact = tmp_path / "artifact.bin"
    artifact.write_bytes(b"molt")
    manifest = {
        "name": "molt_test_pkg",
        "version": "0.0.1",
        "abi_version": "0.1",
        "target": "test",
        "capabilities": [],
        "deterministic": True,
        "effects": [],
        "exports": ["entry"],
    }
    manifest_path = tmp_path / "manifest.json"
    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    signature = tmp_path / "artifact.sig"
    signature.write_text("signed", encoding="utf-8")
    package_path = tmp_path / "pkg.moltpkg"

    res = _run_cli(
        [
            "package",
            str(artifact),
            str(manifest_path),
            "--signature",
            str(signature),
            "--output",
            str(package_path),
            "--json",
        ]
    )
    assert res.returncode == 0
    key_sha = "2" * 64
    _inject_signature_metadata(package_path, key_sha)
    trust_policy = _write_trust_policy(tmp_path, key_sha)

    server, uploads = _start_registry_server()
    try:
        port = server.server_address[1]
        registry_url = f"http://127.0.0.1:{port}/registry/"
        res = _run_cli(
            [
                "publish",
                str(package_path),
                "--registry",
                registry_url,
                "--registry-token",
                "tok",
                "--require-signature",
                "--no-verify-signature",
                "--trusted-signers",
                str(trust_policy),
                "--json",
            ]
        )
        assert res.returncode == 0
        payload = json.loads(res.stdout)
        assert payload["data"]["remote"] is True
        assert payload["data"]["auth"]["mode"] == "bearer"
    finally:
        server.shutdown()

    assert uploads
    expected_suffixes = {".moltpkg", ".sbom.json", ".sig.json", ".sig"}
    seen_suffixes: set[str] = set()
    for entry in uploads:
        headers = entry["headers"]
        assert headers.get("Authorization") == "Bearer tok"
        path = entry["path"]
        suffix = "".join(Path(str(path)).suffixes[-2:]) or Path(str(path)).suffix
        if suffix in expected_suffixes:
            seen_suffixes.add(suffix)
    assert expected_suffixes.issubset(seen_suffixes)


@pytest.mark.long_pole
def test_cli_build_cross_target_with_zig(tmp_path: Path) -> None:
    target_triple = _cross_target_triple()
    if target_triple is None:
        pytest.skip("Cross-target triples are only defined for Darwin/Linux here.")
    if shutil.which("zig") is None:
        pytest.skip("zig is required for cross-target linking.")
    if shutil.which("cargo") is None:
        pytest.skip("cargo is required for backend compilation.")

    script = tmp_path / "hello.py"
    script.write_text("print('ok')\n", encoding="utf-8")
    output = tmp_path / "hello_molt"

    # A build past its budget is a failure, not a missing capability (HF-94).
    res = _run_cli_with_timeout(
        [
            "build",
            "--target",
            target_triple,
            "--profile",
            "dev",
            "--out-dir",
            str(tmp_path),
            "--output",
            str(output),
            "--json",
            str(script),
        ],
        timeout=300,
    )
    assert res.returncode == 0
    payload = json.loads(res.stdout)
    assert payload["status"] == "ok"
    assert payload["data"]["target_triple"] == target_triple
    assert Path(payload["data"]["output"]).exists()


def test_cli_build_sysroot_json(tmp_path: Path) -> None:
    if shutil.which("cargo") is None:
        pytest.skip("cargo is required for backend compilation.")

    script = tmp_path / "hello.py"
    script.write_text("print('ok')\n", encoding="utf-8")
    sysroot = tmp_path / "sysroot"
    sysroot.mkdir()
    profile_path = _write_pgo_profile(tmp_path, entrypoint=str(script))

    res = _run_cli(
        [
            "build",
            "--emit",
            "obj",
            "--out-dir",
            str(tmp_path),
            "--sysroot",
            str(sysroot),
            "--pgo-profile",
            str(profile_path),
            "--json",
            str(script),
        ]
    )
    assert res.returncode == 0
    payload = json.loads(res.stdout)
    assert payload["status"] == "ok"
    assert payload["data"]["sysroot"] == str(sysroot)
    assert payload["data"]["pgo_profile"]["path"] == str(profile_path)
    assert payload["data"]["pgo_profile"]["version"] == "0.1"
    assert "pyinit.__main__" in payload["data"]["pgo_profile"]["hot_functions"]
    assert Path(payload["data"]["output"]).exists()


def test_cli_build_runtime_feedback_json(tmp_path: Path) -> None:
    if shutil.which("cargo") is None:
        pytest.skip("cargo is required for backend compilation.")

    script = tmp_path / "hello.py"
    script.write_text(
        "def helper():\n    return 1\n\nprint(helper())\n", encoding="utf-8"
    )
    sysroot = tmp_path / "sysroot"
    sysroot.mkdir()
    feedback_path = _write_runtime_feedback(tmp_path)

    res = _run_cli(
        [
            "build",
            "--emit",
            "obj",
            "--out-dir",
            str(tmp_path),
            "--sysroot",
            str(sysroot),
            "--runtime-feedback",
            str(feedback_path),
            "--json",
            str(script),
        ]
    )
    assert res.returncode == 0
    payload = json.loads(res.stdout)
    assert payload["status"] == "ok"
    assert payload["data"]["sysroot"] == str(sysroot)
    assert payload["data"]["runtime_feedback"]["path"] == str(feedback_path)
    feedback = json.loads(feedback_path.read_text(encoding="utf-8"))
    assert (
        payload["data"]["runtime_feedback"]["schema_version"]
        == feedback["schema_version"]
    )
    assert payload["data"]["runtime_feedback"]["hot_functions"] == []
    assert Path(payload["data"]["output"]).exists()


def test_cli_build_diagnostics_summary_verbosity_trims_stderr(tmp_path: Path) -> None:
    if shutil.which("cargo") is None:
        pytest.skip("cargo is required for backend compilation.")

    script = tmp_path / "hello.py"
    script.write_text(
        "def helper():\n    return 1\n\nprint(helper())\n", encoding="utf-8"
    )
    sysroot = tmp_path / "sysroot"
    sysroot.mkdir()

    res = _run_cli(
        [
            "build",
            "--emit",
            "obj",
            "--out-dir",
            str(tmp_path),
            "--sysroot",
            str(sysroot),
            "--diagnostics",
            "--diagnostics-verbosity",
            "summary",
            str(script),
        ]
    )
    assert res.returncode == 0
    assert len(list((tmp_path / ".molt_build").glob("*/module_registry.json"))) == 1
    assert "Build diagnostics:" in res.stderr
    assert "frontend_parallel:" in res.stderr
    assert "frontend_parallel.layer.1:" not in res.stderr
    assert "midend.hotspot.1:" not in res.stderr


def test_cli_completion_bash_json() -> None:
    res = _run_cli(["completion", "--shell", "bash", "--json"])
    assert res.returncode == 0
    payload = json.loads(res.stdout)
    assert payload["command"] == "completion"
    assert payload["data"]["shell"] == "bash"
    assert "complete -F _molt_complete" in payload["data"]["script"]


def test_cli_config_json() -> None:
    res = _run_cli(["config", "--json"])
    assert res.returncode == 0
    payload = json.loads(res.stdout)
    assert payload["command"] == "config"
    assert payload["status"] == "ok"
    assert "root" in payload["data"]
    assert "sources" in payload["data"]


def test_cli_dx_env_json_has_cross_platform_defaults(
    monkeypatch, tmp_path: Path, short_cargo_cache: Path
) -> None:
    from tests.kache_test_support import isolate_compiler_cache_environment

    isolate_compiler_cache_environment(monkeypatch, tmp_path)
    monkeypatch.setenv("MOLT_EXT_ROOT", str(short_cargo_cache.parent))
    res = _run_cli(["dx", "env", "--format", "json"])
    assert res.returncode == 0, res.stderr
    payload = json.loads(res.stdout)
    env = payload["env"]

    assert payload["kind"] == "molt_dx_env"
    assert "os" in payload["host"]
    assert "arch" in payload["host"]
    assert env["MOLT_SESSION_ID"] == os.environ["MOLT_SESSION_ID"]
    assert "RUSTC_WRAPPER" not in env
    assert "MOLT_BACKEND_DAEMON_SOCKET_DIR" in env


def test_cli_completion_includes_build_flags() -> None:
    res = _run_cli(["completion", "--shell", "bash", "--json"])
    assert res.returncode == 0
    payload = json.loads(res.stdout)
    script = payload["data"]["script"]
    assert "extension" in script
    assert "audit" in script
    assert "factgraph" in script
    assert "dx" in script
    assert all(name in script for name in ("env", "run", "check"))
    assert "parity-run" in script
    assert "--emit" in script
    assert "--rebuild" in script
    assert "--trusted" in script
    assert "--no-trusted" in script
    assert "--backend" in script
    assert "--python-version" in script
    assert "--molt-abi" in script
    assert "--target" in script
    assert "--require-abi" in script
    assert "--require-checksum" in script
    assert "--extension-metadata" in script
    assert "--require-extension-capabilities" in script


def _shell_completion_candidates(
    shell: str,
    tmp_path: Path,
    script: str,
    cases: list[tuple[list[str], str]],
    *,
    bash_lines: list[str] | None = None,
    bash_wordbreaks: str | None = None,
    bash_points: list[int | str] | None = None,
    bash_prefixes: list[str] | None = None,
    bash_trailing_words: list[list[str]] | None = None,
) -> list[set[str]]:
    executable = shutil.which(shell)
    if executable is None:
        pytest.skip(f"{shell} is unavailable; shell completion execution is unverified")
    source = tmp_path / f"completion.{shell}"
    source.write_text(script, encoding="utf-8")
    body = []
    if shell == "zsh":
        body.append("autoload -Uz compinit; compinit -D")
    body.append(f"source {shlex.quote(str(source))}")
    if bash_wordbreaks is not None:
        assert shell == "bash"
        body.append(f"COMP_WORDBREAKS={shlex.quote(bash_wordbreaks)}")
    for index, (completed, current) in enumerate(cases):
        body.append(f"printf '%s\\n' __MOLT_COMPLETION_CASE_{index}__")
        if shell == "bash":
            line = (
                bash_lines[index]
                if bash_lines is not None
                else shlex.join(["molt", *completed]) + " " + current
            )
            trailing = bash_trailing_words[index] if bash_trailing_words else []
            prefix = bash_prefixes[index] if bash_prefixes is not None else current
            previous = completed[-1] if completed else "molt"
            point = bash_points[index] if bash_points is not None else line
            if isinstance(point, str):
                # An explicit line prefix marks the cursor independently of the
                # full token. Modern Bash counts in its active locale; legacy
                # Bash reports UTF-8 bytes from the script written above.
                point_assignment = (
                    f"completion_cursor_line={shlex.quote(point)}; "
                    "if (( BASH_VERSINFO[0] < 4 || "
                    "(BASH_VERSINFO[0] == 4 && BASH_VERSINFO[1] < 3) )); then "
                    f"COMP_POINT={len(point.encode('utf-8'))}; "
                    "else COMP_POINT=${#completion_cursor_line}; fi"
                )
            else:
                point_assignment = f"COMP_POINT={point}"
            body.extend(
                [
                    f"COMP_WORDS=({shlex.join(['molt', *completed, current, *trailing])})",
                    f"COMP_LINE={shlex.quote(line)}",
                    point_assignment,
                    f"COMP_CWORD={len(completed) + 1}",
                    "saved_wordbreaks=$COMP_WORDBREAKS",
                    "_molt_complete " + shlex.join(["molt", prefix, previous]),
                    '[[ "$saved_wordbreaks" == "$COMP_WORDBREAKS" ]] || exit 41',
                    'if ((${#COMPREPLY[@]})); then printf "%s\\n" "${COMPREPLY[@]}"; fi',
                ]
            )
        elif shell == "zsh":
            # Run the emitted producer in real Zsh. ZLE insertion and compadd
            # matching remain distinct from this command-selection oracle.
            body.extend(
                [
                    "_molt_candidates " + shlex.join(completed),
                    f"cur={shlex.quote(current)}",
                    'for candidate in "${_molt_matches[@]}"; do '
                    '[[ "$candidate" == "$cur"* ]] && print -r -- "$candidate"; done',
                ]
            )
        else:
            line = shlex.join(["molt", *completed]) + " "
            if current:
                line += shlex.quote(current)
            body.append("complete -C " + shlex.quote(line))
    body.append("true")
    arguments = (["-f"] if shell == "zsh" else []) + ["-c", "\n".join(body)]
    result = run_cli_test_process(
        [executable, *arguments],
        cwd=ROOT,
        env=_base_env(),
        capture_output=True,
        text=True,
        timeout=30,
    )
    assert result.returncode == 0, result.stdout + result.stderr
    results: list[set[str]] = []
    for line in result.stdout.splitlines():
        if line == f"__MOLT_COMPLETION_CASE_{len(results)}__":
            results.append(set())
        elif line:
            assert results, line
            results[-1].add(line.split("\t", 1)[0])
    assert len(results) == len(cases), result.stdout
    return results


@pytest.mark.parametrize("shell", ["bash", "zsh", "fish"])
def test_cli_completion_uses_parser_commands_flags_and_positional_semantics(
    shell: str, tmp_path: Path
) -> None:
    if shutil.which(shell) is None:
        pytest.skip(f"{shell} is unavailable; shell completion execution is unverified")
    result = _run_cli(["completion", "--shell", shell, "--json"])
    assert result.returncode == 0, result.stderr
    script = json.loads(result.stdout)["data"]["script"]
    cases = [
        (
            [],
            "",
            {
                "setup",
                "update",
                "validate",
                "debug",
                "queue",
                "install",
                "deploy",
                "harness",
                "--version",
            },
            {
                "internal-backend-build",
                "internal-runtime-wasm-build",
                "internal-batch-build-server",
            },
        ),
        (["dx"], "", {"env", "run", "check"}, {"--env", "--run", "--check"}),
        (["dx", "env"], "--", {"--format", "--create-dirs", "--json"}, {"--backend"}),
        (["debug"], "", {"ir", "trace", "repro", "reduce", "verify"}, {"--ir"}),
        (["debug", "reduce"], "--", {"--eval-command", "--oracle-file"}, {"--stage"}),
        (["install"], "", {"add", "-r", "--requirements"}, {"--add", "--r"}),
        (["install", "--json"], "", {"add", "--sync"}, {"--add"}),
        (["install", "add"], "", {"--sync"}, {"add"}),
        (["deploy"], "", {"cloudflare"}, {"--cloudflare"}),
        (["harness"], "", {"quick", "standard", "deep"}, {"--quick"}),
        (["harness", "quick"], "", {"--json"}, {"quick", "standard", "deep"}),
        (["build"], "-q", {"-q"}, {"--q"}),
        (["run", "app.py"], "--", {"--json", "--profile"}, set()),
        (["run", "app.py", "--profile"], "", {"dev", "release"}, {"--json"}),
        (["compare"], "--", {"--python", "--profile"}, set()),
        (["compare", "--python", "/python"], "--", {"--profile"}, set()),
        (["parity-run"], "--", {"--python", "--json"}, set()),
        (["test"], "--", {"--suite", "--json"}, set()),
        (["build", "--output", "extension"], "", {"--release"}, {"audit", "seal"}),
        (
            ["extension", "build"],
            "--",
            {"--python-version", "--source-plan-exclude-linked-static-library"},
            {"--profile"},
        ),
        (["extension", "metadata"], "--", {"--python-version"}, {"--profile"}),
        (["extension", "produce-set"], "--", {"--python-version"}, {"--profile"}),
        (
            ["extension", "attest-set-candidate"],
            "--",
            {"--python-version"},
            {"--profile"},
        ),
        (
            ["extension", "publish-set-candidate"],
            "--",
            {"--candidate", "--expected-incumbent-seal-sha256"},
            {"--python-version"},
        ),
    ]
    empty_cases = [
        (["build", "--output"], ""),
        (["run", "app.py", "--"], ""),
        (["dx", "run", "python"], ""),
        (["queue", "run"], ""),
        (["compare", "app.py"], ""),
        (["compare", "app.py", "--profile"], ""),
        (["parity-run", "app.py"], ""),
        (["parity-run", "app.py", "--json"], ""),
        (["test", "test_file.py"], ""),
        (["test", "test_file.py", "--suite"], ""),
    ]
    results = _shell_completion_candidates(
        shell,
        tmp_path,
        script,
        [(completed, current) for completed, current, _, _ in cases] + empty_cases,
    )
    for (completed, current, required, forbidden), candidates in zip(cases, results):
        assert required <= candidates, (completed, current, candidates)
        assert not forbidden & candidates, (completed, current, candidates)
    assert results[len(cases) :] == [set() for _ in empty_cases]


@pytest.mark.parametrize(
    ("joiners", "split_completed"),
    [
        pytest.param("=:", False, id="bash32-completed-words"),
        pytest.param("=:", True, id="readline-equals-colon"),
        pytest.param("=", True, id="readline-equals"),
        pytest.param(":", True, id="readline-colon"),
        pytest.param("", True, id="readline-no-data-separators"),
    ],
)
def test_cli_bash_completion_rejoins_only_adjacent_wordbreak_fragments(
    joiners: str, split_completed: bool, tmp_path: Path
) -> None:
    if shutil.which("bash") is None:
        pytest.skip("bash is unavailable; word-break completion is unverified")
    result = _run_cli(["completion", "--shell", "bash", "--json"])
    assert result.returncode == 0, result.stderr
    script = json.loads(result.stdout)["data"]["script"]
    marker = tmp_path / "completion-must-not-evaluate-input"
    quoted = '"' + "$(touch " + shlex.quote(str(marker)) + ")" + '"'
    # Independent shell-boundary fixtures, not reassembler-produced tokens.
    # Bash 3.2's actual Readline capture keeps previous inline words whole;
    # GNU Bash 5.2/5.3 pcomplete.c splits them using COMP_WORDBREAKS.
    records = [
        (
            "molt compare --python=/python ",
            ["compare", "--python=/python"],
            {"--profile"},
        ),
        (
            "molt compare --python = /python ",
            ["compare", "--python", "=", "/python"],
            set(),
        ),
        ("molt compare --python= /python ", ["compare", "--python=", "/python"], set()),
        (
            "molt compare --python =/python ",
            ["compare", "--python", "=/python"],
            {"--profile"},
        ),
        (
            'molt compare --python="/opt/py 3:bin=x" ',
            ["compare", '--python="/opt/py 3:bin=x"'],
            {"--profile"},
        ),
        (
            'molt compare --python "/opt/py 3:bin=x" ',
            ["compare", "--python", '"/opt/py 3:bin=x"'],
            {"--profile"},
        ),
        ("molt compare --python='' ", ["compare", "--python=''"], {"--profile"}),
        (
            "molt compare --python=C:/py==3/bin ",
            ["compare", "--python=C:/py==3/bin"],
            {"--profile"},
        ),
        (
            "molt compare --python=/python app.py ",
            ["compare", "--python=/python", "app.py"],
            set(),
        ),
        (
            "molt run --python-version=3.14 app.py --profile ",
            ["run", "--python-version=3.14", "app.py", "--profile"],
            {"dev", "release"},
        ),
        (
            "molt compare --python=" + quoted + " ",
            ["compare", "--python=" + quoted],
            {"--profile"},
        ),
        (
            "molt compare --python=/python --python=/python ",
            ["compare", "--python=/python", "--python=/python"],
            {"--profile"},
        ),
        (
            'molt compare --python="--python=/python" --python=/python ',
            ["compare", '--python="--python=/python"', "--python=/python"],
            {"--profile"},
        ),
        (
            "molt compare --python='/opt/py 3:bin=x' ",
            ["compare", "--python='/opt/py 3:bin=x'"],
            {"--profile"},
        ),
    ]
    # Supply explicit split alternatives for the two documented data separators.
    # Quoted interiors stay whole, as the shell's tokenizer specifies.
    split_records = {
        "=:": [
            ["compare", "--python", "=", "/python"],
            ["compare", "--python", "=", "/python"],
            ["compare", "--python", "=", "/python"],
            ["compare", "--python", "=", "/python"],
            ["compare", "--python", "=", '"/opt/py 3:bin=x"'],
            ["compare", "--python", '"/opt/py 3:bin=x"'],
            ["compare", "--python", "=", "''"],
            ["compare", "--python", "=", "C", ":", "/py", "==", "3/bin"],
            ["compare", "--python", "=", "/python", "app.py"],
            ["run", "--python-version", "=", "3.14", "app.py", "--profile"],
            ["compare", "--python", "=", quoted],
            ["compare", "--python", "=", "/python", "--python", "=", "/python"],
            [
                "compare",
                "--python",
                "=",
                '"--python=/python"',
                "--python",
                "=",
                "/python",
            ],
            ["compare", "--python", "=", "'/opt/py 3:bin=x'"],
        ],
        "=": [
            ["compare", "--python", "=", "/python"],
            ["compare", "--python", "=", "/python"],
            ["compare", "--python", "=", "/python"],
            ["compare", "--python", "=", "/python"],
            ["compare", "--python", "=", '"/opt/py 3:bin=x"'],
            ["compare", "--python", '"/opt/py 3:bin=x"'],
            ["compare", "--python", "=", "''"],
            ["compare", "--python", "=", "C:/py", "==", "3/bin"],
            ["compare", "--python", "=", "/python", "app.py"],
            ["run", "--python-version", "=", "3.14", "app.py", "--profile"],
            ["compare", "--python", "=", quoted],
            ["compare", "--python", "=", "/python", "--python", "=", "/python"],
            [
                "compare",
                "--python",
                "=",
                '"--python=/python"',
                "--python",
                "=",
                "/python",
            ],
            ["compare", "--python", "=", "'/opt/py 3:bin=x'"],
        ],
    }
    if not split_completed:
        fragments = [words for _, words, _ in records]
    elif joiners in split_records:
        fragments = split_records[joiners]
    elif joiners == ":":
        fragments = [words for _, words, _ in records]
        fragments[7] = ["compare", "--python=C", ":", "/py==3/bin"]
    else:
        fragments = [words for _, words, _ in records]
    actual = _shell_completion_candidates(
        "bash",
        tmp_path,
        script,
        [(words, "") for words in fragments],
        bash_lines=[line for line, _, _ in records],
        bash_wordbreaks=" \t\n\"'><;|&(" + joiners,
    )
    for (line, _, expected), candidates in zip(records, actual, strict=True):
        if expected:
            assert expected <= candidates, (line, candidates)
        else:
            assert candidates == set(), (line, candidates)
    assert not marker.exists(), "completion evaluated the command substitution"


@pytest.mark.parametrize("split_completed", [False, True], ids=["bash32", "readline"])
@pytest.mark.parametrize("extra_breaks", ["", ",[]^+"])
def test_cli_bash_completion_preserves_data_breaks_and_current_argument(
    split_completed: bool, extra_breaks: str, tmp_path: Path
) -> None:
    if shutil.which("bash") is None:
        pytest.skip("bash is unavailable; word-break completion is unverified")
    result = _run_cli(["completion", "--shell", "bash", "--json"])
    assert result.returncode == 0, result.stderr
    script = json.loads(result.stdout)["data"]["script"]
    # Each record supplies the raw command line and both versioned shell
    # contexts. Current-word fragments are not completed argv elements.
    records = [
        (
            "molt compare --python=/opt/user@host/python ",
            (["compare", "--python=/opt/user@host/python"], ""),
            (["compare", "--python", "=", "/opt/user", "@", "host/python"], ""),
            {"--profile"},
        ),
        (
            "molt compare --python /opt/user@host/python ",
            (["compare", "--python", "/opt/user@host/python"], ""),
            (["compare", "--python", "/opt/user", "@", "host/python"], ""),
            {"--profile"},
        ),
        (
            "molt compare --python /opt/user @ host/python ",
            (["compare", "--python", "/opt/user", "@", "host/python"], ""),
            (["compare", "--python", "/opt/user", "@", "host/python"], ""),
            set(),
        ),
        (
            "molt compare --python='/opt/user@host/python' ",
            (["compare", "--python='/opt/user@host/python'"], ""),
            (["compare", "--python", "=", "'/opt/user@host/python'"], ""),
            {"--profile"},
        ),
        (
            'molt compare --python "/opt/user@host/python" ',
            (["compare", "--python", '"/opt/user@host/python"'], ""),
            (["compare", "--python", '"/opt/user@host/python"'], ""),
            {"--profile"},
        ),
        (
            "molt compare --python=/opt/user@host/python app.py ",
            (["compare", "--python=/opt/user@host/python", "app.py"], ""),
            (
                ["compare", "--python", "=", "/opt/user", "@", "host/python", "app.py"],
                "",
            ),
            set(),
        ),
        (
            "molt compare --python=/opt/user@host/python --pr",
            (["compare", "--python=/opt/user@host/python"], "--pr"),
            (["compare", "--python", "=", "/opt/user", "@", "host/python"], "--pr"),
            {"--profile"},
        ),
        (
            "molt compare --python=--pr",
            (["compare"], "--python=--pr"),
            (["compare", "--python", "="], "--pr"),
            set(),
        ),
        (
            "molt compare --python /opt/user@--pr",
            (["compare", "--python"], "/opt/user@--pr"),
            (["compare", "--python", "/opt/user", "@"], "--pr"),
            set(),
        ),
        (
            "molt compare --python=/opt/user@--profile app.py",
            (["compare"], "--python=/opt/user@--profile"),
            (["compare", "--python", "=", "/opt/user", "@"], "--profile"),
            set(),
        ),
        (
            "molt compare --python=/opt/user@host/python --profile app.py",
            (["compare", "--python=/opt/user@host/python"], "--profile"),
            (
                ["compare", "--python", "=", "/opt/user", "@", "host/python"],
                "--profile",
            ),
            {"--profile"},
        ),
        (
            "molt compare --python='--profile' app.py",
            (["compare"], "--python='--profile'"),
            (["compare", "--python", "="], "'--profile'"),
            set(),
        ),
    ]
    if extra_breaks:
        records.extend(
            [
                (
                    "molt compare --python=/opt/user[,^+]host/python ",
                    (["compare", "--python=/opt/user[,^+]host/python"], ""),
                    (
                        [
                            "compare",
                            "--python",
                            "=",
                            "/opt/user",
                            "[,^+]",
                            "host/python",
                        ],
                        "",
                    ),
                    {"--profile"},
                ),
                (
                    "molt compare --python=/opt/user[,^+]host/python app[,^+]file.py ",
                    (
                        [
                            "compare",
                            "--python=/opt/user[,^+]host/python",
                            "app[,^+]file.py",
                        ],
                        "",
                    ),
                    (
                        [
                            "compare",
                            "--python",
                            "=",
                            "/opt/user",
                            "[,^+]",
                            "host/python",
                            "app",
                            "[,^+]",
                            "file.py",
                        ],
                        "",
                    ),
                    set(),
                ),
            ]
        )
    points = [len(line) for line, *_ in records]
    prefixes = ["" for _ in records]
    for index in range(6, 12):
        # Readline's callback prefix uses data breaks even when Bash 3.2's
        # COMP_WORDS supplies a whole token; none includes text past the cursor.
        prefixes[index] = "--pr"
    trailing: list[list[str]] = [[] for _ in records]
    for index in (9, 10, 11):
        points[index] = records[index][0].index("--profile") + len("--pr")
        trailing[index] = ["app.py"]
    actual = _shell_completion_candidates(
        "bash",
        tmp_path,
        script,
        [split if split_completed else whole for _, whole, split, _ in records],
        bash_lines=[line for line, *_ in records],
        bash_points=points,
        bash_prefixes=prefixes,
        bash_trailing_words=trailing,
        bash_wordbreaks=" \t\n\"'@><=;|&(:" + extra_breaks,
    )
    for (line, _, _, expected), candidates in zip(records, actual, strict=True):
        if expected:
            assert expected <= candidates, (line, candidates)
        else:
            assert candidates == set(), (line, candidates)


@pytest.mark.parametrize("split_completed", [False, True], ids=["bash32", "readline"])
def test_cli_bash_completion_uses_callback_prefix_before_cursor(
    split_completed: bool, tmp_path: Path
) -> None:
    if shutil.which("bash") is None:
        pytest.skip("bash is unavailable; callback-prefix completion is unverified")
    result = _run_cli(["completion", "--shell", "bash", "--json"])
    assert result.returncode == 0, result.stderr
    script = json.loads(result.stdout)["data"]["script"]
    # The marker gives the independently specified cursor; ZZ is deliberately
    # not an option suffix, so full-COMP_WORDS filtering cannot pass positives.
    # Both shell contexts carry the complete token and words after the cursor.
    records = [
        (
            "molt compare --pr|ZZ app.py",
            (["compare"], "--prZZ"),
            (["compare"], "--prZZ"),
            "--pr",
            {"--profile"},
            [],
        ),
        (
            "molt compare --|ZZ app.py",
            (["compare"], "--ZZ"),
            (["compare"], "--ZZ"),
            "--",
            {"--profile"},
            [],
        ),
        (
            "molt compare |ZZ app.py",
            (["compare"], "ZZ"),
            (["compare"], "ZZ"),
            "",
            {"--profile"},
            [],
        ),
        (
            "molt compare --python=--pr|ZZ app.py",
            (["compare"], "--python=--prZZ"),
            (["compare", "--python", "="], "--prZZ"),
            "--pr",
            set(),
            [],
        ),
        (
            "molt compare --profile=--pr|ZZ app.py",
            (["compare"], "--profile=--prZZ"),
            (["compare", "--profile", "="], "--prZZ"),
            "--pr",
            set(),
            [],
        ),
        (
            "molt compare --pr|ZZ=dev app.py",
            (["compare"], "--prZZ=dev"),
            (["compare"], "--prZZ"),
            "--pr",
            {"--profile"},
            ["=", "dev"],
        ),
        (
            "molt compare --pr|=dev app.py",
            (["compare"], "--pr=dev"),
            (["compare", "--pr"], "="),
            "--pr",
            {"--profile"},
            ["dev"],
        ),
        (
            "molt compare --profile=|ZZ app.py",
            (["compare"], "--profile=ZZ"),
            (["compare", "--profile", "="], "ZZ"),
            "",
            set(),
            [],
        ),
        (
            "molt compare --python=/é/蛇/python --pr|=dev app.py",
            (["compare", "--python=/é/蛇/python"], "--pr=dev"),
            (["compare", "--python", "=", "/é/蛇/python", "--pr"], "="),
            "--pr",
            {"--profile"},
            ["dev"],
        ),
        (
            "molt compare --python --pr|ZZ app.py",
            (["compare", "--python"], "--prZZ"),
            (["compare", "--python"], "--prZZ"),
            "--pr",
            set(),
            [],
        ),
        (
            "molt compare app.py --pr|ZZ app.py",
            (["compare", "app.py"], "--prZZ"),
            (["compare", "app.py"], "--prZZ"),
            "--pr",
            set(),
            [],
        ),
        (
            "molt compare -- --pr|ZZ app.py",
            (["compare", "--"], "--prZZ"),
            (["compare", "--"], "--prZZ"),
            "--pr",
            set(),
            [],
        ),
        (
            "molt run app.py --pr|ZZ app.py",
            (["run", "app.py"], "--prZZ"),
            (["run", "app.py"], "--prZZ"),
            "--pr",
            {"--profile"},
            [],
        ),
        (
            "molt compare --python=/é/蛇/python --pr|ZZ app.py",
            (["compare", "--python=/é/蛇/python"], "--prZZ"),
            (["compare", "--python", "=", "/é/蛇/python"], "--prZZ"),
            "--pr",
            {"--profile"},
            [],
        ),
        (
            "molt compare --python=/é/蛇/python --profile=--pr|ZZ app.py",
            (["compare", "--python=/é/蛇/python"], "--profile=--prZZ"),
            (["compare", "--python", "=", "/é/蛇/python", "--profile", "="], "--prZZ"),
            "--pr",
            set(),
            [],
        ),
        (
            "molt compare --python=/é/蛇/python --pr|ZZ=dev app.py",
            (["compare", "--python=/é/蛇/python"], "--prZZ=dev"),
            (["compare", "--python", "=", "/é/蛇/python"], "--prZZ"),
            "--pr",
            {"--profile"},
            ["=", "dev"],
        ),
    ]
    cursor_lines = [record[0].split("|", 1)[0] for record in records]
    actual = _shell_completion_candidates(
        "bash",
        tmp_path,
        script,
        [split if split_completed else whole for _, whole, split, *_ in records],
        bash_lines=[record[0].replace("|", "", 1) for record in records],
        bash_points=cursor_lines,
        bash_prefixes=[record[3] for record in records],
        bash_trailing_words=[
            [*(record[5] if split_completed else []), "app.py"] for record in records
        ],
        bash_wordbreaks=" \t\n\"'@><=;|&(:",
    )
    for record, candidates in zip(records, actual, strict=True):
        expected = record[4]
        if expected:
            assert expected <= candidates, (record[0], candidates)
        else:
            assert candidates == set(), (record[0], candidates)


def test_cli_extension_requires_subcommand() -> None:
    res = _run_cli(["extension"])
    assert res.returncode != 0
    assert "extension_command" in res.stderr


def test_shared_default_home_uses_explicit_windows_environment_not_ambient(
    tmp_path, monkeypatch
):
    from molt import default_paths

    install_module_view(monkeypatch, "sys", sys, default_paths, platform="win32")
    monkeypatch.setenv("LOCALAPPDATA", str(tmp_path / "ambient"))
    selected = {"LOCALAPPDATA": str(tmp_path / "selected")}
    other = {"LOCALAPPDATA": str(tmp_path / "other")}
    assert (
        default_paths._default_molt_home(environ=selected)
        == tmp_path / "selected/Molt/home"
    )
    assert (
        default_paths._default_molt_home(environ=other) == tmp_path / "other/Molt/home"
    )
    assert (
        default_paths._default_molt_home(environ=selected)
        == tmp_path / "selected/Molt/home"
    )
    assert not (tmp_path / "selected").exists()


def test_shared_home_cache_and_bin_expand_only_selected_environment(
    tmp_path, monkeypatch
):
    from molt import default_paths

    key = "USERPROFILE" if os.name == "nt" else "HOME"
    monkeypatch.setenv(key, str(tmp_path / "ambient"))
    selected = tmp_path / "child"
    env = {
        key: str(selected),
        "MOLT_CACHE": "~/cache",
        "MOLT_HOME": "~/home",
        "MOLT_BIN": "~/bin",
    }
    assert default_paths._default_molt_cache(environ=env) == selected / "cache"
    assert default_paths._default_molt_home(environ=env) == selected / "home"
    assert default_paths._default_molt_bin(environ=env) == selected / "bin"
    assert not selected.exists()


@pytest.mark.parametrize(
    "owner,key", [("cache", "MOLT_CACHE"), ("home", "MOLT_HOME"), ("bin", "MOLT_BIN")]
)
def test_default_paths_do_not_expand_unselected_lower_priority_roots(
    tmp_path, owner, key
):
    env = {
        name: "~"
        for name in (
            "HOME",
            "USERPROFILE",
            "MOLT_CACHE",
            "MOLT_HOME",
            "MOLT_BIN",
            "MOLT_EXT_ROOT",
            "XDG_CACHE_HOME",
            "LOCALAPPDATA",
        )
    }
    selected = tmp_path / owner
    env[key] = str(selected)
    assert getattr(DEFAULT_PATHS, "_default_molt_" + owner)(environ=env) == selected
    assert not selected.exists()


def test_explicit_build_cache_does_not_consult_default_cache(tmp_path, monkeypatch):
    monkeypatch.setattr(
        cli_build_output_layout,
        "_default_molt_cache",
        lambda: pytest.fail("explicit cache has priority"),
    )
    assert (
        cli_build_output_layout._resolve_cache_root(tmp_path, "selected")
        == tmp_path / "selected"
    )


@pytest.mark.parametrize("windows", [False, True])
def test_default_cache_does_not_expand_unused_platform_root(
    tmp_path, monkeypatch, windows
):
    install_module_view(
        monkeypatch,
        "sys",
        sys,
        DEFAULT_PATHS,
        platform="win32" if windows else "linux",
    )
    selected_key = "LOCALAPPDATA" if windows else "XDG_CACHE_HOME"
    unused_key = "XDG_CACHE_HOME" if windows else "LOCALAPPDATA"
    env = {
        selected_key: str(tmp_path / "cache"),
        unused_key: "~",
        "HOME": "~",
        "USERPROFILE": "~",
    }
    # An installed compiler: a development checkout bound to an artifact root
    # would select that root's cache before the platform cache home.
    monkeypatch.setattr(DEFAULT_PATHS, "_compiler_checkout", lambda: ())
    DEFAULT_PATHS._default_user_state_cached.cache_clear()
    assert DEFAULT_PATHS._default_molt_cache(
        environ=env, cwd=tmp_path
    ) == tmp_path / "cache" / ("Molt" if windows else "molt")


@pytest.mark.long_pole
def test_cli_imported_syntax_errors_keep_native_identity_and_payload(
    tmp_path: Path,
) -> None:
    _assert_imported_syntax_error_payload(tmp_path, target="native")


def _assert_imported_syntax_error_payload(tmp_path: Path, *, target: str) -> None:
    script, expected_lines = materialize_syntax_error_payload(tmp_path)
    oracle = run_cli_test_process(
        [sys.executable, str(script)],
        cwd=tmp_path,
        env=_base_env(),
        capture_output=True,
        text=True,
        timeout=_cli_timeout(),
    )
    assert oracle.returncode == 0, oracle.stderr
    assert oracle.stderr == ""
    assert len(oracle.stdout.splitlines()) == expected_lines
    # Check both the initial build and repeated CLI execution. The run wrapper
    # may reuse its artifact; serial lowering-cache replay has its own witness.
    for _ in range(2):
        result = _run_cli(syntax_error_run_arguments(script, target=target))
        assert result.returncode == 0, (
            f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}"
        )
        data = json.loads(result.stdout)["data"]
        assert data["returncode"] == 0, data
        assert data.get("stderr", "") == ""
        assert data.get("stdout", "") == oracle.stdout


@pytest.mark.parametrize(
    "argv",
    [
        ["test", "differential", "tests/differential/basic/a.py", "--help"],
        ["test", "tests/test_math.py"],
        ["test", "--suite", "diff", "a.py", "b.py"],
    ],
)
def test_cli_test_refuses_a_selection_its_suite_would_ignore(argv: list[str]) -> None:
    # Before the refusal, each of these ran the whole suite: the dev suite took
    # the path as ignorable and REMAINDER swallowed the files and `--help`.
    result = _run_cli_with_timeout(argv, 60)
    assert result.returncode != 0
    assert "molt diff PATH" in result.stdout + result.stderr


def _image_build(
    toolchain: image_route.Toolchain,
    key: image_route.ToolchainKey,
    directory: Path,
    **fields: object,
) -> tuple[int, dict]:
    """The status and the reply of a build of `app.py` in the directory."""
    request = {
        "toolchain": str(toolchain.receipt),
        "cwd": str(directory),
        "entry": {"script": str(directory / "app.py")},
        "project_root": None,
        "store": str(directory / "store"),
        "build_profile": "dev",
        "stdlib_profile": key.stdlib_profile,
        "output": {"executable": str(directory / "app")},
        **fields,
    }
    done = run_cli_test_process(
        [toolchain.compiler, "--build"],
        input=json.dumps(request),
        env=dict(toolchain.environment),
        capture_output=True,
        text=True,
        timeout=_cli_timeout(),
    )
    return done.returncode, json.loads(done.stdout)


def test_a_reply_says_if_the_build_made_its_library(tmp_path: Path) -> None:
    """Two programs, one library. The step of the toolchain fills the library
    store of the host, so these builds have an empty one."""
    key = image_route.ToolchainKey.select({"MOLT_CAPABILITY_TIER": "none"}, "")
    with image_route.toolchains([key], sys.executable, _base_env(), "dev") as made:
        receipt = json.loads(made[key].receipt.read_bytes())
        receipt["library_store"] = str(tmp_path / "libraries")
        own = tmp_path / "toolchain.json"
        own.write_text(json.dumps(receipt), encoding="utf-8")
        toolchain = dataclasses.replace(made[key], receipt=own)
        for text, outcome in (("print(1)\n", "made"), ("print(2)\n", "found")):
            (tmp_path / "app.py").write_text(text, encoding="utf-8")
            status, reply = _image_build(toolchain, key, tmp_path)
            assert status == 0, reply
            assert reply["image"]["library"]["outcome"] == outcome


def test_the_compiler_reads_a_capabilities_file_and_its_step_reads_none(
    tmp_path: Path,
) -> None:
    """Who has the wrong capabilities decides the status: 1 for a file of the
    program, and 2 for the request. The step of the toolchain is the real one."""
    (tmp_path / "secret").write_text("read", encoding="utf-8")
    (tmp_path / "app.py").write_text(
        "try:\n"
        f"    print(open({str(tmp_path / 'secret')!r}).read())\n"
        "except PermissionError:\n"
        "    print('denied')\n",
        encoding="utf-8",
    )
    project = tmp_path / "project"
    project.mkdir()
    (project / "pyproject.toml").write_text(
        "[tool.molt]\ncapabilities = 'Fs'\n", encoding="utf-8"
    )
    key = image_route.ToolchainKey.select({"MOLT_CAPABILITY_TIER": "none"}, "")
    env = _base_env()

    def build(toolchain: image_route.Toolchain, **fields: object) -> tuple[int, dict]:
        return _image_build(toolchain, key, tmp_path, **fields)

    def said(toolchain: image_route.Toolchain, capabilities: str) -> str:
        status, reply = build(toolchain, capabilities=capabilities)
        assert status == 0, reply
        run = run_cli_test_process(
            [str(tmp_path / "app")],
            cwd=tmp_path,
            env=env,
            capture_output=True,
            text=True,
            timeout=_cli_timeout(),
        )
        assert run.returncode == 0, run.stdout + run.stderr
        return run.stdout.strip()

    with image_route.toolchains([key], sys.executable, env, "dev") as made:
        toolchain = made[key]
        # No file has this name, so it is the name of a grant.
        assert said(toolchain, "rights") == "denied"
        rights = tmp_path / "rights"
        # Linux takes no argument of more than 128 KiB.
        padding = "# a comment\n" * (200 * 1024 // 12)
        rights.write_text(
            f"[capabilities]\nallow = ['fs.read']\n{padding}", encoding="utf-8"
        )
        assert said(toolchain, "rights") == "read"
        (tmp_path / "wrong.toml").write_text("[", encoding="utf-8")
        (tmp_path / "bytes.toml").write_bytes(b"\xff")
        for fields, status, causes, kind in (
            ({"capabilities": "./absent.json"}, 2, "faults", "missing_root"),
            ({"capabilities": "Fs"}, 2, "faults", "capabilities"),
            ({"project_root": str(project)}, 1, "refusals", "capabilities"),
            ({"capabilities": "wrong.toml"}, 1, "refusals", "capabilities"),
            ({"capabilities": "bytes.toml"}, 1, "refusals", "capabilities"),
        ):
            found, reply = build(toolchain, **fields)
            assert found == status, (fields, reply)
            assert [cause["kind"] for cause in reply[causes]] == [kind], (fields, reply)
