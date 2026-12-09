from __future__ import annotations

import importlib
import json
from pathlib import Path

import pytest

import molt.dx as molt_dx
from molt import custody_layout
from molt.checkout_state import scratch_state_root


def _load_module():
    return importlib.import_module("molt.harness_conformance")


def test_build_env_sets_canonical_roots_and_session_id(tmp_path: Path) -> None:
    module = _load_module()

    env = module.build_molt_conformance_env(tmp_path, "smoke-suite", {})

    artifact_root = Path(env["MOLT_EXT_ROOT"])
    assert env["CARGO_TARGET_DIR"] == str(
        molt_dx.cargo_target_dir_for_artifact_root(
            artifact_root, "smoke-suite", source_root=tmp_path
        )
    )
    assert env["MOLT_DIFF_CARGO_TARGET_DIR"] == env["CARGO_TARGET_DIR"]
    assert env["MOLT_CACHE"] == str(artifact_root / ".molt_cache")
    scratch = scratch_state_root(
        custody_layout.scratch_root(artifact_root, tmp_path),
        owner=tmp_path,
        create=False,
    )
    assert env["MOLT_DIFF_ROOT"] == str(scratch / "diff")
    assert env["MOLT_DIFF_TMPDIR"] == str(scratch)
    assert env["TMPDIR"] == str(scratch)
    assert env["PYTHONPATH"] == str(tmp_path / "src")
    assert env["MOLT_SESSION_ID"] == "smoke-suite"


@pytest.mark.parametrize("managed_python", [False, True])
@pytest.mark.parametrize("create_dirs", [False, True])
def test_build_env_creates_only_writable_artifact_paths(
    tmp_path: Path, managed_python: bool, create_dirs: bool
) -> None:
    module = _load_module()
    repo = tmp_path / "repo"
    repo.mkdir()
    artifacts = tmp_path / "artifacts"
    # An address alone does not make an environment. No consumer may mkdir
    # it; uv creates it. Its shared bytecode cache is ordinary writable state.
    image = artifacts / "python-environments" / f"3.12.16-dev-{'a' * 16}"
    base = {"MOLT_EXT_ROOT": str(artifacts), "MOLT_RUST_COMPILER_CACHE": "off"}
    if managed_python:
        base["UV_PROJECT_ENVIRONMENT"] = str(image)
    env = module.build_molt_conformance_env(
        repo, "suite", base, create_dirs=create_dirs
    )

    assert not Path(env["CARGO_TARGET_DIR"]).exists()
    for key in (
        "MOLT_CACHE",
        "MOLT_DIFF_ROOT",
        "MOLT_DIFF_TMPDIR",
        "TMPDIR",
    ):
        assert Path(env[key]).is_dir() is create_dirs, key
    if managed_python:
        assert env["UV_PROJECT_ENVIRONMENT"] == str(image)
        assert env["PYTHONPYCACHEPREFIX"] == str(image.parent / ".bytecode")
        assert "PYTHONDONTWRITEBYTECODE" not in env
    else:
        assert "UV_PROJECT_ENVIRONMENT" not in env
    assert Path(env["PYTHONPYCACHEPREFIX"]).is_dir() is create_dirs
    assert not image.exists()


def test_smoke_suite_manifest_preserves_order_and_ignores_comments(
    tmp_path: Path,
) -> None:
    module = _load_module()
    corpus_dir = tmp_path / "tests" / "harness" / "corpus" / "monty_compat"
    corpus_dir.mkdir(parents=True)
    first = corpus_dir / "alpha.py"
    second = corpus_dir / "beta.py"
    third = corpus_dir / "gamma.py"
    for path in (first, second, third):
        path.write_text("print('ok')\n", encoding="utf-8")
    smoke_manifest = corpus_dir / "SMOKE.txt"
    smoke_manifest.write_text(
        "\n".join(
            [
                "# keep comments",
                "",
                "beta.py",
                "alpha.py",
                "",
                "# trailing comment",
            ]
        ),
        encoding="utf-8",
    )

    suite = module.load_molt_conformance_suite(corpus_dir, "smoke", smoke_manifest)

    assert suite == [second, first]


def test_full_suite_uses_sorted_corpus(tmp_path: Path) -> None:
    module = _load_module()
    corpus_dir = tmp_path / "tests" / "harness" / "corpus" / "monty_compat"
    corpus_dir.mkdir(parents=True)
    for name in ("zeta.py", "alpha.py", "mid.py"):
        (corpus_dir / name).write_text("print('ok')\n", encoding="utf-8")
    smoke_manifest = corpus_dir / "SMOKE.txt"
    smoke_manifest.write_text("alpha.py\n", encoding="utf-8")

    suite = module.load_molt_conformance_suite(corpus_dir, "full", smoke_manifest)

    assert [path.name for path in suite] == ["alpha.py", "mid.py", "zeta.py"]


def test_write_summary_and_exit_code_contract(tmp_path: Path) -> None:
    module = _load_module()
    summary_path = tmp_path / "logs" / "conformance" / "smoke.json"
    summary = {
        "suite": "smoke",
        "manifest_path": "tests/harness/corpus/monty_compat/SMOKE.txt",
        "corpus_root": "tests/harness/corpus/monty_compat",
        "duration_s": 1.25,
        "total": 4,
        "passed": 2,
        "failed": 1,
        "compile_error": 0,
        "timeout": 0,
        "skipped": 1,
        "failures": [{"path": "beta.py", "detail": "expected exit 0"}],
        "compile_errors": [],
        "timeouts": [],
    }

    module.write_molt_conformance_summary(summary_path, summary)

    assert json.loads(summary_path.read_text(encoding="utf-8")) == summary
    assert module.conformance_exit_code(summary) == 1
    assert (
        module.conformance_exit_code(
            {
                **summary,
                "failed": 0,
                "compile_error": 1,
                "failures": [],
            }
        )
        == 1
    )
    assert (
        module.conformance_exit_code(
            {
                **summary,
                "failed": 0,
                "compile_error": 0,
                "timeout": 1,
                "failures": [],
            }
        )
        == 1
    )
    assert (
        module.conformance_exit_code(
            {
                **summary,
                "failed": 0,
                "compile_error": 0,
                "timeout": 0,
                "failures": [],
                "skipped": 2,
                "passed": 2,
            }
        )
        == 0
    )


def test_build_env_keeps_the_callers_independent_storage_selectors(
    tmp_path: Path,
) -> None:
    module = _load_module()
    repo = tmp_path / "repo"
    artifacts = tmp_path / "chosen-artifacts"
    toolchains = tmp_path / "chosen-toolchains"
    previously_derived_target = tmp_path / "previous-target"
    repo.mkdir()
    artifacts.mkdir()
    toolchains.mkdir()

    env = module.build_molt_conformance_env(
        repo,
        "suite",
        {
            "MOLT_EXT_ROOT": str(artifacts),
            "MOLT_TARGET_ROOT": str(toolchains),
            "CARGO_TARGET_DIR": str(previously_derived_target),
        },
        create_dirs=True,
    )

    assert Path(env["MOLT_EXT_ROOT"]) == artifacts
    assert Path(env["MOLT_TARGET_ROOT"]) == toolchains
    assert Path(env["CARGO_TARGET_DIR"]).is_relative_to(artifacts)
    assert not previously_derived_target.exists()
    assert not (repo / "target-root").exists()
