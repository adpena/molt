from tests.application_entry_support import fixture_application_entries
from molt import compiled_symbols
from molt.cli.build_request import BuildRequest
import ast
from collections import namedtuple
from collections.abc import Mapping, Sequence
from pathlib import Path

import pytest

from molt.compilation_target import TargetKind
from molt.cli.build_output_layout import _runtime_facts_target
from molt.cli import backend_cache_setup as cli_backend_cache_setup
from molt.cli import backend_ir as cli_backend_ir
from molt.cli import build_inputs as cli_build_inputs
from molt.cli import wrapper_build as cli_wrapper_build
from molt.cli.rust_cpu_policy import RustCpuPolicy
from molt.cli import models as cli_models
from molt.cli import output as cli_output
from molt import target_python as molt_target_python
from molt.cli import config_resolution
from molt import target_python_policy

DEFAULT = target_python_policy.DEFAULT_TARGET_PYTHON_SHORT_VERSION


@pytest.mark.parametrize("minor", [13, 14, 15])
def test_newer_target_diagnostic_names_source_and_installed_commands(
    monkeypatch, minor
) -> None:
    from types import SimpleNamespace
    import molt.target_python as target_python

    monkeypatch.setattr(
        target_python,
        "sys",
        SimpleNamespace(
            version_info=namedtuple(
                "HostVersion", "major minor micro releaselevel serial"
            )(3, 12, 15, "final", 0),
            implementation=SimpleNamespace(name="cpython"),
        ),
    )
    target = target_python.TargetPythonVersion(3, minor, 0)
    # Source the older frontend parses compiles for the newer target.
    tree = target_python._parse_source_for_target("print(1)", target_python=target)
    assert isinstance(tree.body[0], ast.Expr)
    # Source it cannot parse keeps the parser's message and location and names
    # the frontend the target needs.
    with pytest.raises(SyntaxError) as failure:
        target_python._parse_source_for_target(
            "x = 1\ndef f(:\n", filename="probe.py", target_python=target
        )
    message = str(failure.value)
    assert failure.value.filename == "probe.py"
    assert failure.value.lineno == 2
    assert f"the Python 3.12 frontend cannot parse Python 3.{minor} syntax" in message
    assert (
        f"uv run --python 3.{minor} molt build <source> --python-version 3.{minor}"
        in message
    )
    assert f"set PYTHON to a CPython 3.{minor}+ executable" in message
    assert "molt setup --install-cli-dependencies" in message
    assert "retry `molt build`" in message


def test_target_python_without_configuration_uses_the_default_target(
    tmp_path: Path,
) -> None:
    target = config_resolution._resolve_target_python_version(
        explicit=None, build_config=None, project_root=tmp_path
    )
    assert target.short == target_python_policy.DEFAULT_TARGET_PYTHON_SHORT_VERSION


@pytest.mark.parametrize(
    ("requires_python", "expected"),
    [
        # The default target serves whenever the project admits it.
        (">=3.12", DEFAULT),
        (">=3.12,!=3.14.0", DEFAULT),
        # Otherwise the newest admitted target the project admits.
        (">=3.13", "3.15"),
        (">=3.13,<3.15", "3.14"),
        ("==3.13.*", "3.13"),
    ],
)
def test_target_python_is_the_default_or_newest_target_requires_python_admits(
    tmp_path: Path, requires_python: str, expected: str
) -> None:
    (tmp_path / "pyproject.toml").write_text(
        f'[project]\nname = "sample"\nrequires-python = "{requires_python}"\n',
        encoding="utf-8",
    )

    target = config_resolution._resolve_target_python_version(
        explicit=None,
        build_config=None,
        project_root=tmp_path,
    )

    assert target.short == expected


def test_target_python_cli_overrides_project_requires_python(tmp_path: Path) -> None:
    (tmp_path / "pyproject.toml").write_text(
        '[project]\nname = "sample"\nrequires-python = ">=3.12,<3.15"\n',
        encoding="utf-8",
    )

    target = config_resolution._resolve_target_python_version(
        explicit="3.13",
        build_config=None,
        project_root=tmp_path,
    )

    assert target.short == "3.13"


def test_target_python_build_config_overrides_project_requires_python(
    tmp_path: Path,
) -> None:
    (tmp_path / "pyproject.toml").write_text(
        '[project]\nname = "sample"\nrequires-python = ">=3.12,<3.15"\n',
        encoding="utf-8",
    )

    target = config_resolution._resolve_target_python_version(
        explicit=None,
        build_config={"python-version": "3.14"},
        project_root=tmp_path,
    )

    assert target.short == "3.14"


def test_target_python_rejects_invalid_pyproject_toml(tmp_path: Path) -> None:
    (tmp_path / "pyproject.toml").write_text(
        '[project]\nname = "sample"\nrequires-python = ">=3.12"\nbroken =\n',
        encoding="utf-8",
    )

    with pytest.raises(ValueError, match="invalid pyproject.toml"):
        config_resolution._resolve_target_python_version(
            explicit=None,
            build_config=None,
            project_root=tmp_path,
        )


def test_target_python_rejects_non_string_project_requires_python(
    tmp_path: Path,
) -> None:
    (tmp_path / "pyproject.toml").write_text(
        '[project]\nname = "sample"\nrequires-python = 3.12\n', encoding="utf-8"
    )

    with pytest.raises(ValueError, match="project.requires-python"):
        config_resolution._resolve_target_python_version(
            explicit=None,
            build_config=None,
            project_root=tmp_path,
        )


def test_target_python_rejects_non_string_build_config_version(
    tmp_path: Path,
) -> None:
    with pytest.raises(ValueError, match="python-version"):
        config_resolution._resolve_target_python_version(
            explicit=None,
            build_config={"python-version": 3.14},
            project_root=tmp_path,
        )


def test_target_python_rejects_empty_build_config_version(tmp_path: Path) -> None:
    with pytest.raises(ValueError, match="python-version"):
        config_resolution._resolve_target_python_version(
            explicit=None,
            build_config={"python-version": "  "},
            project_root=tmp_path,
        )


def test_target_python_micro_release_selects_minor_line() -> None:
    target = molt_target_python._parse_target_python_version("3.14.4")

    assert target.short == "3.14"


def test_project_patch_requirement_uses_the_selected_source_release() -> None:
    target = molt_target_python._parse_target_python_version("3.12")
    assert (
        config_resolution._target_python_from_requires_python(
            f">={target.short}.{target.micro},<3.13"
        )
        == target
    )
    with pytest.raises(ValueError, match="does not admit"):
        config_resolution._target_python_from_requires_python(
            f">{target.short}.{target.micro},<3.13"
        )


def test_target_python_rejects_unsupported_project_floor(tmp_path: Path) -> None:
    (tmp_path / "pyproject.toml").write_text(
        '[project]\nname = "sample"\nrequires-python = ">=3.16"\n', encoding="utf-8"
    )

    with pytest.raises(ValueError, match="does not admit"):
        config_resolution._resolve_target_python_version(
            explicit=None,
            build_config=None,
            project_root=tmp_path,
        )


def test_wrapper_build_entry_uses_python_version_build_arg(tmp_path: Path) -> None:
    source_path = tmp_path / "main.py"
    source_path.write_text("print('ok')\n", encoding="utf-8")

    entry, error = cli_build_inputs._resolve_wrapper_build_entry(
        file_path=str(source_path),
        module=None,
        project_root=tmp_path,
        json_output=True,
        command="run",
        build_args=["--python-version", "3.12"],
    )

    assert error is None
    assert entry is not None
    assert entry.target_python.short == "3.12"


def test_wrapper_target_python_reads_build_arg_without_host_parse(
    tmp_path: Path,
) -> None:
    from molt.cli.build_request_resolution import resolve_build_arguments

    request = resolve_build_arguments(
        ["--python-version", "3.14"],
        project_root=tmp_path,
        file_path=None,
        module=None,
        env={},
    )
    assert request.python_version == "3.14"


def test_backend_cache_variant_changes_with_target_python() -> None:
    common = dict(
        profile="dev",
        runtime_cargo="dev-fast",
        backend_cargo="dev-fast",
        emit="bin",
        stdlib_split=False,
        codegen_env="codegen=v1",
        linked=False,
    )

    py312 = cli_backend_cache_setup._build_cache_variant(
        **common,
        target_python=molt_target_python._SUPPORTED_TARGET_PYTHON_BY_SHORT["3.12"],
    )
    py314 = cli_backend_cache_setup._build_cache_variant(
        **common,
        target_python=molt_target_python._SUPPORTED_TARGET_PYTHON_BY_SHORT["3.14"],
    )

    assert py312 != py314
    assert "target_python=py312" in py312
    assert "target_python=py314" in py314


def test_wrapper_cache_manifest_input_changes_with_target_python(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    source_path = tmp_path / "main.py"
    source_path.write_text("print('ok')\n", encoding="utf-8")
    captured_targets: list[str] = []

    def dependency_fingerprints(*, resolved_build_entry, **_kwargs):
        captured_targets.append(resolved_build_entry.target_python.tag)
        return [], {"image": {}}

    # This witnesses version propagation into the real cache input, not a
    # cross-version parse or a cold scan of the complete stdlib/tooling closure.
    # The real closure consumer has its own binary-image integration witnesses.
    monkeypatch.setattr(
        cli_wrapper_build,
        "_wrapper_build_dependency_fingerprints",
        dependency_fingerprints,
    )

    def runtime_fingerprint(
        *,
        env: Mapping[str, str] | None,
        backend_features: Sequence[str] | None,
        rust_cpu: RustCpuPolicy,
        include_runtime_sources: bool = True,
    ) -> str:
        assert env == {}
        # `run` builds the release profile, whose default backend is LLVM.
        assert backend_features == ("native-backend", "llvm")
        assert rust_cpu is RustCpuPolicy.BASELINE
        assert include_runtime_sources
        return "runtime"

    monkeypatch.setattr(cli_wrapper_build, "_cache_fingerprint", runtime_fingerprint)
    monkeypatch.setattr(
        cli_wrapper_build, "_cache_tooling_fingerprint", lambda: "frontend"
    )
    monkeypatch.setattr(
        cli_build_inputs,
        "_parse_source_for_target",
        lambda source, *, filename, target_python: ast.parse(
            source,
            filename=filename,
        ),
    )

    entry312, error312 = cli_build_inputs._resolve_wrapper_build_entry(
        file_path=str(source_path),
        module=None,
        project_root=tmp_path,
        json_output=True,
        command="run",
        build_args=["--python-version", "3.12"],
    )
    entry314, error314 = cli_build_inputs._resolve_wrapper_build_entry(
        file_path=str(source_path),
        module=None,
        project_root=tmp_path,
        json_output=True,
        command="run",
        build_args=["--python-version", "3.14"],
    )

    assert error312 is None
    assert error314 is None
    assert entry312 is not None
    assert entry314 is not None

    payload312, key312 = cli_wrapper_build._wrapper_build_cache_input(
        request=BuildRequest(
            file_path=None,
            stdlib_profile="auto",
            python_version=entry312.target_python.short,
        ),
        resolved_build_entry=entry312,
        build_args=["--python-version", "3.12"],
        env={},
        project_root=tmp_path,
    ) or ({}, "")
    payload314, key314 = cli_wrapper_build._wrapper_build_cache_input(
        request=BuildRequest(
            file_path=None,
            stdlib_profile="auto",
            python_version=entry314.target_python.short,
        ),
        resolved_build_entry=entry314,
        build_args=["--python-version", "3.14"],
        env={},
        project_root=tmp_path,
    ) or ({}, "")

    assert payload312["target_python"] == "py312"
    assert payload314["target_python"] == "py314"
    assert captured_targets == ["py312", "py314"]
    assert key312 != key314


def test_wrapper_cache_key_binds_the_child_build_rust_cpu_policy(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    source_path = tmp_path / "main.py"
    source_path.write_text("print('ok')\n", encoding="utf-8")
    monkeypatch.setattr(
        cli_wrapper_build,
        "_wrapper_build_dependency_fingerprints",
        lambda **_kwargs: ([], {"image": {}}),
    )
    policies: list[RustCpuPolicy] = []

    def runtime_fingerprint(
        *,
        env: Mapping[str, str] | None,
        backend_features: Sequence[str] | None,
        rust_cpu: RustCpuPolicy,
        include_runtime_sources: bool = True,
    ) -> str:
        assert include_runtime_sources
        policies.append(rust_cpu)
        return f"runtime-{rust_cpu.value}"

    monkeypatch.setattr(cli_wrapper_build, "_cache_fingerprint", runtime_fingerprint)
    monkeypatch.setattr(
        cli_wrapper_build, "_cache_tooling_fingerprint", lambda: "frontend"
    )
    monkeypatch.setattr(
        cli_build_inputs,
        "_parse_source_for_target",
        lambda source, *, filename, target_python: ast.parse(source, filename=filename),
    )

    def key(env: dict[str, str], build_args: list[str]) -> str | None:
        entry, error = cli_build_inputs._resolve_wrapper_build_entry(
            file_path=str(source_path),
            module=None,
            project_root=tmp_path,
            json_output=True,
            command="run",
            build_args=build_args,
        )
        assert error is None and entry is not None
        from molt.cli.build_request_resolution import resolve_build_arguments

        cache_input = cli_wrapper_build._wrapper_build_cache_input(
            request=resolve_build_arguments(
                build_args,
                file_path=str(source_path),
                module=None,
                project_root=tmp_path,
                env=env,
            ),
            resolved_build_entry=entry,
            build_args=build_args,
            env=env,
            project_root=tmp_path,
        )
        return None if cache_input is None else cache_input[1]

    native_arch = {"MOLT_PERF_PROFILE": "native-arch"}
    baseline = key({}, [])
    native = key(native_arch, [])
    llvm = key(native_arch, ["--target", "llvm"])

    # The child build compiles a host-CPU runtime under native-arch, so its
    # cached binary must never answer a baseline request (HF-60).
    assert policies == [
        RustCpuPolicy.BASELINE,
        RustCpuPolicy.NATIVE,
        RustCpuPolicy.NATIVE,
    ]
    assert baseline is not None and native is not None and baseline != native
    assert llvm is not None
    # The child rejects an unknown value before it builds; nothing is cached.
    assert key({"MOLT_PERF_PROFILE": "native"}, []) is None


def test_backend_ir_bootstraps_target_python_without_sys_import(tmp_path: Path) -> None:
    source_path = tmp_path / "main.py"
    source_path.write_text("print('ok')\n", encoding="utf-8")
    entry_init = compiled_symbols.module_init_symbol("__main__")
    integration_state = cli_models._FrontendIntegrationState(
        functions=[
            {
                "name": entry_init,
                "params": [],
                "return_abi": "void",
                "ops": [{"kind": "ret_void"}],
            }
        ],
        known_classes={},
    )
    prepared, error = cli_backend_ir._prepare_backend_ir(
        publish_application_entries=lambda plan: fixture_application_entries(
            tmp_path, plan, 13
        ),
        validate_inputs=lambda: None,
        entry_module="__main__",
        module_graph={"__main__": source_path},
        logical_source_path_by_module={"__main__": str(source_path)},
        namespace_portions_by_module={},
        known_modules={"__main__"},
        stdlib_allowlist=set(),
        integration_state=integration_state,
        fail=cli_output.fail,
        json_output=True,
        module_order=["__main__"],
        runtime_import_dispatch_roots=set(),
        spawn_enabled=False,
        pgo_profile_summary=None,
        runtime_feedback_summary=None,
        emit_ir_path=None,
        target_python=molt_target_python._SUPPORTED_TARGET_PYTHON_BY_SHORT["3.13"],
        module_source_role_by_module={
            name: "user" for name in {"__main__": source_path}
        },
        facts_target=_runtime_facts_target(TargetKind.NATIVE),
    )

    assert error is None
    assert prepared is not None
    main_ops = next(
        func["ops"] for func in prepared.ir["functions"] if func["name"] == "molt_main"
    )
    set_version_calls = [
        op
        for op in main_ops
        if op.get("kind") == "call" and op.get("s_value") == "molt_sys_set_version_info"
    ]
    assert len(set_version_calls) == 1


@pytest.mark.parametrize(
    "version,supported",
    [
        ((3, 11, 9), False),
        ((3, 12, 0), True),
        ((3, 13, 0), True),
        ((3, 14, 0), False),
        ((3, 14, 1), True),
        ((3, 14, 8), True),
        ((3, 15, 0), True),
    ],
)
def test_compiler_host_capability_matches_package_admission(version, supported):
    import tomllib
    from packaging.specifiers import SpecifierSet
    from molt.host_python import frontend_python_supported
    from molt.target_python import _parse_target_python_version

    root = Path(__file__).resolve().parents[2]
    metadata = tomllib.loads((root / "pyproject.toml").read_text(encoding="utf-8"))
    spec = metadata["project"]["requires-python"]
    assert SpecifierSet(spec).contains(".".join(map(str, version))) is supported
    assert frontend_python_supported(version, implementation="cpython") is supported
    assert not frontend_python_supported(version, implementation="pypy")
    # The excluded compiler host patch does not remove the Python 3.14 target.
    assert _parse_target_python_version("3.14").feature_version == (3, 14)


def test_defective_compiler_host_refuses_before_user_source_parse(monkeypatch):
    from types import SimpleNamespace
    import molt.host_python as host_python
    import molt.target_python as target_python
    from molt.frontend import compile_to_tir, SimpleTIRGenerator

    monkeypatch.setattr(
        host_python,
        "sys",
        SimpleNamespace(
            version_info=(3, 14, 0),
            implementation=SimpleNamespace(name="cpython"),
            executable="/opt/python3.14",
        ),
    )
    # Invalid source would raise SyntaxError if parsing were reached.
    for compile_source in (
        lambda: compile_to_tir("this is not valid Python!"),
        lambda: target_python._parse_source_for_target(
            "this is not valid Python!",
            target_python=target_python.TargetPythonVersion(3, 12, 0),
        ),
        SimpleTIRGenerator,
    ):
        with pytest.raises(RuntimeError, match=r"3\.14\.1\+"):
            compile_source()


def test_defective_compiler_host_cli_refuses_before_dispatch(monkeypatch, capsys):
    from types import SimpleNamespace
    import molt.host_python as host_python
    from molt.cli import entrypoint

    monkeypatch.setattr(
        host_python,
        "sys",
        SimpleNamespace(
            version_info=(3, 14, 0),
            implementation=SimpleNamespace(name="cpython"),
            executable="/opt/python3.14",
        ),
    )

    def unexpected_dispatch():
        raise AssertionError("unsupported host entered argument dispatch")

    monkeypatch.setattr(entrypoint, "_build_entrypoint_parser", unexpected_dispatch)
    assert entrypoint.main(build_fn=lambda _request: 0) == 2
    assert "3.14.1+" in capsys.readouterr().err


# Everything Python loads for `molt` / `python -m molt.cli` before the host check.
_HOST_CHECK_PRELUDE = (
    "src/molt/__init__.py",
    "src/molt/__main__.py",
    "src/molt/cli/__init__.py",
    "src/molt/cli/__main__.py",
    "src/molt/host_python.py",
    "src/sitecustomize.py",
)


@pytest.mark.parametrize("relative", _HOST_CHECK_PRELUDE)
def test_host_check_prelude_parses_on_old_pythons(relative: str) -> None:
    """HF-759: an old interpreter must reach the check, not a SyntaxError."""
    root = Path(__file__).resolve().parents[2]
    ast.parse((root / relative).read_text(encoding="utf-8"), feature_version=(3, 7))


def test_unsupported_interpreter_names_itself_and_the_uv_fix() -> None:
    """HF-759: Xcode's 3.9 once failed on ``typing.Never`` with no hint of the cause."""
    import os
    import sys

    from tests.process_guard_common import run_guarded_test_process

    root = Path(__file__).resolve().parents[2]
    # The child claims to be 3.9.6 and, like an old interpreter, cannot import
    # any Molt module outside the prelude. -S keeps sitecustomize from
    # preloading them. Only a check that runs first can name the cause.
    probe = (
        "import importlib.abc, runpy, sys\n"
        "prelude = {'molt', 'molt.cli', 'molt.cli.__main__', 'molt.host_python'}\n"
        "class OldPython(importlib.abc.MetaPathFinder):\n"
        "    def find_spec(self, name, path=None, target=None):\n"
        "        if name.startswith('molt.') and name not in prelude:\n"
        "            raise ImportError(name + ' needs a newer Python')\n"
        "sys.meta_path.insert(0, OldPython())\n"
        "sys.version_info = (3, 9, 6, 'final', 0)\n"
        "runpy.run_module('molt.cli', run_name='__main__', alter_sys=True)\n"
    )
    completed = run_guarded_test_process(
        [sys.executable, "-S", "-c", probe, "--help"],
        cwd=root,
        env={**os.environ, "PYTHONPATH": str(root / "src")},
        timeout=60,
    )
    assert completed.returncode == 2, completed.stderr
    assert completed.stdout == ""
    assert "Traceback" not in completed.stderr
    assert completed.stderr.startswith(
        "molt: error: Molt requires CPython 3.12+ (Python 3.14 requires 3.14.1+), "
        f"but this process runs cpython 3.9.6 ({sys.executable})."
    )
    assert "`uv run molt ...`" in completed.stderr


@pytest.mark.parametrize(
    "source",
    [
        "[*x for x in ((1,),)]",
        "{*x for x in ((1,),)}",
        "{**x for x in ({1: 2},)}",
        "(*x for x in ((1,),))",
    ],
)
@pytest.mark.parametrize("minor", [12, 13, 14])
def test_pep798_syntax_obeys_selected_target(source: str, minor: int) -> None:
    import sys

    if sys.version_info < (3, 15):
        pytest.skip("requires the CPython 3.15 parser that admits PEP 798")
    # CPython's best-effort feature_version admits this syntax on 3.15.
    ast.parse(source, feature_version=(3, minor))
    with pytest.raises(SyntaxError, match="unpacking cannot be used"):
        molt_target_python._parse_source_for_target(
            source,
            filename="unpacking.py",
            target_python=molt_target_python.TargetPythonVersion(3, minor, 0),
        )
    control = molt_target_python._parse_source_for_target(
        "[x for x in (1, 2)]",
        target_python=molt_target_python.TargetPythonVersion(3, minor, 0),
    )
    assert isinstance(control.body[0].value, ast.ListComp)


@pytest.mark.parametrize("source", ["lazy import os", "lazy from os import path"])
@pytest.mark.parametrize("minor", [12, 13, 14])
def test_lazy_import_syntax_obeys_selected_target(source: str, minor: int) -> None:
    import sys

    if sys.version_info < (3, 15):
        pytest.skip("requires the CPython 3.15 parser that admits PEP 810")
    for text in (source, "if False:\n    " + source):
        # Independent parser evidence: feature_version alone admits both forms.
        tree = ast.parse(text, feature_version=(3, minor))
        assert any(getattr(node, "is_lazy", 0) == 1 for node in ast.walk(tree))
        with pytest.raises(
            SyntaxError, match="lazy imports require Python 3.15"
        ) as error:
            molt_target_python._parse_source_for_target(
                text,
                filename="lazy_import.py",
                target_python=molt_target_python.TargetPythonVersion(3, minor, 0),
            )
        assert error.value.filename == "lazy_import.py"
        assert error.value.lineno == (2 if text.startswith("if") else 1)
    control = molt_target_python._parse_source_for_target(
        "import os as lazy\nfrom os import path",
        target_python=molt_target_python.TargetPythonVersion(3, minor, 0),
    )
    assert [type(node) for node in control.body] == [ast.Import, ast.ImportFrom]
