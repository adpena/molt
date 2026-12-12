from __future__ import annotations

from pathlib import Path
import json
import os
import shutil
from copy import copy
from types import SimpleNamespace
from typing import Self

from molt.cli.cargo_environment_inputs import CargoEnvironmentInputs
from molt.cli.compiler_identity import HostToolCargoInputs
from molt.cli.rust_cpu_policy import RustCpuPolicy
from molt.process_environment import ProcessEnvironment
from molt.exact_json import canonical_json_sha256
from molt.host_tool_products import HostToolProduct


def compiler_build_admission(
    features=(),
    profile="release",
    environment=None,
    rust_cpu=RustCpuPolicy.BASELINE,
    *,
    product=HostToolProduct.BACKEND,
):
    command = [
        "cargo",
        "build",
        "--locked",
        "--message-format=json-render-diagnostics",
        "--package",
        product.value,
        "--bin",
        product.value,
        "--profile",
        profile,
    ]
    if features:
        command += ["--no-default-features", "--features", ",".join(features)]

    class Plan(list):
        environment: ProcessEnvironment
        rust_resources: SimpleNamespace
        link_resources: SimpleNamespace

        @property
        def command(self):
            return tuple(self)

        executable_custody = (
            SimpleNamespace(
                label="tool/rustc", content_record=lambda: {"sha256": "a" * 64}
            ),
        )

        def verify(self):
            pass

        def with_compiler_inputs(self, inputs: HostToolCargoInputs) -> Self:
            result = copy(self)
            result.environment = self.environment.updated(inputs.variables)
            return result

    plan = Plan(command)
    plan.environment = ProcessEnvironment(environment or {})
    plan.rust_resources = SimpleNamespace(files=())
    plan.link_resources = SimpleNamespace(files=())
    # This fixture models a fixed toolchain and features/profile/Rust flags,
    # including the build's Rust CPU policy.
    # Guest settings and process custody do not rename that host compiler.
    # Real Cargo environment/configuration projection is exercised through
    # backend_build_admission in test_compiler_identity.py.
    return SimpleNamespace(
        plan=plan,
        verify=lambda: None,
        prove_source_build_ready=lambda: None,
        fingerprint=canonical_json_sha256(
            {
                "features": sorted(features),
                "product": product.value,
                "profile": profile,
                "rustflags": plan.environment.get("RUSTFLAGS", ""),
                "rust_cpu": rust_cpu.value,
            }
        ),
    )


def stub_compiler_admission(monkeypatch):
    from molt.cli import backend_binary, compiler_identity

    def admission(
        root, features, profile, env, *, rust_cpu, product=HostToolProduct.BACKEND
    ):
        write_compiler_source(root, product=product)
        return compiler_build_admission(
            features, profile, env, rust_cpu, product=product
        )

    monkeypatch.setattr(backend_binary, "backend_build_admission", admission)
    monkeypatch.setattr(compiler_identity, "backend_build_admission", admission)


# Model the external authorities the real backend, IR and pass crates embed.
# The fixture collapses their Cargo source closure into a single crate.
_BACKEND_FIXTURE_BUILD_INPUTS = {
    "src/molt/backend_cache_layout.json": "{}\n",
    "src/molt/backend_environment.json": "{}\n",
    "src/molt/backend_daemon_protocol_version.txt": "2\n",
}


def write_compiler_lock(root, *, product=HostToolProduct.BACKEND):
    manifest = root / "runtime" / product.value / "Cargo.toml"
    if not manifest.exists() or not manifest.stat().st_size:
        manifest.parent.mkdir(parents=True, exist_ok=True)
        build_inputs = (
            _BACKEND_FIXTURE_BUILD_INPUTS if product is HostToolProduct.BACKEND else {}
        )
        for relative, content in build_inputs.items():
            path = root / relative
            if not path.exists():
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(content, encoding="utf-8")
        manifest.write_text(
            f'[package]\nname = "{product.value}"\nversion = "0.1.0"\n'
            + (
                "[package.metadata.molt]\nbuild-inputs = ["
                + ", ".join(f'"../../{relative}"' for relative in build_inputs)
                + "]\n"
                if build_inputs
                else ""
            )
            + (
                "[features]\ndefault = []\nhost-tool = []\n"
                if product is HostToolProduct.WASM_FACTS
                else ""
            ),
            encoding="utf-8",
        )
    lock = root / "Cargo.lock"
    if not lock.exists():
        lock.write_text(
            f'version = 4\n[[package]]\nname = "{product.value}"\nversion = "0.1.0"\n',
            encoding="utf-8",
        )


def write_compiler_source(root: Path, *, product=HostToolProduct.BACKEND) -> None:
    """Complete source closure for tests that intercept Cargo execution.

    Keep generation capture and verification real, including the out-of-crate
    catalog. Existing inputs are preserved for deliberate mutation tests.
    """
    write_compiler_lock(root, product=product)
    files = {
        "Cargo.toml": f'[workspace]\nmembers = ["runtime/{product.value}"]\n',
        f"runtime/{product.value}/src/main.rs": "fn main() {}\n",
    }
    for relative, content in files.items():
        path = root / relative
        if not path.exists():
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(content, encoding="utf-8")


# Synthetic backend Cargo fixtures declare this arbitrary input in rustc's
# dep-info; published-receipt fixtures model that same local unit observation.
BACKEND_FIXTURE_INPUT = "MOLT_TEST_BACKEND_INPUT"


def compiler_environment_inputs(environment=None):
    return CargoEnvironmentInputs.capture(
        ProcessEnvironment(os.environ if environment is None else environment),
        (BACKEND_FIXTURE_INPUT,),
        local_unit_count=1,
    )


def compiler_cargo_stdout(
    root: Path,
    output: Path,
    environment,
    *,
    product=HostToolProduct.BACKEND,
    extra_reads: tuple[Path, ...] = (),
) -> str:
    """Real Cargo/rustc protocol for a known local binary's exact output bytes.

    ``extra_reads`` adds files the unit's rustc dep-info says it read, as an
    ``include_str!`` outside the crate would.
    """
    root = root.resolve()
    write_compiler_source(root, product=product)
    package = root / "runtime" / product.value
    source = package / "src/main.rs"
    # The unit's out/ in Cargo 1.100's build-directory layout.
    deps = output.parent / "build" / product.value / "0123456789abcdef" / "out"
    deps.mkdir(parents=True, exist_ok=True)
    unit = deps / (
        product.value.replace("-", "_")
        + "-fixture"
        + (".exe" if os.name == "nt" else "")
    )
    shutil.copyfile(output, unit)

    def escape(value: Path) -> str:
        # rustc escapes only spaces, including in Windows drive paths.
        return str(value).replace(" ", "\\ ")

    value = environment.get(BACKEND_FIXTURE_INPUT)
    env_line = "# env-dep:" + BACKEND_FIXTURE_INPUT
    if value is not None:
        env_line += "=" + value.replace("\\", "\\\\").replace("\n", "\\n").replace(
            "\r", "\\r"
        )
    reads = (source, *(path.resolve() for path in extra_reads))
    key = "MOLT_CARGO_INPUT_" + product.value.upper().replace("-", "_")
    unit.with_suffix(".d").write_text(
        f"{escape(unit)}: {' '.join(escape(read) for read in reads)}\n\n"
        + "".join(f"{escape(read)}:\n" for read in reads)
        + f"\n{env_line}\n# env-dep:{key}={environment[key]}\n",
        encoding="utf-8",
    )
    return (
        json.dumps(
            {
                "reason": "compiler-artifact",
                "package_id": f"path+{package.as_uri()}#{product.value}@0.1.0",
                "manifest_path": str(package / "Cargo.toml"),
                "target": {
                    "kind": ["bin"],
                    "name": product.value,
                    "src_path": str(source),
                },
                "filenames": [str(unit), str(output)],
                "executable": str(output),
                "fresh": False,
            }
        )
        + "\n"
        + json.dumps({"reason": "build-finished", "success": True})
        + "\n"
    )
