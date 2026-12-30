"""Resolution teeth for the canonical one-root SciPy witness extension set."""

from __future__ import annotations

from tests.cli.native_link_test_support import resolve_native_artifact_plan
from molt.compilation_target import admit_target

import hashlib
import json
from pathlib import Path
import shutil

import pytest

from molt.cli import external_native as cli_external_native
from molt.cli.extension_manifest import _default_molt_c_api_version
from molt.target_python import _DEFAULT_TARGET_PYTHON_VERSION
from molt.cli.source_extension_object_closure import (
    finalize_source_extension_object_closure,
)
from molt.cli.source_extension_object_closure_schema import (
    SOURCE_EXTENSION_OBJECT_CLOSURE_SCHEMA_VERSION,
    SOURCE_EXTENSION_WASM_SYMBOL_AUTHORITY,
)
from molt.cli.source_extension_set_validation import validate_source_extension_set_seal
from molt.cli.source_package_seal import SourcePackageInput, stage_source_package_seal
from molt.scientific_stack_versions import (
    resolve_scientific_stack,
    scientific_extension_variant,
)
from tests.cli.test_cli_extension_commands import _wasm_exporting_i64_unary_symbol

REPO_ROOT = Path(__file__).resolve().parents[2]


@pytest.fixture(autouse=True)
def _pure_seal_fixtures_do_not_read_host_provider_archives(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def unexpected_provider_scan(_target_triple: str):
        raise AssertionError(
            "an import-free package seal must not inspect host WASI providers"
        )

    monkeypatch.setattr(
        cli_external_native,
        "wasm_external_link_provider_symbol_classes",
        unexpected_provider_scan,
    )


def _extension_set(package: str):
    return resolve_scientific_stack().extension_set(package, "pact-witness")


def _write_native_extension(
    root: Path,
    *,
    module: str,
    target: str,
    python_exports: tuple[str, ...],
    abi_version: str,
) -> None:
    package_parts = module.split(".")[:-1]
    package_dir = root.joinpath(*package_parts)
    package_dir.mkdir(parents=True, exist_ok=True)
    for depth in range(1, len(package_parts) + 1):
        root.joinpath(*package_parts[:depth], "__init__.py").touch()
    init_symbol = f"PyInit_{target}"
    artifact_name = f"{target}.molt.wasm"
    artifact_bytes = _wasm_exporting_i64_unary_symbol(init_symbol)
    (package_dir / artifact_name).write_bytes(artifact_bytes)
    extension_sha256 = hashlib.sha256(artifact_bytes).hexdigest()
    manifest = {
        "schema_version": 1,
        "name": "scipy",
        "version": "1.18.0",
        "module": module,
        "molt_c_api_version": abi_version,
        "abi_tag": f"molt_abi{abi_version}",
        "python_tag": "py3",
        "target_python": _DEFAULT_TARGET_PYTHON_VERSION.tag,
        "target_triple": "wasm32-wasip1",
        "platform_tag": "wasm32_wasip1",
        "loader_kind": "libmolt_source",
        "init_symbol": init_symbol,
        "runtime_linkage": "static_link",
        "artifact_kind": "wasm_relocatable_object",
        "link_requirements": {
            "target_triple": "wasm32-wasip1",
            "items": [],
            "retained_symbols": [],
        },
        "deterministic": True,
        "capabilities": ["module.extension.exec"],
        "extension": artifact_name,
        "extension_sha256": extension_sha256,
        "python_exports": list(python_exports),
        "sealed_from_manifest_sha256": extension_sha256,
        "sealed_from_extension_sha256": extension_sha256,
        "provided_capsules": [],
        "runtime_python_import_modules": [],
        "object_closure": {
            "schema_version": SOURCE_EXTENSION_OBJECT_CLOSURE_SCHEMA_VERSION,
            "root_symbol": init_symbol,
            "init_symbol_owner": "0.o",
            "defined_symbols": [init_symbol],
            "undefined_symbols": [],
            "runtime_symbols": [],
            "required_c_api_symbols": [],
            "required_capsules": [],
            "project_generated_c_api_symbols": [],
            "wasm_imports": [],
            "objects": [
                {
                    "source": artifact_name,
                    "object": "0.o",
                    "language": "c",
                    "source_sha256": extension_sha256,
                    "object_sha256": extension_sha256,
                    "defined_symbols": [init_symbol],
                    "undefined_symbols": [],
                    "compile_command": [
                        "fixture-compiler",
                        "--target=wasm32-wasip1",
                        "-x",
                        "c",
                        "-c",
                        artifact_name,
                    ],
                    "symbol_authority": SOURCE_EXTENSION_WASM_SYMBOL_AUTHORITY,
                    "dependencies": [],
                    "required_c_api_symbols": [],
                    "required_capsules": [],
                    "project_generated_c_api_symbols": [],
                }
            ],
        },
        "build": {},
    }
    finalize_source_extension_object_closure(manifest)
    (package_dir / f"{artifact_name}.extension_manifest.json").write_text(
        json.dumps(manifest), encoding="utf-8"
    )


def _stage_canonical_scipy_root(root: Path, *, omit: str | None = None) -> None:
    destination = root
    root = destination.parent / f".{destination.name}.fixture-payload"
    transaction_root = destination.parent / f".{destination.name}.fixture-transaction"
    if root.exists():
        shutil.rmtree(root)
    if transaction_root.exists():
        shutil.rmtree(transaction_root)
    abi_version = _default_molt_c_api_version(REPO_ROOT)
    extension_set = _extension_set("scipy")
    for extension in extension_set.extensions:
        if extension.module == omit:
            continue
        _write_native_extension(
            root,
            module=extension.module,
            target=extension.target,
            python_exports=extension.python_exports,
            abi_version=abi_version,
        )
    package = root / "scipy"
    (package / "__init__.py").write_text(
        "from .ndimage import _support\n", encoding="utf-8"
    )
    (package / "ndimage" / "_support.py").write_text(
        "from importlib import import_module\n"
        "import os\n"
        "if os.getenv('USE_PARENT'):\n    __package__ = 'scipy'\n"
        "import_module('.child', __package__)\n"
        "def deferred():\n    import scipy.later\n",
        encoding="utf-8",
    )
    for path in ("child.py", "ndimage/child.py", "later.py"):
        (package / path).touch()
    seal = stage_source_package_seal(
        transaction_root,
        [
            SourcePackageInput(
                path,
                path.relative_to(root).as_posix(),
                "fixture",
            )
            for path in sorted(root.rglob("*"))
            if path.is_file()
        ],
    )
    shutil.copytree(seal.root, destination)
    shutil.rmtree(root)
    shutil.rmtree(transaction_root)


@pytest.mark.usefixtures("host_syntax_facts")
def test_canonical_scipy_root_resolves_exact_four_module_set(tmp_path: Path) -> None:
    root = tmp_path / "pact_scipy_witness"
    _stage_canonical_scipy_root(root)
    extension_set = _extension_set("scipy")
    plan, errors = resolve_native_artifact_plan(
        external_module_roots=[root / "files"],
        admitted_packages={"scipy"},
        target=admit_target("wasm"),
        required_modules={extension.module for extension in extension_set.extensions},
    )
    assert errors == [], errors
    assert plan is not None
    # Both runtime package anchors need support files, but a deferred
    # import cannot add files to the initializer closure.
    support = {
        name for item in plan.artifacts for name in item.runtime_python_import_modules
    }
    assert {"scipy.ndimage._support", "scipy.ndimage.child", "scipy.child"} <= support
    assert "scipy.later" not in support
    assert {item.module: item.init_symbol for item in plan.artifacts} == {
        extension.module: f"PyInit_{extension.target}"
        for extension in extension_set.extensions
    }


def test_scipy_seal_requires_generic_set_manifest(tmp_path: Path) -> None:
    root = tmp_path / "pact_scipy_witness"
    _stage_canonical_scipy_root(root)
    extension_set = _extension_set("scipy")

    stack = resolve_scientific_stack()
    with pytest.raises(ValueError, match="extension_set_manifest.json"):
        validate_source_extension_set_seal(
            root,
            extension_set,
            variant=scientific_extension_variant("wasm", stack=stack),
            registry=stack.source_extension_registry,
        )


@pytest.mark.usefixtures("host_syntax_facts")
def test_identical_duplicate_package_roots_are_order_independent(
    tmp_path: Path,
) -> None:
    first = tmp_path / "first"
    second = tmp_path / "second"
    _stage_canonical_scipy_root(first)
    _stage_canonical_scipy_root(second)
    extension_set = _extension_set("scipy")

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=[first / "files", second / "files"],
        admitted_packages={"scipy"},
        target=admit_target("wasm"),
        required_modules={extension.module for extension in extension_set.extensions},
    )

    assert errors == []
    assert plan is not None
    assert {artifact.module for artifact in plan.artifacts} == {
        extension.module for extension in extension_set.extensions
    }


@pytest.mark.usefixtures("host_syntax_facts")
def test_conflicting_duplicate_package_roots_fail_before_order_can_choose(
    tmp_path: Path,
) -> None:
    first = tmp_path / "first"
    second = tmp_path / "second"
    _stage_canonical_scipy_root(first)
    _stage_canonical_scipy_root(second)
    manifest_path = (
        second / "files/scipy/ndimage/_ni_label.molt.wasm.extension_manifest.json"
    )
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    manifest["python_exports"].append("scipy.ndimage.conflicting_owner")
    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    extension_set = _extension_set("scipy")

    plan, errors = resolve_native_artifact_plan(
        external_module_roots=[first / "files", second / "files"],
        admitted_packages={"scipy"},
        target=admit_target("wasm"),
        required_modules={extension.module for extension in extension_set.extensions},
    )

    assert plan is None
    assert any(
        "conflicting native artifact providers" in error
        and "Module-root order is not provider authority" in error
        for error in errors
    )
