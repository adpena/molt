from __future__ import annotations

import inspect
import json
import os
import sys
from collections.abc import Sequence
from pathlib import Path

import pytest

import molt.cli as cli
from molt.cli import frontend_pipeline, module_resolution, module_source, typecheck
from molt.cli.output import CliFailure
from molt.type_facts import TypeHintPolicy
from tests.process_guard_common import install_module_view, run_custody_subject_process
from tests.python_environment_test_support import create_test_venv


def test_cli_typecheck_authority_is_single_home() -> None:
    for name in ("_collect_py_files", "_run_ty_check", "check"):
        assert hasattr(typecheck, name)
        assert not hasattr(cli, name)
        assert f"def {name}(" not in inspect.getsource(cli)


def _prepare(
    source: Path,
    *,
    policy: TypeHintPolicy = "check",
    is_wasm: bool = False,
    facts_path: Path | None = None,
) -> tuple[
    frontend_pipeline._PreparedFrontendLoweringConfig | None,
    CliFailure | None,
    list[str],
    dict[str, object],
]:
    warnings: list[str] = []
    details: dict[str, object] = {}
    config, failure = frontend_pipeline._prepare_frontend_lowering_config(
        stdlib_root=module_resolution._stdlib_root_path(),
        type_facts_path=str(facts_path) if facts_path is not None else None,
        type_hint_policy=policy,
        module_graph={"entry": source},
        source_path=source,
        json_output=True,
        warnings=warnings,
        module_deps={"entry": set()},
        module_dep_closures={"entry": frozenset()},
        has_back_edges=False,
        known_modules={"entry"},
        direct_call_modules={"entry"},
        known_func_defaults={},
        known_func_kinds={},
        native_callable_exports={},
        entry_module="entry",
        entry_execution_kind="script",
        namespace_portions_by_module={},
        module_source_catalog=module_source._build_module_source_catalog(
            {"entry": source},
            module_sources={"entry": source.read_text(encoding="utf-8")},
        ),
        frontend_parallel_details=details,
        frontend_phase_timeout=None,
        scan_authority=None,
    )
    return config, failure, warnings, details


@pytest.mark.parametrize("policy", ["check", "ignore"])
@pytest.mark.parametrize("is_wasm", [False, True])
def test_build_keeps_source_annotations_without_running_a_checker(
    tmp_path, monkeypatch, policy, is_wasm
) -> None:
    source = tmp_path / "entry.py"
    source.write_text(
        "def f(x: int):\n    y = 1\n    y = 'text'\n    return y\n", encoding="utf-8"
    )

    def unexpected_check(*args, **kwargs):
        pytest.fail("ordinary compilation must not consult an ambient checker")

    monkeypatch.setattr(typecheck, "_run_ty_check", unexpected_check)
    config, failure, warnings, _ = _prepare(source, policy=policy, is_wasm=is_wasm)
    assert failure is None
    assert config is not None
    assert config.type_facts is None
    assert warnings == []


def test_trusted_build_revalidates_external_environment_and_reports_failure(
    tmp_path, monkeypatch, capsys
) -> None:
    source = tmp_path / "entry.py"
    source.write_text("value: int = 1\n", encoding="utf-8")
    outcomes = iter([(True, ""), (False, "dependency annotation changed")])
    monkeypatch.setattr(typecheck, "_run_ty_check", lambda _: next(outcomes))
    config, failure, _, details = _prepare(source, policy="trust")
    assert failure is None and config is not None
    assert config.type_facts is None
    timings = details["pipeline_stage_ms"]
    assert isinstance(timings, dict) and "validate_type_hints" in timings
    config, failure, _, _ = _prepare(source, policy="trust")
    assert config is None and failure is not None
    assert "dependency annotation changed" in capsys.readouterr().out


def test_type_fact_export_never_promotes_assignments_to_scope_wide_types(tmp_path):
    source = tmp_path / "entry.py"
    source.write_text(
        "value = 1\nvalue = 'changed'\nannotated: int = 3\n"
        "def f(flag, declared: int):\n"
        "    local = []\n"
        "    if flag:\n        local = {'key': 1}\n"
        "    annotated_local: int = 4\n"
        "    return local\n",
        encoding="utf-8",
    )
    for trust in ("guarded", "trusted"):
        module = typecheck.collect_type_facts_from_paths([source], trust).modules[
            "entry"
        ]
        assert set(module.globals) == {"annotated"}
        assert set(module.functions["f"].params) == {"declared"}
        assert set(module.functions["f"].locals) == {"annotated_local"}


@pytest.mark.parametrize("ty_ok", [False, True])
def test_check_exports_the_same_guarded_annotations_regardless_of_validation(
    tmp_path, monkeypatch, ty_ok
) -> None:
    source = tmp_path / "entry.py"
    source.write_text("annotated: int = 1\nunannotated = 2\n", encoding="utf-8")
    output = tmp_path / "facts.json"
    monkeypatch.setattr(typecheck, "_run_ty_check", lambda _: (ty_ok, "diagnostic"))
    assert (
        typecheck.check(
            str(source),
            str(output),
            strict=False,
            deterministic=False,
            json_output=True,
        )
        == 0
    )
    facts = json.loads(output.read_text(encoding="utf-8"))
    assert facts["modules"]["entry"]["globals"] == {
        "annotated": {"type": "int", "trust": "guarded"}
    }
    assert facts["tool"] == "molt-check"


@pytest.mark.parametrize("diagnostic", ["", "entry.py:1:8: error[invalid-assignment]"])
def test_failed_strict_check_preserves_diagnostic_and_previous_facts(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    diagnostic: str,
) -> None:
    source = tmp_path / "entry.py"
    source.write_text("value: int = 1\n", encoding="utf-8")
    output = tmp_path / "facts.json"
    output.write_text("previous artifact\n", encoding="utf-8")
    monkeypatch.setattr(
        typecheck, "_run_ty_check", lambda _, **kwargs: (False, diagnostic)
    )
    assert (
        typecheck.check(
            str(source), str(output), strict=True, deterministic=False, json_output=True
        )
        != 0
    )
    error = json.loads(capsys.readouterr().out)["errors"]
    expected = "ty check failed; refusing strict type facts."
    assert error == [f"{expected}\n{diagnostic}" if diagnostic else expected]
    assert output.read_text(encoding="utf-8") == "previous artifact\n"


def test_strict_check_validates_excluded_sources_before_export(tmp_path: Path) -> None:
    (tmp_path / "pyproject.toml").write_text(
        '[tool.ty.src]\nexclude = ["ignored.py"]\n', encoding="utf-8"
    )
    (tmp_path / "included.py").write_text("value: int = 7\n", encoding="utf-8")
    excluded = tmp_path / "ignored.py"
    excluded.write_text('value: int = "broken"\n', encoding="utf-8")
    output = tmp_path / "facts.json"
    output.write_bytes(b"previous artifact")
    for target in (tmp_path, excluded):
        assert (
            typecheck.check(str(target), str(output), strict=True, deterministic=False)
            != 0
        )
        assert output.read_bytes() == b"previous artifact"
    excluded.write_text("value: int = 8\n", encoding="utf-8")
    assert (
        typecheck.check(str(tmp_path), str(output), strict=True, deterministic=False)
        == 0
    )
    assert set(json.loads(output.read_bytes())["modules"]) == {"included", "ignored"}


def test_strict_check_rejects_source_changed_during_validation(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    source = tmp_path / "entry.py"
    source.write_text("value: int = 1\n", encoding="utf-8")
    output = tmp_path / "facts.json"
    output.write_bytes(b"previous artifact")

    def change_source(target: Path, *, sources: Sequence[Path]) -> tuple[bool, str]:
        assert target == source and list(sources) == [source]
        source.write_text('value: int = "changed"\n', encoding="utf-8")
        return True, ""

    monkeypatch.setattr(typecheck, "_run_ty_check", change_source)
    assert (
        typecheck.check(str(source), str(output), strict=True, deterministic=False) != 0
    )
    assert output.read_bytes() == b"previous artifact"


def test_explicit_checker_cannot_import_a_project_shadow(tmp_path, monkeypatch):
    source = tmp_path / "entry.py"
    source.write_text("value: int = 1\n", encoding="utf-8")
    marker = tmp_path / "executed"
    (tmp_path / "ty.py").write_text(
        f"from pathlib import Path\nPath({str(marker)!r}).write_text('shadow')\n"
        "raise RuntimeError('project ty module executed')\n",
        encoding="utf-8",
    )
    monkeypatch.chdir(tmp_path)
    monkeypatch.setenv("PYTHONPATH", str(tmp_path))
    monkeypatch.setenv("MOLT_TY_TIMEOUT", "30")
    ok, diagnostics = typecheck._run_ty_check(source)
    assert ok, diagnostics
    assert not marker.exists()


@pytest.mark.parametrize("remove_no_bytecode_flag", [False, True])
def test_checker_startup_preserves_disposable_site_sources(
    tmp_path, monkeypatch, remove_no_bytecode_flag
):
    """Observe real site imports; -I ignores both inherited cache controls."""
    environment = tmp_path / "environment"
    executable = create_test_venv(environment)
    site = environment / (
        "Lib/site-packages"
        if os.name == "nt"
        else f"lib/python{sys.version_info.major}.{sys.version_info.minor}/site-packages"
    )
    (site / "readonly_startup.py").write_text("value = 173\n", encoding="utf-8")
    (site / "readonly_startup.pth").write_text(
        "import readonly_startup\n", encoding="utf-8"
    )
    before = {
        path.name: (path.read_bytes(), path.stat().st_mtime_ns)
        for path in site.iterdir()
    }
    install_module_view(monkeypatch, "sys", sys, typecheck, executable=str(executable))
    monkeypatch.setenv("PYTHONDONTWRITEBYTECODE", "1")
    monkeypatch.setenv("PYTHONPYCACHEPREFIX", str(tmp_path / "external-cache"))

    def run_startup(command, **_kwargs):
        # Keep the production interpreter options; the checker payload is not
        # installed in this disposable environment. Site runs before -c too.
        prefix = command[: command.index("-m")]
        if remove_no_bytecode_flag:
            prefix = [argument for argument in prefix if argument != "-B"]
        return run_custody_subject_process(
            [*prefix, "-c", "import sys; print(sys.flags.isolated)"],
            env=os.environ.copy(),
            capture_output=True,
            text=True,
            check=False,
            timeout=10,
        )

    monkeypatch.setattr(typecheck, "_run_completed_command", run_startup)
    ok, output = typecheck._run_ty_check(tmp_path / "entry.py")
    assert ok and output == "1"
    assert bool(list(site.rglob("*.pyc"))) is remove_no_bytecode_flag
    assert {
        path.name: (path.read_bytes(), path.stat().st_mtime_ns)
        for path in site.iterdir()
        if path.is_file()
    } == before


def test_package_fact_names_match_lowering_across_shared_basenames(
    tmp_path: Path,
) -> None:
    """Regular and namespace packages can each own a model.py."""
    from molt.type_facts import load_type_facts, write_type_facts

    src = tmp_path / "src"
    (tmp_path / "pyproject.toml").write_text(
        "[project]\nname='example'\nversion='0'\n", encoding="utf-8"
    )
    for name, hint in (("left", "int"), ("right", "str")):
        package = src / name
        package.mkdir(parents=True)
        if name == "left":
            (package / "__init__.py").write_text(
                "token: bytes = b''\n", encoding="utf-8"
            )
        (package / "model.py").write_text(
            f"def read(value: {hint}, /, *, fallback: {hint}) -> {hint}:\n"
            "    return value\n",
            encoding="utf-8",
        )

    facts = typecheck.collect_type_facts_from_paths(
        src.rglob("*.py"), "trusted", project_root=tmp_path
    )
    artifact = tmp_path / "facts.json"
    write_type_facts(artifact, facts)
    loaded = load_type_facts(artifact)
    assert set(loaded.modules) == {"left", "left.model", "right.model"}
    assert loaded.hints_for_globals("left", "trust") == {"token": "bytes"}
    for module, hint in (("left.model", "int"), ("right.model", "str")):
        assert loaded.hints_for_function(module, "read", "trust") == {
            "value": hint,
            "fallback": hint,
        }


@pytest.mark.parametrize("module_name", ["café", "s\udcff"])
def test_type_fact_export_preserves_json_names_and_sorted_fields(
    tmp_path: Path, module_name: str
) -> None:
    from molt.type_facts import Fact, TypeFacts, write_type_facts

    facts = TypeFacts()
    module = facts.module(module_name)
    module.globals["z"] = Fact("str")
    module.globals["a"] = Fact("int")
    artifact = tmp_path / "facts.json"
    write_type_facts(artifact, facts)
    data = artifact.read_bytes()
    assert data.endswith(b"\n")
    value = json.loads(data)
    assert value == facts.to_dict()
    assert list(value["modules"][module_name]["globals"]) == ["a", "z"]


def test_type_fact_decoder_preserves_v1_defaults_and_rejects_unknown_schema(
    tmp_path: Path,
) -> None:
    from molt.type_facts import load_type_facts

    path = tmp_path / "facts.json"
    path.write_text(
        '{"modules":{"sample":{"globals":{"x":{"type":"int"}}}}}', encoding="utf-8"
    )
    facts = load_type_facts(path)
    assert facts.hints_for_globals("sample", "check") == {"x": "int"}
    assert facts.hints_for_globals("sample", "trust") == {}

    for malformed in (
        "[]",
        '{"schema_version":2}',
        '{"strict":"false"}',
        '{"modules":{"sample":[]}}',
    ):
        path.write_text(malformed, encoding="utf-8")
        with pytest.raises(ValueError):
            load_type_facts(path)


def test_literal_type_hint_requires_one_runtime_kind() -> None:
    from molt.type_facts import normalize_type_hint

    assert normalize_type_hint("Literal['a', 1, 'z']") == "Any"
    assert normalize_type_hint("Literal[True, 1]") == "Any"
    assert normalize_type_hint("Literal[-1, 2]") == "int"
    assert normalize_type_hint("Int") == "Int"
    assert normalize_type_hint("list[Int]") == "list"
    assert (
        normalize_type_hint("typing.Dict[builtins.str, builtins.int]")
        == "dict[str,int]"
    )
    assert normalize_type_hint("Literal['a,b', 'c']") == "str"


def test_lowering_verifies_export_against_the_admitted_module_source(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    from molt.type_facts import write_type_facts

    source = tmp_path / "entry.py"
    source.write_text("number: int = 1\n", encoding="utf-8")
    artifact = tmp_path / "facts.json"
    write_type_facts(
        artifact, typecheck.collect_type_facts_from_paths([source], "trusted")
    )
    config, failure, _, _ = _prepare(source, policy="trust", facts_path=artifact)
    assert config is not None and failure is None
    source.write_text('number: str = "one"\n', encoding="utf-8")
    config, failure, _, _ = _prepare(source, policy="trust", facts_path=artifact)
    assert config is None and failure is not None
    assert "source for 'entry' changed" in capsys.readouterr().out


def test_nested_callables_read_only_their_own_exported_facts(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    import ast

    from molt.frontend import SimpleTIRGenerator
    from molt.type_facts import TypeFacts

    seen: list[tuple[str, str]] = []

    def record(
        self: TypeFacts, module_name: str, func_name: str, policy: TypeHintPolicy
    ) -> dict[str, str]:
        seen.append((module_name, func_name))
        return {}

    monkeypatch.setattr(TypeFacts, "hints_for_function", record)
    generator = SimpleTIRGenerator(module_name="pkg.sample", type_facts=TypeFacts())
    generator.visit(
        ast.parse(
            "def read(x): return x\n"
            "def molt_main(x): return x\n"
            "def outer():\n"
            "    def read(x): return x\n"
            "    async def other(x): return x\n"
            "    return read, other\n"
        )
    )
    assert seen.count(("pkg.sample", "molt_main")) == 1
    assert seen.count(("pkg.sample", "read")) == 1
    assert ("pkg.sample", "outer.<locals>.read") in seen
    assert ("pkg.sample", "outer.<locals>.other") in seen


def test_closure_parameter_hints_follow_physical_entry_order() -> None:
    from molt.frontend import compile_to_tir

    lowered = compile_to_tir(
        "def outer(n):\n"
        "    def offset(x: float, /, *items: int, flag: bool, **labels: str):\n"
        "        return n, x, items, flag, labels\n"
        "    return offset\n",
        type_hint_policy="check",
    )
    offset = next(f for f in lowered["functions"] if f["name"].endswith(".offset"))
    assert offset["params"] == ["__molt_closure__", "x", "items", "flag", "labels"]
    assert offset["param_types"] == ["i64", "float", "tuple", "bool", "dict"]
