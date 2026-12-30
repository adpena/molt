from __future__ import annotations

import os
import sys
from pathlib import Path

import pytest

from tests.process_guard_common import run_guarded_test_process
from molt.process_spawn import forward_command
from molt.python_interpreter import readonly_bytecode_arguments
from molt.process_environment import NameRule, ProcessEnvironment
from tools import venv_exec

ROOT = Path(__file__).resolve().parents[2]


def test_resolve_venv_prefers_explicit_path(tmp_path: Path) -> None:
    root = tmp_path / "repo"
    root.mkdir()
    explicit = tmp_path / "venv"

    assert (
        venv_exec.resolve_venv(repo_root=root, explicit=str(explicit), env={})
        == explicit
    )


def test_resolve_venv_uses_repo_default(tmp_path: Path) -> None:
    root = tmp_path / "repo"
    root.mkdir()

    with pytest.raises(venv_exec.VenvExecError, match="interpreter pin"):
        venv_exec.resolve_venv(repo_root=root, env={})


def test_resolve_venv_follows_the_uv_project_environment(tmp_path: Path) -> None:
    # CI custody syncs the project into UV_PROJECT_ENVIRONMENT outside the
    # checkout; the checkout has no .venv at all.
    root = tmp_path / "repo"
    custody = tmp_path / "custody" / "venv"
    assert (
        venv_exec.resolve_venv(
            repo_root=root, env={"UV_PROJECT_ENVIRONMENT": str(custody)}
        )
        == custody.resolve()
    )
    assert (
        venv_exec.resolve_venv(
            repo_root=root,
            env={
                "UV_PROJECT_ENVIRONMENT": str(custody),
                "MOLT_VENV": str(tmp_path / "m"),
            },
        )
        == (tmp_path / "m").resolve()
    )


def test_resolve_venv_ignores_unrelated_active_virtualenv(tmp_path: Path) -> None:
    root = tmp_path / "repo"
    root.mkdir()
    unrelated = tmp_path / "other-venv"

    with pytest.raises(venv_exec.VenvExecError, match="interpreter pin"):
        venv_exec.resolve_venv(repo_root=root, env={"VIRTUAL_ENV": str(unrelated)})


def test_venv_env_marks_virtualenv_and_prepends_bin(tmp_path: Path) -> None:
    venv = tmp_path / ".venv"
    base_env = {"PATH": os.pathsep.join(["/usr/bin", "/bin"])}

    env = venv_exec.venv_env(venv=venv, env=base_env)

    assert env["VIRTUAL_ENV"] == str(venv)
    assert env["PATH"].split(os.pathsep)[0] == str(venv_exec.venv_bin_dir(venv))
    assert env["PATH"].endswith(base_env["PATH"])
    # Gates must never inherit the host console codec (Windows cp1252 class).
    assert env["PYTHONUTF8"] == "1"
    assert env["PYTHONIOENCODING"] == "utf-8"


@pytest.mark.parametrize("name_rule", [NameRule.EXACT, NameRule.WINDOWS])
@pytest.mark.parametrize("canonical_path", [False, True])
def test_venv_environment_preserves_the_callers_path_name_rule(
    tmp_path, name_rule, canonical_path
):
    values = {"PATH": "canonical path"} if canonical_path else {}
    values["Path"] = "alias path"
    original = ProcessEnvironment(values, rule=name_rule)
    venv = tmp_path / "venv"
    selected = venv_exec.venv_env(venv=venv, env=original)
    previous_path = (
        "alias path"
        if name_rule is NameRule.WINDOWS
        else "canonical path"
        if canonical_path
        else ""
    )
    expected_path = str(venv_exec.venv_bin_dir(venv))
    if previous_path:
        expected_path += os.pathsep + previous_path
    assert selected.rule is name_rule
    assert selected["PATH"] == expected_path
    assert selected["Path"] == (
        "alias path" if name_rule is NameRule.EXACT else expected_path
    )
    assert selected["VIRTUAL_ENV"] == str(venv)
    assert selected["PYTHONUTF8"] == "1"
    assert selected["PYTHONIOENCODING"] == "utf-8"
    assert dict(original) == (
        values
        if name_rule is NameRule.EXACT
        else {"PATH" if canonical_path else "Path": "alias path"}
    )


@pytest.mark.parametrize("name_rule", [NameRule.EXACT, NameRule.WINDOWS])
def test_venv_selector_uses_the_callers_name_rule(tmp_path, name_rule):
    root = tmp_path / "repo"
    selected = tmp_path / "selected"
    environment = ProcessEnvironment({"molt_venv": str(selected)}, rule=name_rule)
    if name_rule is NameRule.EXACT:
        with pytest.raises(venv_exec.VenvExecError, match="interpreter pin"):
            venv_exec.resolve_venv(repo_root=root, env=environment)
    else:
        assert venv_exec.resolve_venv(repo_root=root, env=environment) == selected


@pytest.mark.parametrize("managed", [False, True])
def test_resolve_command_rewrites_python_to_venv_python(
    tmp_path: Path, managed: bool
) -> None:
    venv = tmp_path / ".venv"
    bin_dir = venv_exec.venv_bin_dir(venv)
    bin_dir.mkdir(parents=True)
    python = bin_dir / ("python.exe" if os.name == "nt" else "python3")
    python.write_text("", encoding="utf-8")
    if os.name == "nt":
        python = bin_dir / "python3.exe"
        python.write_text("", encoding="utf-8")

    command = venv_exec.resolve_command(
        ["python3", "-I", "-E", "-m", "pytest"], venv=venv, managed=managed
    )
    # A managed command selects the shared bytecode cache as an option, which
    # -I cannot drop; it writes bytecode there instead of beside the sources.
    expected_prefix = (
        ["-X", f"pycache_prefix={venv.parent / '.bytecode'}"] if managed else []
    )
    assert command == [str(python), *expected_prefix, "-I", "-E", "-m", "pytest"]
    with pytest.raises(venv_exec.VenvExecError, match="alias.*absent"):
        venv_exec.resolve_command(
            ["python4.0", "-c", "pass"], venv=venv, managed=managed
        )


def test_resolve_command_reports_missing_venv_python(tmp_path: Path) -> None:
    missing = tmp_path / ".venv"
    with pytest.raises(
        venv_exec.VenvExecError, match="Python executable alias"
    ) as error:
        venv_exec.resolve_command(["python3", "-m", "pytest"], venv=missing)
    alias = "python3.exe" if os.name == "nt" else "python3"
    assert (
        str(error.value)
        == f"Python executable alias {alias!r} is absent from {missing}"
    )
    assert not missing.exists()


def test_resolve_command_leaves_non_python_command_intact(tmp_path: Path) -> None:
    command = ["cargo", "test"]

    assert venv_exec.resolve_command(command, venv=tmp_path / ".venv") == command


def test_direct_bootstrap_does_not_cache_repository_imports(tmp_path: Path) -> None:
    # Give the bootstrap an empty cache outside the checkout, so a regression
    # can be observed without writing beside any source.
    result = run_guarded_test_process(
        [
            sys.executable,
            "-I",
            "-S",
            "-X",
            f"pycache_prefix={tmp_path}",
            str(ROOT / "tools" / "venv_exec.py"),
            "--help",
        ],
        cwd=ROOT,
        timeout=60,
    )
    assert result.returncode == 0, result.stderr
    assert not list(tmp_path.rglob("import_file.*.pyc"))


def test_bootstrap_binds_this_checkout_under_a_foreign_ambient_environment(
    tmp_path: Path,
) -> None:
    # A worktree nested in a checkout borrows the enclosing `.venv`, whose
    # site startup imports that checkout's `molt` (editable path plus
    # sitecustomize). The launcher must still bind this checkout's package.
    foreign = tmp_path / "foreign-src"
    (foreign / "molt").mkdir(parents=True)
    (foreign / "molt" / "__init__.py").write_text("", encoding="utf-8")
    (foreign / "sitecustomize.py").write_text("import molt\n", encoding="utf-8")
    ambient = tmp_path / "ambient"
    created = run_guarded_test_process(
        [sys.executable, "-I", "-m", "venv", "--without-pip", str(ambient)],
        timeout=120,
    )
    assert created.returncode == 0, created.stderr
    python = ambient / ("Scripts/python.exe" if os.name == "nt" else "bin/python")
    probe = run_guarded_test_process(
        [str(python), "-c", "import site; print(site.getsitepackages()[0])"],
        timeout=60,
    )
    assert probe.returncode == 0, probe.stderr
    Path(probe.stdout.strip(), "foreign.pth").write_text(
        f"{foreign}\n", encoding="utf-8"
    )
    result = run_guarded_test_process(
        [
            str(python),
            "-B",
            str(ROOT / "tools" / "venv_exec.py"),
            "python",
            "-c",
            "print('forwarded')",
        ],
        cwd=ROOT,
        # A caller's PYTHONPATH would bind this checkout before the hooks run.
        env=ProcessEnvironment(os.environ)
        .without(("PYTHONPATH",))
        .updated({"MOLT_VENV": sys.prefix}),
        timeout=120,
    )
    # The bootstrap's import custody refuses any `molt` but this checkout's,
    # so reaching the forwarded command proves which package it bound.
    assert result.returncode == 0, result.stderr
    assert result.stdout == "forwarded\n"


@pytest.mark.parametrize("status", [0, 7])
@pytest.mark.parametrize("borrow", ["argument", "environment"])
def test_wrapped_command_exit_status_propagates(status: int, borrow: str) -> None:
    # On Windows os.exec* exits the caller with 0 at once; the wrapper must
    # still report the wrapped gate's own status on every platform.
    # --venv borrows the runner's environment, so both interpreter starts
    # carry its read-only cache policy explicitly, including under -I.
    startup = readonly_bytecode_arguments(Path(sys.prefix))
    result = run_guarded_test_process(
        [
            sys.executable,
            *startup,
            "-I",
            "-S",
            str(ROOT / "tools" / "venv_exec.py"),
            *(["--venv", sys.prefix] if borrow == "argument" else []),
            "python",
            *startup,
            "-I",
            "-c",
            "import sys; assert sys.dont_write_bytecode; "
            "assert sys.pycache_prefix == sys.argv[1]; "
            "raise SystemExit(int(sys.argv[2]))",
            str(Path(sys.prefix) / "bytecode"),
            str(status),
        ],
        cwd=ROOT,
        env=ProcessEnvironment(os.environ).updated(
            {
                "MOLT_VENV": sys.prefix,
                "UV_PROJECT_ENVIRONMENT": str(ROOT / "not-a-managed-image"),
            }
        ),
        timeout=120,
    )
    assert result.returncode == status, result.stderr


@pytest.mark.skipif(os.name == "nt", reason="POSIX failed exec changes cwd temporarily")
@pytest.mark.parametrize("missing_cwd", [False, True])
def test_forward_command_failed_exec_preserves_caller_state(
    tmp_path: Path, missing_cwd: bool
) -> None:
    child_cwd = tmp_path / "child"
    if not missing_cwd:
        child_cwd.mkdir()
    # Run the real failure boundary in an isolated process; no global cwd or
    # os.exec monkeypatch can interfere with the session's custody threads.
    code = """
import os
from pathlib import Path
import sys
from molt.process_spawn import forward_command
before = Path.cwd()
environment = dict(os.environ)
try:
    forward_command([str(Path(sys.argv[1]) / "missing-command")],
                    cwd=sys.argv[1], env={"FORWARDED_ONLY": "1"})
except FileNotFoundError:
    assert Path.cwd() == before
    assert dict(os.environ) == environment
else:
    raise AssertionError("missing executable or cwd was accepted")
"""
    result = run_guarded_test_process(
        [
            sys.executable,
            *readonly_bytecode_arguments(Path(sys.prefix)),
            "-c",
            code,
            str(child_cwd),
        ],
        cwd=ROOT,
        timeout=60,
    )
    assert result.returncode == 0, result.stderr


@pytest.mark.parametrize("command", ["python --version", b"python --version"])
def test_forward_command_rejects_shell_text(command: str | bytes) -> None:
    with pytest.raises(TypeError, match="typed argv"):
        forward_command(command, env={})  # type: ignore[arg-type]


def test_forward_command_rejects_empty_argv() -> None:
    with pytest.raises(ValueError, match="command is required"):
        forward_command([], env={})


def test_a_managed_environment_puts_only_the_named_checkout_on_the_path(
    tmp_path: Path,
) -> None:
    # HF-969 and HF-1129. A pinned controller enters a sandbox and returns.
    sandbox = tmp_path / "sandbox"
    outer, selected = str(ROOT / "src"), str(sandbox.resolve() / "src")

    def launch(root: Path | None, *paths: str) -> list[str]:
        env = {"PYTHONPATH": os.pathsep.join(paths)}
        named = venv_exec.venv_env(venv=tmp_path, env=env, managed=True, repo_root=root)
        return named["PYTHONPATH"].split(os.pathsep)

    assert launch(None, "inherited") == ["inherited"]
    assert launch(sandbox) == [selected]
    assert launch(sandbox, "inherited") == [selected, "inherited"]
    lane = launch(sandbox, outer, "", selected, "inherited", selected)
    assert lane == [selected, outer, "", "inherited"]
    assert launch(sandbox, *lane) == lane
    assert launch(ROOT, *lane) == [outer, selected, "", "inherited"]
