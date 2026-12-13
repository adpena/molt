from __future__ import annotations

import hashlib
import base64
import io
from dataclasses import replace
import copy
import json
import os
import re
from pathlib import Path
import shutil
import subprocess
import sys
from types import SimpleNamespace
import tomllib
import zipfile

import pytest

from molt.exact_json import ExactJsonError, canonical_json_sha256
from molt.dx import ARTIFACT_ROOT_ENV
from molt.memory_guard_paths import STATE_ROOT_ENV
from molt.process_environment import NameRule, ProcessEnvironment
from molt.verified_subset import current_host_coordinate, host_coordinate

from tools.release import build_bundle
from tools.release import fetch_pinned_tool
from tools.release import release_authority
from tools.release import release_model
from tools.release import release_evidence
from tools import release_exit_gate
from tools.command_execution import CommandExecutor
from tools.git_identity import (
    clean_checkout_status_arguments,
    immutable_git_environment,
    read_git_blob_batch,
)
from tools.release import update_manifests
from tools.release import verify_consumer
from tools.release import compiler_payload
from tools.release import native_dependencies
from tools.release import git_source_snapshot
from tests.tools.test_release_native_build import (
    native_build_fixture,
    llvm_input_fixture,
)
from tests.process_guard_common import install_module_view


from tests.release_lane_fixtures import (
    EXPECTED_LANES,
    LANE_FIELDS,
    stage_release_lane_authorities,
    stage_stdlib_source_summaries_fixture,
)

ROOT = Path(__file__).resolve().parents[2]
_COMMANDS = CommandExecutor.for_file(__file__, stem="MOLT_PYTEST")


def _static_dependency_fixture():
    payloads = {
        "usr/share/doc/libsample-dev/copyright": b"Full package notice. See /usr/share/common-licenses/MIT\n",
        "usr/share/common-licenses/MIT": b"Full common license fixture\n",
    }
    return {
        "package": {
            "manager": "dpkg",
            "name": "libsample-dev",
            "version": "1.2-3",
            "architecture": "amd64",
        },
        "archives": [
            {
                "path": "${compiler/llvm-system/0}",
                "name": "sample",
                "sha256": hashlib.sha256(b"archive bytes").hexdigest(),
                "size": len(b"archive bytes"),
            }
        ],
        "notices": [
            {
                "path": path,
                "sha256": hashlib.sha256(data).hexdigest(),
                "size": len(data),
                "content_base64": base64.b64encode(data).decode("ascii"),
            }
            for path, data in sorted(payloads.items())
        ],
    }


def _with_static_dependency(inputs):
    dependency = _static_dependency_fixture()
    inputs["link_plan"]["libraries"].append(
        {
            **dependency["archives"][0],
            "source": "system",
            "kind": "static",
            "policy_admitted": None,
        }
    )
    inputs["resources"]["roots"].append("compiler/llvm-system/0")
    inputs["resources"]["file_count"] += 1
    inputs["resources"]["total_size"] += dependency["archives"][0]["size"]
    inputs["system_static_dependencies"] = [dependency]
    return inputs


def test_static_dependency_capture_reuses_package_notices(tmp_path, monkeypatch):
    from molt.cargo_resource_selection import CargoResourceRoot
    from molt.cli.cargo_resource_custody import CargoResourceCustody

    paths = [tmp_path / "libone.a", tmp_path / "libtwo.a"]
    for index, path in enumerate(paths):
        path.write_bytes(b"actual archive " + bytes([index]))
    resources = CargoResourceCustody.capture(
        tuple(
            CargoResourceRoot(f"compiler/llvm-system/{i}", p)
            for i, p in enumerate(paths)
        )
    )
    plan = SimpleNamespace(
        target_os="linux",
        libraries=tuple(
            SimpleNamespace(source="system", kind="static", name=p.stem, path=p)
            for p in paths
        ),
    )
    commands = []

    def query(argv, **kwargs):
        commands.append(argv)
        assert "--admindir=/var/lib/dpkg" in argv
        if "--search" in argv:
            return "libsample-dev:amd64: " + argv[-1] + "\n"
        assert "--show" in argv and argv[-1] == "libsample-dev:amd64"
        return "libsample-dev\t1.2-3\tamd64\tinstalled\n"

    monkeypatch.setattr(
        native_dependencies, "_COMMANDS", SimpleNamespace(check_output=query)
    )
    monkeypatch.setattr(
        native_dependencies, "resolve_executable", lambda *_a, **_k: Path("/dpkg-query")
    )
    captures = []
    actual_capture = native_dependencies.capture_stable_regular_file
    for notice in _static_dependency_fixture()["notices"]:
        path = tmp_path / notice["path"]
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(base64.b64decode(notice["content_base64"]))

    def capture(path, **kwargs):
        captures.append(path)
        return actual_capture(tmp_path / path.relative_to("/"), **kwargs)

    monkeypatch.setattr(native_dependencies, "capture_stable_regular_file", capture)
    # Resolve notice paths in this synthetic Debian filesystem only.
    original_resolve = Path.resolve
    monkeypatch.setattr(
        Path,
        "resolve",
        lambda p, **kw: (
            p if str(p).startswith("/usr/share/") else original_resolve(p, **kw)
        ),
    )
    result = native_dependencies.capture_system_static_dependencies(plan, resources)
    assert len(commands) == 3  # two archive owners, one package metadata query
    assert len(captures) == 2  # copyright and its referenced common license once
    assert result[0]["package"] == _static_dependency_fixture()["package"]
    assert result[0]["notices"] == _static_dependency_fixture()["notices"]
    assert [row["sha256"] for row in result[0]["archives"]] == [
        hashlib.sha256(p.read_bytes()).hexdigest() for p in paths
    ]
    assert (
        native_dependencies.capture_system_static_dependencies(
            SimpleNamespace(libraries=()), None
        )
        == []
    )
    assert len(commands) == 3


@pytest.mark.parametrize(
    "mutation",
    ["archive", "notice", "missing-notice", "missing-archive", "extra", "duplicate"],
)
def test_static_dependency_provenance_rejects_tampering(mutation):
    dependency = _static_dependency_fixture()
    plan = {
        "libraries": [
            {**dependency["archives"][0], "source": "system", "kind": "static"}
        ]
    }
    assert native_dependencies.validate_system_static_dependencies(
        [dependency], plan
    ) == [dependency]
    altered = copy.deepcopy(dependency)
    if mutation == "archive":
        altered["archives"][0]["sha256"] = "f" * 64
    elif mutation == "notice":
        altered["notices"][0]["content_base64"] = base64.b64encode(b"changed").decode(
            "ascii"
        )
    elif mutation == "missing-notice":
        altered["notices"].pop(0)
    elif mutation == "missing-archive":
        altered["archives"] = []
    elif mutation == "extra":
        altered["package"]["license"] = "MIT"
    else:
        altered["notices"].append(altered["notices"][0])
    with pytest.raises(ValueError):
        native_dependencies.validate_system_static_dependencies([altered], plan)


def test_static_system_spdx_is_distinct_and_observed(release_source):
    inputs = {
        target.id: llvm_input_fixture(
            release_source, platform=target.platform, arch=target.arch
        )
        for target in release_model.release_targets()
    }
    _with_static_dependency(inputs["linux-x86_64"])
    packages = release_model._llvm_spdx_packages(inputs)
    system = [p for p in packages if p["SPDXID"].startswith("SPDXRef-SystemStatic-")]
    assert len(system) == 1
    assert (
        system[0]["licenseDeclared"] == system[0]["licenseConcluded"] == "NOASSERTION"
    )
    assert json.loads(system[0]["sourceInfo"]) == _static_dependency_fixture()
    release_model.validate_spdx_llvm_inputs({"packages": packages})
    with pytest.raises(ValueError, match="projection differs"):
        release_model.validate_spdx_llvm_inputs(
            {"packages": [p for p in packages if p not in system]}
        )
    system[0]["sourceInfo"] = "{}"
    with pytest.raises(ValueError, match="projection differs"):
        release_model.validate_spdx_llvm_inputs({"packages": packages})


def test_static_system_spdx_preserves_distinct_package_spellings(release_source):
    inputs = {
        target.id: llvm_input_fixture(
            release_source, platform=target.platform, arch=target.arch
        )
        for target in release_model.release_targets()
    }
    llvm = inputs["linux-x86_64"]
    for index, name in enumerate(("libfoo+bar-dev", "libfoo-bar-dev")):
        dependency = _static_dependency_fixture()
        dependency["package"]["name"] = name
        archive = dependency["archives"][0]
        archive["path"] = f"${{compiler/llvm-system/{index}}}"
        for notice in dependency["notices"]:
            notice["path"] = notice["path"].replace("/libsample-dev/", f"/{name}/")
        llvm["system_static_dependencies"].append(dependency)
        llvm["link_plan"]["libraries"].append(
            {**archive, "source": "system", "kind": "static", "policy_admitted": None}
        )
        llvm["resources"]["roots"].append(f"compiler/llvm-system/{index}")
        llvm["resources"]["file_count"] += 1
        llvm["resources"]["total_size"] += archive["size"]
    packages = release_model._llvm_spdx_packages(inputs)
    ids = [p["SPDXID"] for p in packages]
    assert len(ids) == len(set(ids))
    system = [p for p in packages if p["SPDXID"].startswith("SPDXRef-SystemStatic-")]
    assert {json.loads(p["sourceInfo"])["package"]["name"] for p in system} == {
        "libfoo+bar-dev",
        "libfoo-bar-dev",
    }
    release_model.validate_spdx_llvm_inputs({"packages": packages})
    system[1]["SPDXID"] = system[0]["SPDXID"]
    with pytest.raises(ValueError, match="projection differs"):
        release_model.validate_spdx_llvm_inputs({"packages": packages})


def test_static_dependency_capture_refuses_missing_package_manager(monkeypatch):
    def unavailable(*_args, **_kwargs):
        raise ValueError(
            "static system release package manager is unavailable: dpkg-query"
        )

    monkeypatch.setattr(native_dependencies, "resolve_executable", unavailable)
    plan = SimpleNamespace(
        target_os="linux", libraries=(SimpleNamespace(source="system", kind="static"),)
    )
    with pytest.raises(ValueError, match="package manager is unavailable"):
        native_dependencies.capture_system_static_dependencies(plan, None)


@pytest.mark.parametrize("mismatch", ["missing", "compiler", "policy", "inventory"])
def test_bundle_cli_requires_receipt_bound_compiler_bytes(
    tmp_path, monkeypatch, release_source, mismatch, capsys
):
    root = tmp_path / "native"
    receipt = native_build_fixture(root, release_source)
    compiler = root / receipt["artifacts"]["compiler"]["path"]
    monkeypatch.setattr(
        compiler_payload, "source_snapshot", lambda *_args: release_source
    )
    if mismatch == "compiler":
        compiler = tmp_path / "substitute-compiler"
        compiler.write_bytes(b"unrelated binary")
    elif mismatch in {"policy", "inventory"}:
        if mismatch == "policy":
            receipt["llvm"]["policy_sha256"] = "f" * 64
        else:
            receipt["source"]["files_sha256"] = "f" * 64
        (root / "native-build.json").write_text(json.dumps(receipt), encoding="utf-8")
    argv = [
        "build_bundle",
        "--version",
        "0.0.1",
        "--platform",
        "linux",
        "--arch",
        "x86_64",
        "--output",
        str(tmp_path / "bundle.tar.gz"),
        "--source-sha",
        release_source.source_sha,
        "--source-date-epoch",
        "1700000000",
        "--compiler",
        str(compiler),
    ]
    if mismatch != "missing":
        argv.extend(["--native-build", str(root / "native-build.json")])
    monkeypatch.setattr(sys, "argv", argv)
    with pytest.raises(SystemExit) as error:
        build_bundle.main()
    assert error.value.code == 2
    assert {
        "missing": "--native-build is required",
        "compiler": "compiler bytes differ from native-build receipt",
        "policy": "native LLVM policy differs from source snapshot",
        "inventory": "native build receipt differs from candidate source",
    }[mismatch] in capsys.readouterr().err
    assert not (tmp_path / "bundle.tar.gz").exists()


@pytest.mark.parametrize("rule", list(NameRule))
def test_source_environment_allowlist_uses_child_name_rule(monkeypatch, rule):
    install_module_view(
        monkeypatch,
        "os",
        os,
        compiler_payload,
        environ=ProcessEnvironment(
            {
                "Path": "alternate",
                "PATH": "tools",
                "home": "shadow",
                "HOME": "real",
                ARTIFACT_ROOT_ENV: "/owned/artifacts",
                STATE_ROOT_ENV: "/owned/guard-state",
                "MOLT_UNRELATED_SETTING": "must not leak",
            },
            rule=rule,
        ),
    )
    env = compiler_payload.source_environment()
    expected = (
        {"Path": "tools", "home": "real"}
        if rule is NameRule.WINDOWS
        else {"PATH": "tools", "HOME": "real"}
    )
    assert dict(env) == {
        **expected,
        ARTIFACT_ROOT_ENV: "/owned/artifacts",
        STATE_ROOT_ENV: "/owned/guard-state",
        "GIT_CONFIG_GLOBAL": os.devnull,
        "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_OPTIONAL_LOCKS": "0",
        "LC_ALL": "C",
        "GIT_NO_REPLACE_OBJECTS": "1",
        "GIT_GRAFT_FILE": os.devnull,
        "GIT_CONFIG_COUNT": "2",
        "GIT_CONFIG_KEY_0": "advice.graftFileDeprecated",
        "GIT_CONFIG_VALUE_0": "false",
        "GIT_CONFIG_KEY_1": "maintenance.auto",
        "GIT_CONFIG_VALUE_1": "false",
    }
    assert env.rule is rule


@pytest.mark.parametrize("rule", list(NameRule))
def test_immutable_git_environment_preserves_distinct_posix_names(rule):
    original = ProcessEnvironment(
        {
            "Git_No_Replace_Objects": "ambient",
            "GIT_NO_REPLACE_OBJECTS": "0",
            "Git_Graft_File": "ambient",
            "GIT_GRAFT_FILE": "alternate",
            "GIT_CONFIG_COUNT": "1",
            "GIT_CONFIG_KEY_0": "user.name",
            "GIT_CONFIG_VALUE_0": "Inherited name",
        },
        rule=rule,
    )
    env = immutable_git_environment(original)
    expected = (
        {"Git_No_Replace_Objects": "1", "Git_Graft_File": os.devnull}
        if rule is NameRule.WINDOWS
        else {
            "Git_No_Replace_Objects": "ambient",
            "GIT_NO_REPLACE_OBJECTS": "1",
            "Git_Graft_File": "ambient",
            "GIT_GRAFT_FILE": os.devnull,
        }
    )
    expected.update(
        {
            "GIT_CONFIG_COUNT": "3",
            "GIT_CONFIG_KEY_0": "user.name",
            "GIT_CONFIG_VALUE_0": "Inherited name",
            "GIT_CONFIG_KEY_1": "advice.graftFileDeprecated",
            "GIT_CONFIG_VALUE_1": "false",
            "GIT_CONFIG_KEY_2": "maintenance.auto",
            "GIT_CONFIG_VALUE_2": "false",
        }
    )
    assert dict(env) == expected
    assert original["GIT_CONFIG_COUNT"] == "1"
    assert original["Git_No_Replace_Objects"] == (
        "0" if rule is NameRule.WINDOWS else "ambient"
    )
    assert original["Git_Graft_File"] == (
        "alternate" if rule is NameRule.WINDOWS else "ambient"
    )


def test_release_epoch_uses_exact_original_commit_not_head_or_replacement(tmp_path):
    repo = tmp_path / "repo"
    repo.mkdir()
    environment = {
        key: value
        for key, value in os.environ.items()
        if key != "GIT_NO_REPLACE_OBJECTS"
    }
    _COMMANDS.run(
        ["git", "init", str(repo)], check=True, capture_output=True, timeout=30
    )
    tree = (
        _COMMANDS.check_output(["git", "mktree"], cwd=repo, input=b"", timeout=30)
        .decode()
        .strip()
    )

    def commit(epoch):
        env = {
            **environment,
            "GIT_AUTHOR_NAME": "Test",
            "GIT_AUTHOR_EMAIL": "test@example.invalid",
            "GIT_COMMITTER_NAME": "Test",
            "GIT_COMMITTER_EMAIL": "test@example.invalid",
            "GIT_AUTHOR_DATE": f"{epoch} +0000",
            "GIT_COMMITTER_DATE": f"{epoch} +0000",
        }
        return (
            _COMMANDS.check_output(
                ["git", "commit-tree", tree, "-m", "epoch control"],
                cwd=repo,
                env=env,
                timeout=30,
            )
            .decode()
            .strip()
        )

    original = commit(1700000000)
    decoy = commit(1800000000)
    for arguments in (("update-ref", "HEAD", decoy), ("replace", original, decoy)):
        _COMMANDS.run(
            ["git", *arguments],
            cwd=repo,
            env=environment,
            check=True,
            capture_output=True,
            timeout=30,
        )
    # Establish that an ordinary Git lookup really sees the poisoned timestamp.
    assert (
        _COMMANDS.check_output(
            ["git", "show", "-s", "--format=%ct", original],
            cwd=repo,
            env=environment,
            timeout=30,
        ).strip()
        == b"1800000000"
    )
    git = Path(shutil.which("git"))
    assert (
        git_source_snapshot.read_git_commit_epoch(
            repo, original, git=git, environment=environment
        )
        == 1700000000
    )
    assert compiler_payload.source_commit_epoch(repo, original) == 1700000000
    assert compiler_payload.source_commit_epoch(repo, decoy) == 1800000000


@pytest.mark.parametrize(
    "record",
    [
        "b" * 40 + "\n1700000000",
        "a" * 40 + "\n0",
        "a" * 40 + "\n-1",
        "a" * 40 + "\n+1",
        "a" * 40 + "\n01",
        "a" * 40 + "\n1\n2",
        "a" * 40 + "\n１",
        "a" * 40,
    ],
)
def test_release_epoch_refuses_inexact_or_nonpositive_commit_record(
    tmp_path, monkeypatch, record
):
    monkeypatch.setattr(git_source_snapshot, "_run_git_text", lambda *_: record)
    with pytest.raises(ValueError, match="exact commit and positive timestamp"):
        git_source_snapshot.read_git_commit_epoch(
            tmp_path, "a" * 40, git=tmp_path / "git", environment={}
        )


@pytest.mark.parametrize("epoch", [True, False, 0, -1, "1700000000", None])
def test_release_build_environment_refuses_invalid_epoch(epoch):
    with pytest.raises(ValueError, match="positive integer"):
        compiler_payload.reproducible_build_environment(epoch)


@pytest.mark.parametrize("rule", list(NameRule))
def test_captured_index_override_uses_child_name_rule(tmp_path, monkeypatch, rule):
    index = tmp_path / "index"
    index.write_bytes(b"captured index bytes")
    environment = ProcessEnvironment(
        {"Git_Index_File": "ambient", "GIT_INDEX_FILE": str(index)}, rule=rule
    )
    monkeypatch.setattr(
        git_source_snapshot, "_selected_index_path", lambda *_a, **_k: index
    )

    def run_git(_git, _root, selected, *_arguments):
        spellings = {
            name for name in selected if name in {"Git_Index_File", "GIT_INDEX_FILE"}
        }
        assert spellings == (
            {"Git_Index_File"}
            if rule is NameRule.WINDOWS
            else {"Git_Index_File", "GIT_INDEX_FILE"}
        )
        if rule is NameRule.EXACT:
            assert selected["Git_Index_File"] == "ambient"
        copied = Path(selected["GIT_INDEX_FILE"])
        assert copied != index and copied.read_bytes() == b"captured index bytes"
        return "a" * 40

    monkeypatch.setattr(git_source_snapshot, "_run_git_text", run_git)
    assert (
        git_source_snapshot._captured_index_tree(
            tmp_path, git=tmp_path / "git", environment=environment
        )
        == "a" * 40
    )
    assert index.read_bytes() == b"captured index bytes"


def _wheel(path: Path, version: str = "0.0.1") -> Path:
    with zipfile.ZipFile(path, "w") as archive:
        archive.writestr(
            f"molt-{version}.dist-info/METADATA",
            "Metadata-Version: 2.4\n"
            "Name: molt\n"
            f"Version: {version}\n"
            "Requires-Dist: click>=8.3.1\n",
        )
    return path


_FIXTURE_WHEEL_TAGS = {
    ("windows", "x86_64"): "win_amd64",
    ("windows", "arm64"): "win_arm64",
    ("linux", "x86_64"): "manylinux_2_39_x86_64",
    ("linux", "aarch64"): "manylinux_2_39_aarch64",
    ("macos", "arm64"): "macosx_15_0_arm64",
    ("macos", "x86_64"): "macosx_15_0_x86_64",
}


def _fixture_compatibility(_path: Path, *, platform: str, arch: str):
    from tools.release.binary_compatibility import WheelCompatibility

    return WheelCompatibility(
        platform, arch, _FIXTURE_WHEEL_TAGS[(platform, arch)], {"fixture": "transport"}
    )


def _runtime_cells(root: Path, *, platform: str, arch: str, snapshot) -> Path:
    """Transport-shaped runtime inventory; never runtime build evidence."""
    from molt import compiler_distribution as distribution
    from molt.cli.runtime_callable_symbols import (
        _runtime_callable_projection_content,
        _runtime_callable_projection_name,
    )
    from molt.exact_json import write_exact
    from tools.release.runtime_cells import (
        INVENTORY_NAME,
        BUILD_OBSERVATIONS_NAME,
        BUILD_OBSERVATIONS_SCHEMA,
    )
    from tests.runtime_build_identity_helper import (
        RUNTIME_FIXTURE_INPUT,
        runtime_cargo_environment_inputs,
    )

    files = []
    archive_name = "libmolt_runtime.stdlib_micro.a"
    archive = b"runtime-archive"
    projection = _runtime_callable_projection_content(("molt_len",))
    members = {
        archive_name: (archive, "runtime_archive"),
        f"{archive_name}.native-link-deps.json": (b"{}", "native_link_manifest"),
        _runtime_callable_projection_name(
            archive_name,
            archive_sha256=hashlib.sha256(archive).hexdigest(),
            projection_sha256=hashlib.sha256(projection).hexdigest(),
        ): (projection, distribution.NATIVE_CALLABLE_PROJECTION_ROLE),
    }
    for name, (payload, role) in sorted(members.items()):
        files.append(
            {
                "role": role,
                "name": name,
                "sha256": hashlib.sha256(payload).hexdigest(),
                "size": len(payload),
            }
        )
    key = {
        "target_triple": "native",
        "cargo_profile": "release-output",
        "stdlib_profile": "micro",
        "runtime_features": ["stdlib_micro"],
    }
    cell_id = distribution.runtime_cell_id(distribution.NATIVE_RUNTIME_CELL, key, files)
    for name, (payload, _role) in members.items():
        path = root / cell_id / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(payload)
    write_exact(
        root / INVENTORY_NAME,
        {
            "schema": distribution.RUNTIME_INVENTORY_SCHEMA,
            "platform": platform,
            "arch": arch,
            "source": {
                "object_format": snapshot.object_format,
                "commit": snapshot.source_sha,
                "tree": snapshot.tree_sha,
            },
            "cells": [
                {
                    "id": cell_id,
                    "kind": distribution.NATIVE_RUNTIME_CELL,
                    "key": key,
                    "files": files,
                }
            ],
        },
    )
    write_exact(
        root / BUILD_OBSERVATIONS_NAME,
        {
            "schema": BUILD_OBSERVATIONS_SCHEMA,
            "source": {
                "object_format": snapshot.object_format,
                "commit": snapshot.source_sha,
                "tree": snapshot.tree_sha,
            },
            "cells": [
                {
                    "cell_id": cell_id,
                    "cargo_environment": runtime_cargo_environment_inputs(
                        {RUNTIME_FIXTURE_INPUT: str(root)}
                    ).to_dict(),
                    "source_receipt": {"sha256": "d" * 64, "size": 100},
                }
            ],
        },
    )
    return root


@pytest.fixture
def runtime_projection_compiler(tmp_path, monkeypatch, release_source):
    """Real installed manifest/bytes; no native receipt or execution claim."""
    from molt import compiler_distribution as distribution
    from molt.exact_json import read_exact
    from tools.release.runtime_cells import INVENTORY_NAME

    root = tmp_path / "installed"
    runtime_root = _runtime_cells(
        root / distribution.RUNTIME_ROOT,
        platform="linux",
        arch="x86_64",
        snapshot=release_source,
    )
    runtime = read_exact(
        runtime_root / INVENTORY_NAME, max_bytes=65536, label="fixture runtime"
    )
    (runtime_root / INVENTORY_NAME).unlink()
    (runtime_root / "runtime-build-observations.json").unlink()
    native = runtime["cells"][0]
    unused = copy.deepcopy(native)
    unused["key"]["cargo_profile"] = "dev-fast"
    payloads = {
        row["name"]: (runtime_root / native["id"] / row["name"]).read_bytes()
        for row in native["files"]
    }
    archive = next(row for row in unused["files"] if row["role"] == "runtime_archive")
    payloads[archive["name"]] = b"unselected runtime buffer\n" * 16_384
    archive.update(
        size=len(payloads[archive["name"]]),
        sha256=hashlib.sha256(payloads[archive["name"]]).hexdigest(),
    )
    unused["id"] = distribution.runtime_cell_id(
        unused["kind"], unused["key"], unused["files"]
    )
    for name, data in payloads.items():
        path = runtime_root / unused["id"] / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
    wasm_payloads = {
        "manifest.json": ("wasm_generation_manifest", b"{}"),
        "runtime.wasm": ("wasm_shared_member", b"\0asm\x01\0\0\0"),
        "runtime.o": ("wasm_reloc_member", b"relocatable fixture"),
    }
    wasm = {
        "kind": distribution.WASM_RUNTIME_CELL,
        "key": {
            "target_triple": "wasm32-wasip1",
            "cargo_profile": "dev-fast",
            "stdlib_profile": "micro",
            "runtime_features": ["stdlib_micro"],
            "simd": False,
            "freestanding": False,
        },
        "files": [
            {
                "role": role,
                "name": name,
                "size": len(data),
                "sha256": hashlib.sha256(data).hexdigest(),
            }
            for name, (role, data) in sorted(wasm_payloads.items())
        ],
    }
    wasm["id"] = distribution.runtime_cell_id(wasm["kind"], wasm["key"], wasm["files"])
    for name, (_, data) in wasm_payloads.items():
        path = runtime_root / wasm["id"] / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
    runtime["cells"] = sorted((native, unused, wasm), key=lambda row: row["id"])
    records = []
    for name, producer in (
        ("molt-backend", compiler_payload.compiler_record),
        ("molt", compiler_payload.launcher_record),
        ("molt-wasm-facts", compiler_payload.wasm_facts_record),
    ):
        path = root / "bin" / name
        path.parent.mkdir(exist_ok=True)
        path.write_bytes((name + " fixture bytes").encode())
        path.chmod(0o755)
        records.append(producer(path, platform="linux", arch="x86_64"))
    source = compiler_payload.materialize_sources(
        root,
        repo_root=build_bundle.ROOT,
        snapshot=release_source,
        compiler=records[0],
        launcher=records[1],
        wasm_facts=records[2],
        runtime=runtime,
    )
    monkeypatch.setattr(
        distribution, "current_host_coordinate", lambda: ("linux", "x86_64")
    )
    installed = distribution.installed_compiler(source)
    assert installed is not None
    installed.verify_sources()
    installed.verify_runtime()
    return installed, native, wasm, unused


def test_release_target_and_download_authority_is_complete_and_exact() -> None:
    targets = release_model.release_targets()
    assert {(target.platform, target.arch) for target in targets} == {
        ("macos", "arm64"),
        ("macos", "x86_64"),
        ("linux", "x86_64"),
        ("linux", "aarch64"),
        ("windows", "x86_64"),
        ("windows", "arm64"),
    }
    assert all("latest" not in target.runner for target in targets)
    assert all("self-hosted" not in target.runner for target in targets)

    config = release_model.load_config()
    elan = config["downloads"]["elan"]
    # The pin lives only in config/release_supply_chain.toml; compare the
    # loader with an independent parse instead of restating the version.
    raw = tomllib.loads(
        (ROOT / "config" / "release_supply_chain.toml").read_text(encoding="utf-8")
    )["downloads"]["elan"]
    version = raw["version"]
    assert re.fullmatch(r"\d+\.\d+\.\d+", version)
    assert elan["version"] == version
    linux = elan["targets"]["x86_64-unknown-linux-gnu"]
    assert linux == raw["targets"]["x86_64-unknown-linux-gnu"]
    assert linux["url"] == (
        f"https://github.com/leanprover/elan/releases/download/v{version}/"
        "elan-x86_64-unknown-linux-gnu.tar.gz"
    )
    assert re.fullmatch(r"[0-9a-f]{64}", linux["sha256"])
    assert linux["size"] > 0
    assert (linux["archive"], linux["member"]) == ("tar.gz", "elan-init")


def test_release_and_deployment_python_tools_are_exact_hash_locked() -> None:
    from packaging.requirements import Requirement

    pyproject = tomllib.loads((ROOT / "pyproject.toml").read_text(encoding="utf-8"))
    declared_groups = {
        "build": pyproject["build-system"]["requires"],
        "release": pyproject["dependency-groups"]["release"],
        "deployment": pyproject["dependency-groups"]["deployment"],
    }
    expected_names = {
        "build": {"setuptools", "setuptools-rust", "wheel"},
        "release": {"auditwheel", "delocate", "setuptools", "wheel"},
        "deployment": {"modal"},
    }
    lock = tomllib.loads((ROOT / "uv.lock").read_text(encoding="utf-8"))
    packages = {package["name"]: package for package in lock["package"]}
    for group, requirements in declared_groups.items():
        parsed = [Requirement(requirement) for requirement in requirements]
        assert {requirement.name for requirement in parsed} == expected_names[group]
        assert len(parsed) == len(expected_names[group])
        for requirement in parsed:
            specifiers = list(requirement.specifier)
            assert len(specifiers) == 1
            specifier = specifiers[0]
            assert specifier.operator == "==" and "*" not in specifier.version
            assert requirement.url is None and not requirement.extras
            expected_marker = {
                "auditwheel": 'sys_platform == "linux"',
                "delocate": 'sys_platform == "darwin"',
            }.get(requirement.name)
            assert (
                str(requirement.marker) if requirement.marker else None
            ) == expected_marker
            package = packages[requirement.name]
            assert package["version"] == specifier.version
            distributions = [package.get("sdist"), *package.get("wheels", [])]
            assert distributions
            assert all(
                distribution
                and str(distribution.get("hash", "")).startswith("sha256:")
                and distribution.get("size", 0) > 0
                for distribution in distributions
            )


class _Response:
    def __init__(self, payload: bytes) -> None:
        self.payload = payload
        self.offset = 0

    def __enter__(self) -> _Response:
        return self

    def __exit__(self, *_args: object) -> None:
        return None

    def read(self, size: int) -> bytes:
        chunk = self.payload[self.offset : self.offset + size]
        self.offset += len(chunk)
        return chunk


def test_pinned_tool_fetch_checks_size_and_digest(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    payload = b"exact-tool-payload"
    manifest = tmp_path / "release.toml"
    manifest.write_text(
        'schema = "molt.release-supply-chain.v1"\n'
        "[downloads.test]\n"
        'version = "1"\n'
        "[downloads.test.targets.host]\n"
        'url = "https://github.com/example/tool/releases/download/v1/tool"\n'
        f'sha256 = "{hashlib.sha256(payload).hexdigest()}"\n'
        f"size = {len(payload)}\n",
        encoding="utf-8",
    )
    monkeypatch.setattr(fetch_pinned_tool, "MANIFEST", manifest)
    monkeypatch.setattr(
        fetch_pinned_tool.urllib.request,
        "urlopen",
        lambda *_args, **_kwargs: _Response(payload),
    )
    output = tmp_path / "download" / "tool"
    fetch_pinned_tool.fetch("test", "host", output)
    assert output.read_bytes() == payload

    manifest.write_text(
        manifest.read_text(encoding="utf-8").replace(
            f"size = {len(payload)}", "size = 1"
        ),
        encoding="utf-8",
    )
    with pytest.raises(ValueError, match="size mismatch"):
        fetch_pinned_tool.fetch("test", "host", output)


def test_release_plan_requires_exact_project_tag_and_source(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(release_authority, "_project_version", lambda: "0.0.001")

    def exact_git(*args: str) -> str:
        if args == ("rev-parse", "HEAD"):
            return "a" * 40
        if args == ("tag", "--points-at", "HEAD", "--list", "v0.0.001"):
            return "v0.0.001"
        if args == clean_checkout_status_arguments() or args == (
            "merge-base",
            "--is-ancestor",
            "a" * 40,
            "origin/main",
        ):
            return ""
        raise AssertionError(args)

    epoch_queries = []

    def epoch(root, commit):
        epoch_queries.append((root, commit))
        return 1700000000

    monkeypatch.setattr(release_authority, "source_commit_epoch", epoch)
    monkeypatch.setattr(release_authority, "_git", exact_git)
    plan = release_authority.resolve_source("v0.0.001", "a" * 40)
    assert plan["version"] == "0.0.001"
    assert plan["source_date_epoch"] == "1700000000"
    assert epoch_queries == [(release_authority.ROOT, "a" * 40)]
    assert plan["release_exit_archive"] == release_model.release_exit_archive_filename(
        "a" * 40
    )
    assert plan["release_line"] == "pre-1.0"
    assert "phase_exit_manifest" not in plan and "phase_exit_attestation" not in plan
    assert "matrix" not in plan  # Source resolution alone never admits release builds.

    monkeypatch.setattr(
        release_authority,
        "_git",
        lambda *args: "a" * 40 if args == ("rev-parse", "HEAD") else "",
    )
    with pytest.raises(ValueError, match="not the exact v0.0.001 tag"):
        release_authority.resolve_source("0.0.001", "a" * 40)


@pytest.mark.parametrize("version", ["1.0.0", "2.1.0"])
def test_stable_release_requires_green_h0_phase_exit(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, version: str
) -> None:
    from tools import phase_exit_manifest as pem

    monkeypatch.setattr(
        release_evidence,
        "verify_release_exit_manifest",
        lambda *_a, **_k: release_exit_gate.ReleaseGateReport(
            "a" * 40, "PASS", True, (), (), version
        ),
    )
    bundle = tmp_path / "release-exit.json"
    bundle.touch()
    with pytest.raises(ValueError, match="requires a green H0 phase-exit manifest"):
        release_evidence.verify_evidence(bundle, version=version, source_sha="a" * 40)

    phase = tmp_path / "H0.json"
    phase.write_text(
        json.dumps(
            {
                "signed_attestation": {
                    "path": release_model.phase_exit_attestation_filename("a" * 40)
                }
            }
        ),
        encoding="utf-8",
    )
    monkeypatch.setattr(
        pem,
        "verify_phase_manifest",
        lambda *_a, **_k: pem.PhaseReport(
            "H0", "a" * 40, False, ("legacy: legacy_count is 5, not 0",)
        ),
    )
    with pytest.raises(
        ValueError, match="H0 phase exit is not green.*legacy_count is 5"
    ):
        release_evidence.verify_evidence(
            bundle, version=version, source_sha="a" * 40, phase_manifest=phase
        )

    monkeypatch.setattr(
        pem,
        "verify_phase_manifest",
        lambda *_a, **_k: pem.PhaseReport("H0", "a" * 40, True, ()),
    )
    with pytest.raises(ValueError, match="full v1 release acceptance is incomplete"):
        release_evidence.verify_evidence(
            bundle, version=version, source_sha="a" * 40, phase_manifest=phase
        )


@pytest.mark.parametrize(
    ("source_version", "requested_version", "expected"),
    [
        ("0.0.1", "0.0.1", None),
        ("0.0.1", " v0.0.1 ", None),
        ("1.0.0", "v1.0.0", "requires a green H0 phase-exit manifest"),
        ("0.0.1", "1.0.0", "expected '1.0.0', got '0.0.1'"),
        ("1.0.0", "0.0.1", "expected '0.0.1', got '1.0.0'"),
        ("0.0.001", "0.0.1", "expected '0.0.1', got '0.0.001'"),
        (None, "0.0.1", "expected '0.0.1', got None"),
    ],
)
def test_evidence_version_binding_precedes_phase_admission(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    source_version: str | None,
    requested_version: str,
    expected: str | None,
) -> None:
    """Source-version substitution refuses before H0 or provider admission."""
    report = release_exit_gate.ReleaseGateReport(
        source_sha="a" * 40,
        status="PASS",
        passed=True,
        problems=(),
        open_findings=(),
        version=source_version,
    )
    monkeypatch.setattr(
        release_exit_gate, "verify_release_bundle", lambda *_a, **_k: report
    )
    if expected is None:
        release_evidence.verify_evidence(
            tmp_path / "release-exit.json",
            source_sha="a" * 40,
            version=requested_version,
        )
        with pytest.raises(ValueError, match="refuse H0"):
            release_evidence.verify_evidence(
                tmp_path / "release-exit.json",
                source_sha="a" * 40,
                version=requested_version,
                phase_manifest=tmp_path / "H0.json",
            )
        return
    with pytest.raises(ValueError, match=re.escape(expected)):
        release_evidence.verify_evidence(
            tmp_path / "release-exit.json",
            source_sha="a" * 40,
            version=requested_version,
        )


def test_release_input_selection_requires_exact_cardinality(tmp_path: Path) -> None:
    with pytest.raises(ValueError, match="exactly one"):
        release_authority.select_one(tmp_path, "*.whl")
    only = tmp_path / "only.whl"
    only.touch()
    assert release_authority.select_one(tmp_path, "*.whl") == only
    (tmp_path / "duplicate.whl").touch()
    with pytest.raises(ValueError, match="only.whl"):
        release_authority.select_one(tmp_path, "*.whl")


@pytest.fixture
def release_source(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    return _prepare_release_source(tmp_path, monkeypatch)


def _prepare_release_source(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, *, extra_files=None
):
    root = tmp_path / "source-repo"
    root.mkdir()
    for name in compiler_payload.REQUIRED_MARKERS:
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("# fixture\n", encoding="utf-8")
    (root / "rust-toolchain.toml").write_bytes(b'[toolchain]\nchannel="1.96.1"\n')
    stage_release_lane_authorities(root)
    for name, data in (extra_files or {}).items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
    for args in (
        ("init",),
        ("-c", "core.autocrlf=false", "add", "."),
        (
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            "source",
        ),
    ):
        _COMMANDS.run(
            ["git", *args], cwd=root, check=True, capture_output=True, timeout=30
        )
    commit = _COMMANDS.check_output(
        ["git", "rev-parse", "HEAD"], cwd=root, text=True, encoding="utf-8"
    ).strip()
    snapshot = compiler_payload.source_snapshot(root, commit)
    # Synthetic transport identities are not semantic/release acceptance proof.
    snapshot = replace(snapshot, source_sha="a" * 40)
    monkeypatch.setattr(build_bundle, "ROOT", root)
    monkeypatch.setattr(release_authority, "ROOT", root)
    monkeypatch.setattr(
        compiler_payload, "validate_native_binary_architecture", lambda *_: None
    )
    monkeypatch.setattr(release_authority, "source_snapshot", lambda *_: snapshot)
    # Transport fixtures carry placeholder bytes, not binaries: the binary
    # audit and receipt/source binding have their own real-input tests.
    monkeypatch.setattr(
        build_bundle, "derive_bundle_wheel_compatibility", _fixture_compatibility
    )
    monkeypatch.setattr(build_bundle, "audit_wheel", _fixture_compatibility)
    monkeypatch.setattr(
        build_bundle, "_verify_runtime_cell_semantics", lambda *_args: None
    )
    monkeypatch.setattr(
        compiler_payload,
        "_stage_stdlib_source_summaries",
        lambda bundle, _source, **_compiler: stage_stdlib_source_summaries_fixture(
            bundle
        ),
    )

    return snapshot


def test_release_source_python_admits_dependencies_without_site_startup(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    source = tmp_path / "staged"
    source.mkdir()
    dependencies = tmp_path / "dependencies"
    dependencies.mkdir()
    ambient = tmp_path / "ambient"
    ambient.mkdir()
    (dependencies / "selected_dependency.py").write_text(
        "value = 42\n", encoding="utf-8"
    )
    (dependencies / "exec-on-site.pth").write_text(
        "import sys; sys.exit('unexpected site startup')\n", encoding="utf-8"
    )
    (ambient / "ambient_dependency.py").write_text("value = 0\n", encoding="utf-8")
    (source / "main.py").write_text(
        "import importlib.util\n"
        "from selected_dependency import value\n"
        "assert importlib.util.find_spec('ambient_dependency') is None\n"
        "print(value)\n",
        encoding="utf-8",
    )
    monkeypatch.setattr(
        git_source_snapshot.sysconfig, "get_path", lambda _: dependencies
    )
    result = git_source_snapshot.run_git_source_python(
        source,
        "main.py",
        [],
        environment=ProcessEnvironment(os.environ).updated(
            {"PYTHONPATH": str(ambient)}
        ),
        timeout=30,
    )
    assert result.returncode == 0, result.stderr
    assert result.stdout == "42\n"
    assert not (dependencies / "__pycache__").exists()


def test_compiler_snapshot_excludes_only_development_evidence_before_blob_reads(
    tmp_path, monkeypatch
):
    omitted = "config/cpython_stdlib_snapshot.json"
    evidence = b"repository source evidence\n" * 65_536
    retained = {
        "config/runtime-policy.toml": b"enabled = true\n",
        "config/cpython_stdlib_snapshot.json.signature": b"distinct exact path\n",
    }
    observed = set()
    original = git_source_snapshot._map_git_blobs

    def observe_reads(git, root, environment, rows, consume):
        selected = {row[0].as_posix() for row in rows}
        assert omitted not in selected
        observed.update(selected)
        return original(git, root, environment, rows, consume)

    monkeypatch.setattr(git_source_snapshot, "_map_git_blobs", observe_reads)
    snapshot = _prepare_release_source(
        tmp_path, monkeypatch, extra_files={omitted: evidence, **retained}
    )
    files = {entry.relative.as_posix(): entry for entry in snapshot.files}
    assert omitted not in files
    assert compiler_payload.REQUIRED_MARKERS <= files.keys()
    assert retained.keys() <= files.keys()
    assert set(files) == observed
    root = tmp_path / "source-repo"
    commit = _COMMANDS.check_output(
        ["git", "rev-parse", "HEAD"],
        cwd=root,
        text=True,
        encoding="utf-8",
        timeout=30,
    ).strip()
    # The selected byte limit is exact: even one excluded byte counted before
    # selection would reject the second capture.
    monkeypatch.setattr(compiler_payload, "MAX_SOURCE_BYTES", snapshot.total_bytes)
    selected = compiler_payload.source_snapshot(root, commit)
    assert selected.files == snapshot.files
    assert (root / omitted).read_bytes() == evidence
    git_path = shutil.which("git")
    assert git_path is not None
    git = Path(git_path)
    destination = tmp_path / "selected-source"
    git_source_snapshot.materialize_git_source_snapshot(
        selected, destination, repo_root=root, git=git, environment=os.environ
    )
    selected.verify(destination)
    assert not (destination / omitted).exists()
    for name, expected in retained.items():
        assert (destination / name).read_bytes() == expected

    arguments = dict(
        git=git,
        environment=os.environ,
        pathspecs=compiler_payload.SOURCE_PATHS,
        required_markers=compiler_payload.REQUIRED_MARKERS,
        max_files=len(selected.files) + 1,
        max_bytes=selected.total_bytes + len(evidence),
    )
    with pytest.raises(ValueError, match="missing required markers: LICENSE"):
        git_source_snapshot.capture_git_source_snapshot(
            root, commit, excluded_paths=frozenset({omitted, "LICENSE"}), **arguments
        )
    with pytest.raises(ValueError):
        git_source_snapshot.capture_git_source_snapshot(
            root, commit, excluded_paths=frozenset({"../outside"}), **arguments
        )
    # Generic/staged consumers retain the old default; the release owner alone
    # declares this omission. Exercise the real Git reader, not an alias filter.
    monkeypatch.setattr(git_source_snapshot, "_map_git_blobs", original)
    complete = git_source_snapshot.capture_git_source_snapshot(
        root, commit, **arguments
    )
    full_files = {entry.relative.as_posix(): entry for entry in complete.files}
    assert full_files[omitted].sha256 == hashlib.sha256(evidence).hexdigest()
    assert full_files.keys() == files.keys() | {omitted}


@pytest.mark.parametrize(
    "corruption",
    [
        None,
        "header",
        "missing",
        "type",
        "size",
        "separator",
        "truncated",
        "hash",
        "extra",
    ],
)
def test_git_blob_batch_keeps_exact_framing(corruption):
    # Binary body delimiters are not framing; declared byte lengths are.
    bodies = [b"first\x00\r\nlast", b""]
    objects = [
        (hashlib.sha1(f"blob {len(body)}\0".encode() + body).hexdigest(), len(body))
        for body in bodies
    ]
    header = f"{objects[0][0]} blob {objects[0][1]}\n".encode()
    stream = b"".join(
        f"{oid} blob {size}\n".encode() + body + b"\n"
        for (oid, size), body in zip(objects, bodies, strict=True)
    )
    if corruption == "header":
        stream = stream.replace(header, header.replace(b" ", b"\t", 1), 1)
    elif corruption == "missing":
        stream = f"{objects[0][0]} missing\n".encode()
    elif corruption == "type":
        stream = stream.replace(b" blob ", b" tree ", 1)
    elif corruption == "size":
        stream = stream.replace(header, f"{objects[0][0]} blob 999\n".encode(), 1)
    elif corruption == "separator":
        end = len(header) + len(bodies[0])
        stream = stream[:end] + b"!" + stream[end + 1 :]
    elif corruption == "truncated":
        stream = stream[:-1]
    elif corruption == "hash":
        stream = stream.replace(b"first", b"other", 1)
    elif corruption == "extra":
        stream += b"unexpected\n"

    class BoundedHeaderStream(io.BytesIO):
        def readline(self, size=-1):
            assert 0 < size <= len(header) + 1, "batch headers need bounded reads"
            return super().readline(size)

    if corruption is None:
        assert list(read_git_blob_batch(BoundedHeaderStream(stream), objects)) == [
            (body, hashlib.sha256(body).hexdigest()) for body in bodies
        ]
    else:
        with pytest.raises(ValueError, match="Git source snapshot"):
            list(read_git_blob_batch(BoundedHeaderStream(stream), objects))


def test_guarded_git_snapshot_preserves_binary_blobs_beyond_capture_tail(tmp_path):
    root = tmp_path / "repository"
    root.mkdir()
    original = {"payload.bin": bytes(range(256)) * 513, "empty": b""}
    for name, data in original.items():
        (root / name).write_bytes(data)
    git = shutil.which("git")
    assert git is not None
    for args in (
        ("init",),
        ("-c", "core.autocrlf=false", "add", "."),
        (
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            f"core.hooksPath={root / 'no-hooks'}",
            "commit",
            "-m",
            "binary source",
        ),
    ):
        _COMMANDS.run(
            [git, *args], cwd=root, capture_output=True, check=True, timeout=30
        )
    commit = _COMMANDS.check_output(
        [git, "rev-parse", "HEAD"], cwd=root, text=True, timeout=30, encoding="utf-8"
    ).strip()
    snapshot = git_source_snapshot.capture_git_source_snapshot(
        root,
        commit,
        git=Path(git),
        environment=os.environ,
        max_files=len(original),
        max_bytes=sum(map(len, original.values())),
    )
    assert {item.relative.as_posix(): item.sha256 for item in snapshot.files} == {
        name: hashlib.sha256(data).hexdigest() for name, data in original.items()
    }
    # The commit remains the source authority, even if the working file changes.
    (root / "payload.bin").write_bytes(b"uncommitted replacement")
    destination = tmp_path / "materialized"
    git_source_snapshot.materialize_git_source_snapshot(
        snapshot,
        destination,
        repo_root=root,
        git=Path(git),
        environment=os.environ,
    )
    assert {path.name: path.read_bytes() for path in destination.iterdir()} == original
    # A missing Git object must fail without publishing a partial source tree.
    missing = replace(snapshot.files[0], blob_oid="0" * len(snapshot.files[0].blob_oid))
    invalid = replace(snapshot, files=(missing, *snapshot.files[1:]))
    rejected = tmp_path / "rejected"
    with pytest.raises(ValueError, match="blob header is invalid"):
        git_source_snapshot.materialize_git_source_snapshot(
            invalid,
            rejected,
            repo_root=root,
            git=Path(git),
            environment=os.environ,
        )
    assert not rejected.exists()
    assert not list(tmp_path.glob(".source-*"))


@pytest.fixture
def staged_source_repository(tmp_path: Path):
    root = tmp_path / "repository"
    root.mkdir()
    git = shutil.which("git")
    assert git is not None

    def run(*arguments: str, environment=None, **options):
        return _COMMANDS.run(
            [git, *arguments],
            cwd=root,
            env=environment,
            capture_output=True,
            check=True,
            timeout=30,
            **options,
        )

    run("init")
    (root / "source.py").write_bytes(b"staged source\n")
    run("add", "source.py")
    return root, Path(git), run


def _capture_staged_fixture(root: Path, git: Path, environment=None):
    return git_source_snapshot.capture_git_index_source_snapshot(
        root,
        git=git,
        environment=os.environ if environment is None else environment,
        max_files=10,
        max_bytes=1024,
    )


def test_staged_snapshot_preserves_index_and_uses_git_semantics(
    staged_source_repository, tmp_path: Path
) -> None:
    root, git, run = staged_source_repository
    (root / "intent.py").write_bytes(b"not staged\n")
    run("add", "--intent-to-add", "intent.py")
    run("update-index", "--split-index")
    before = (root / ".git" / "index").read_bytes()
    head = (root / ".git" / "HEAD").read_bytes()
    (root / "source.py").write_bytes(b"unstaged source\n")
    snapshot = _capture_staged_fixture(root, git)
    snapshot.verify_index(repo_root=root, git=git, environment=os.environ)
    assert [item.relative.as_posix() for item in snapshot.files] == ["source.py"]
    destination = tmp_path / "captured"
    git_source_snapshot.materialize_git_source_snapshot(
        snapshot, destination, repo_root=root, git=git, environment=os.environ
    )
    assert (destination / "source.py").read_bytes() == b"staged source\n"
    assert (root / ".git" / "index").read_bytes() == before
    assert (root / ".git" / "HEAD").read_bytes() == head


@pytest.mark.skipif(
    os.name == "nt",
    reason="Win32 path normalization strips trailing spaces, so the "
    "whitespace-named index is the same file as the plain one",
)
def test_staged_snapshot_preserves_external_index_path_whitespace(
    staged_source_repository, tmp_path: Path
) -> None:
    root, git, run = staged_source_repository
    plain = tmp_path / "selected-index"
    selected = tmp_path / "selected-index "
    original = (root / ".git" / "index").read_bytes()
    plain.write_bytes(original)
    selected.write_bytes(original)
    environment = {**os.environ, "GIT_INDEX_FILE": str(selected)}
    (root / "other.py").write_bytes(b"other staged source\n")
    run("add", "other.py", environment=environment)
    before = selected.read_bytes()
    snapshot = _capture_staged_fixture(root, git, environment)
    assert {item.relative.as_posix() for item in snapshot.files} == {
        "source.py",
        "other.py",
    }
    snapshot.verify_index(repo_root=root, git=git, environment=environment)
    assert selected.read_bytes() == before
    assert plain.read_bytes() == (root / ".git" / "index").read_bytes() == original
    with pytest.raises(ValueError, match="selection changed"):
        snapshot.verify_index(
            repo_root=root,
            git=git,
            environment={**environment, "GIT_INDEX_FILE": str(plain)},
        )


@pytest.mark.skipif(os.name == "nt", reason="executable POSIX hook negative control")
@pytest.mark.slow
def test_staged_snapshot_does_not_execute_repository_hooks(
    staged_source_repository,
) -> None:
    import shlex

    root, git, run = staged_source_repository
    sentinel = root / "hook-executed"
    hooks = root / "configured-hooks"
    hooks.mkdir()
    for name in ("post-index-change", "fsmonitor"):
        hook = hooks / name
        hook.write_text(
            "#!/bin/sh\nprintf invoked >> " + shlex.quote(str(sentinel)) + "\n",
            encoding="utf-8",
        )
        hook.chmod(0o755)
    run("config", "core.hooksPath", str(hooks))
    run("config", "core.fsmonitor", str(hooks / "fsmonitor"))
    before = (root / ".git" / "index").read_bytes()
    snapshot = _capture_staged_fixture(root, git)
    snapshot.verify_index(repo_root=root, git=git, environment=os.environ)
    assert not sentinel.exists()
    assert (root / ".git" / "index").read_bytes() == before
    # Demonstrate that the configured hook really executes without admission.
    run("write-tree")
    assert sentinel.read_bytes()


def test_staged_publication_fence_excludes_real_git_writer(
    staged_source_repository,
) -> None:
    root, git, run = staged_source_repository
    snapshot = _capture_staged_fixture(root, git)
    index = root / ".git" / "index"
    before = index.read_bytes()
    lock = index.with_name("index.lock")
    with git_source_snapshot.fenced_git_index(
        snapshot, repo_root=root, git=git, environment=os.environ
    ):
        with pytest.raises(subprocess.CalledProcessError):
            run("update-index", "--assume-unchanged", "source.py")
        assert lock.is_file()
        assert index.read_bytes() == before
    assert not lock.exists()
    run("update-index", "--assume-unchanged", "source.py")
    assert b"h source.py" in run("ls-files", "-v").stdout


def test_staged_publication_fence_preserves_existing_lock_and_rejects_drift(
    staged_source_repository,
) -> None:
    root, git, run = staged_source_repository
    snapshot = _capture_staged_fixture(root, git)
    lock = root / ".git" / "index.lock"
    lock.write_bytes(b"operator lock")
    with pytest.raises(FileExistsError):
        with git_source_snapshot.fenced_git_index(
            snapshot, repo_root=root, git=git, environment=os.environ
        ):
            pytest.fail("existing lock must prevent publication")
    assert lock.read_bytes() == b"operator lock"
    lock.unlink()
    (root / "source.py").write_bytes(b"new staged source\n")
    run("add", "source.py")
    with pytest.raises(ValueError, match="staged source changed"):
        with git_source_snapshot.fenced_git_index(
            snapshot, repo_root=root, git=git, environment=os.environ
        ):
            pytest.fail("drift must prevent publication")
    assert not lock.exists()


@pytest.mark.parametrize("object_format", ["sha1", "sha256"])
def test_git_snapshot_rejects_valid_loose_blob_under_wrong_object_id(
    tmp_path: Path, object_format: str
) -> None:
    import zlib

    root = tmp_path / "repository"
    root.mkdir()
    git = shutil.which("git")
    assert git is not None

    def run(*arguments: str):
        return _COMMANDS.run(
            [git, *arguments], cwd=root, capture_output=True, check=True, timeout=30
        )

    run("init", f"--object-format={object_format}")
    (root / "source.py").write_bytes(b"staged source\n")
    run("add", "source.py")
    snapshot = _capture_staged_fixture(root, Path(git))
    entry = snapshot.files[0]
    replacement = b"forged source\n"
    assert len(replacement) == entry.size
    loose_object = root / ".git" / "objects" / entry.blob_oid[:2] / entry.blob_oid[2:]
    loose_object.chmod(0o644)
    loose_object.write_bytes(
        zlib.compress(f"blob {len(replacement)}\0".encode("ascii") + replacement)
    )
    # Git can frame and return this valid object body under the wrong pathname.
    assert run("cat-file", "blob", entry.blob_oid).stdout == replacement
    for read in (
        lambda: _capture_staged_fixture(root, Path(git)),
        lambda: git_source_snapshot.read_git_source_file(
            snapshot,
            "source.py",
            repo_root=root,
            git=Path(git),
            environment=os.environ,
            max_bytes=1024,
        ),
    ):
        with pytest.raises(ValueError, match="does not match its object ID"):
            read()


@pytest.mark.parametrize("platform", ["linux", "windows"])
def test_bundle_archives_are_byte_reproducible(
    tmp_path: Path, platform: str, monkeypatch: pytest.MonkeyPatch
) -> None:
    omitted = "config/cpython_stdlib_snapshot.json"
    retained = "config/cpython_stdlib_snapshot.json.signature"
    release_source = _prepare_release_source(
        tmp_path,
        monkeypatch,
        extra_files={
            omitted: b"development-only evidence",
            retained: b"retained config",
        },
    )
    pure_wheel = _wheel(tmp_path / "molt-0.0.1-py3-none-any.whl", "0.0.1")
    wheels = []
    worker = tmp_path / ("molt-worker.exe" if platform == "windows" else "molt-worker")
    worker.write_bytes(b"worker-binary")
    suffix = "zip" if platform == "windows" else "tar.gz"
    first = tmp_path / f"first.{suffix}"
    second = tmp_path / f"second.{suffix}"
    cells = _runtime_cells(
        tmp_path / "runtime-cells",
        platform=platform,
        arch="x86_64",
        snapshot=release_source,
    )
    llvm_inputs = llvm_input_fixture(release_source, platform=platform, arch="x86_64")
    if platform == "linux":
        _with_static_dependency(llvm_inputs)
    for output in (first, second):
        wheel = build_bundle.build_bundle(
            version="0.0.1",
            platform=platform,
            worker=worker,
            kind="molt",
            output=output,
            source_date_epoch=1_700_000_000,
            arch="x86_64",
            compiler=worker,
            launcher=worker,
            wasm_facts=worker,
            snapshot=release_source,
            runtime_cells=cells,
            pure_wheel=pure_wheel,
            wheel_output_dir=tmp_path / f"wheel-{output.stem}",
            llvm_inputs=llvm_inputs,
        )
        assert wheel is not None
        wheels.append(wheel)
    assert first.read_bytes() == second.read_bytes()
    assert wheels[0].read_bytes() == wheels[1].read_bytes()
    extracted = tmp_path / "extracted"
    verify_consumer._extract(first, extracted)
    bundle = extracted / "molt-0.0.1"
    assert (
        json.loads((bundle / "share/molt/system-dependencies.json").read_bytes())
        == llvm_inputs["system_static_dependencies"]
    )
    for dependency in llvm_inputs["system_static_dependencies"]:
        for notice in dependency["notices"]:
            relative = (
                "share/molt/system-dependencies/libsample-dev/amd64/" + notice["path"]
            )
            expected_notice = base64.b64decode(notice["content_base64"])
            assert (bundle / relative).read_bytes() == expected_notice
            with zipfile.ZipFile(wheels[0]) as archive:
                assert (
                    archive.read(
                        "molt-0.0.1.data/data/share/molt/distribution/" + relative
                    )
                    == expected_notice
                )
    assert not (bundle / "lib/molt/bootstrap.py").exists()
    assert not (bundle / "share/molt/wheels").exists()
    assert not (bundle / "source" / omitted).exists()
    assert (bundle / "source" / retained).read_bytes() == b"retained config"
    manifest = json.loads(
        (bundle / "source" / compiler_payload.MANIFEST_NAME).read_text(encoding="utf-8")
    )
    names = {row["path"] for row in manifest["files"]}
    assert omitted not in names and retained in names
    with zipfile.ZipFile(wheels[0]) as archive:
        source = "molt-0.0.1.data/data/share/molt/distribution/source/"
        assert source + omitted not in archive.namelist()
        assert archive.read(source + retained) == b"retained config"
        wheel_manifest = json.loads(
            archive.read(source + compiler_payload.MANIFEST_NAME)
        )
        assert wheel_manifest == manifest


def test_consumer_extraction_rejects_archive_escape(tmp_path: Path) -> None:
    archive = tmp_path / "poison.zip"
    with zipfile.ZipFile(archive, "w") as handle:
        handle.writestr("../escape", "poison")
    with pytest.raises(ValueError, match="escapes extraction root"):
        verify_consumer._extract(archive, tmp_path / "extract")
    assert not (tmp_path / "escape").exists()


@pytest.fixture
def release_evidence_inputs(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> dict[str, object]:
    monkeypatch.setattr(release_authority, "source_commit_epoch", lambda *_: 1700000000)
    # Transport/admission unit fixture: semantic producers are tested by their
    # owning gate suite. No fixture is release acceptance evidence.
    monkeypatch.setattr(release_authority, "_project_version", lambda: "1.0.001")
    monkeypatch.setattr(
        release_authority,
        "_git",
        lambda *args: {
            ("rev-parse", "HEAD"): "a" * 40,
            ("tag", "--points-at", "HEAD", "--list", "v1.0.001"): "v1.0.001",
            clean_checkout_status_arguments(): "",
            ("merge-base", "--is-ancestor", "a" * 40, "origin/main"): "",
        }[args],
    )
    monkeypatch.setattr(
        release_exit_gate,
        "verify_release_bundle",
        lambda manifest, **kwargs: release_exit_gate.ReleaseGateReport(
            json.loads(manifest.read_text(encoding="utf-8"))["source_sha"],
            "PASS",
            True,
            (),
            (),
            "1.0.001",
        ),
    )
    monkeypatch.setattr(
        release_evidence, "verify_e3_provenance", lambda *_a, **_k: None
    )
    monkeypatch.setattr(release_evidence, "verify_provenance", lambda *_a, **_k: None)
    monkeypatch.setattr(release_authority, "verify_remote_tag", lambda *_a, **_k: None)
    evidence_root = tmp_path / "evidence"
    evidence_root.mkdir()
    evidence = evidence_root / "release-exit.json"
    evidence.write_text(json.dumps({"source_sha": "a" * 40}), encoding="utf-8")
    archive = tmp_path / release_model.release_exit_archive_filename("a" * 40)
    release_evidence.archive_release_exit(
        manifest=evidence,
        source_sha="a" * 40,
        source_date_epoch=1_700_000_000,
        output=archive,
    )
    # This stable transport fixture supplies its H0 and full-acceptance boundary.
    from tools import phase_exit_manifest as pem

    monkeypatch.setattr(
        pem,
        "verify_phase_manifest",
        lambda *_a, **_k: pem.PhaseReport("H0", "a" * 40, True, ()),
    )
    monkeypatch.setattr(
        release_evidence, "verify_full_release_acceptance", lambda *_a, **_k: None
    )
    phase_root = tmp_path / "phase"
    phase_root.mkdir()
    attestation = phase_root / release_model.phase_exit_attestation_filename("a" * 40)
    attestation.write_text("{}", encoding="utf-8")
    phase_manifest = phase_root / release_model.phase_exit_filename("a" * 40)
    phase_manifest.write_text(
        json.dumps({"signed_attestation": {"path": attestation.name}}),
        encoding="utf-8",
    )
    return dict(
        version="1.0.001",
        source_sha="a" * 40,
        source_date_epoch=1_700_000_000,
        release_exit_archive=archive,
        release_exit_sha256=release_model.sha256_file(archive),
        phase_exit_manifest=phase_manifest,
    )


def _assemble_transport_inputs(
    tmp_path: Path,
    snapshot: compiler_payload.GitSourceSnapshot,
    *,
    version: str = "1.0.001",
    preview: bool = False,
) -> tuple[Path, Path]:
    from packaging.version import Version

    wheel = _wheel(tmp_path / f"molt-{version}-py3-none-any.whl", str(Version(version)))
    candidate_root = tmp_path / "candidates"
    candidate_root.mkdir()
    for target in release_model.release_targets():
        if preview and target.id not in {"macos-arm64", "linux-x86_64"}:
            continue
        primary = tmp_path / target.id / "primary"
        secondary = tmp_path / target.id / "secondary"
        for native_root in (primary, secondary):
            native_build_fixture(
                native_root, snapshot, platform=target.platform, arch=target.arch
            )
        cells = {
            lane: _runtime_cells(
                tmp_path / target.id / f"runtime-{lane}",
                platform=target.platform,
                arch=target.arch,
                snapshot=snapshot,
            )
            for lane in ("primary", "secondary")
        }
        output = candidate_root / target.id
        candidate = release_authority.assemble_candidate(
            target_id=target.id,
            version=version,
            source_sha="a" * 40,
            source_date_epoch=1_700_000_000,
            wheel=wheel,
            primary_native_build=primary,
            secondary_native_build=secondary,
            primary_runtime_cells=cells["primary"],
            secondary_runtime_cells=cells["secondary"],
            output=output,
        )
        if preview:
            backend = "wasm" if target.id == "macos-arm64" else "native"
            lane = (
                backend,
                backend,
                "release",
                "wasm-release" if backend == "wasm" else "release-output",
                "release",
            )
            proof = _consumer_transport_receipt(
                candidate, python_minor="3.15", lane_values=(lane,)
            )
        else:
            proof = _consumer_transport_receipt(candidate)
        release_model.write_json(output / "consumer-verification.json", proof)
        from tools.release import consumer_replay

        evidence = output / "consumer-evidence"
        evidence.mkdir()
        (evidence / "replay.json").write_bytes(_transport_replay_bytes(candidate))
        for owner, coordinate in [
            *(("bundle", row) for row in proof["python_proofs"]),
            ("pip", proof["pip_proof"]),
        ]:
            record = (
                output
                / _transport_compilation_reference(
                    candidate, owner, coordinate["python"]
                )["path"]
            )
            record.parent.mkdir(parents=True)
            record.write_bytes(
                _transport_compilation_bytes(candidate, owner, coordinate["python"])
            )
            cold = record.parent.with_name(record.parent.name + "-cold") / record.name
            cold.parent.mkdir(parents=True)
            cold.write_bytes(record.read_bytes())
        from tools.proof_queue_pkg import custody_cas

        resource = tmp_path / "transport-resource"
        resource.write_bytes(b"transport fixture")
        custody_cas.put_file(
            output / "execution-inputs", resource, logical_name="payload"
        )
        consumer_replay.publish_archive(
            candidate_dir=output,
            receipt=output / "consumer-verification.json",
            candidate=candidate,
        )

    return wheel, candidate_root


@pytest.fixture
def consumer_transport_boundary(monkeypatch):
    """Metadata transport fixture; never a sealed execution/absence oracle.

    The owning sealed-root tests exercise rejection with real retained bytes.
    This suite already substitutes compiler and release-exit execution; retain
    its independent envelope/archive/matrix assertions at the same boundary.
    """
    from tools.release import consumer_replay

    def validate(reference, **kwargs):
        expected = _transport_replay_reference(kwargs["candidate"])
        if reference != expected or (
            kwargs["evidence_root"] / reference["path"]
        ).read_bytes() != _transport_replay_bytes(kwargs["candidate"]):
            raise ValueError("standalone transport fixture reference differs")

    monkeypatch.setattr(
        consumer_replay, "provision_verifier", lambda: (Path("/fixture-supervisor"), {})
    )
    monkeypatch.setattr(consumer_replay, "validate", validate)

    def validate_compilation(reference, **kwargs):
        candidate, owner, minor = (
            kwargs["candidate"],
            kwargs["owner"],
            kwargs["proof"]["python"],
        )
        if reference != _transport_compilation_reference(candidate, owner, minor) or (
            kwargs["evidence_root"] / reference["path"]
        ).read_bytes() != _transport_compilation_bytes(candidate, owner, minor):
            raise ValueError("compilation transport fixture reference differs")

    monkeypatch.setattr(
        consumer_replay, "validate_installed_compilation", validate_compilation
    )


def _transport_resource_root():
    from tools.release.execution_root import ROOT_SCHEMA

    # Literal fixture buffer and its independent hash own the transport seam.
    rows = [
        {
            "path": "fixture",
            "filename": "fixture",
            "size": len(b"transport fixture"),
            "sha256": hashlib.sha256(b"transport fixture").hexdigest(),
            "mode": 0o444,
        }
    ]
    return {
        "schema": ROOT_SCHEMA,
        "files": rows,
        "files_sha256": canonical_json_sha256(rows),
        "archive": {
            "filename": "rootfs.tar",
            "size": 10240,
            "sha256": "872e33a382c28157608ffd97940e4b7bbea55c5b3b7a3d45fc70cfe688bf430d",
        },
    }


def _transport_compilation_bytes(candidate, owner, minor):
    return json.dumps(
        {
            "boundary": "fixture, no kernel admission",
            "root": _transport_resource_root(),
            "candidate": canonical_json_sha256(candidate),
            "owner": owner,
            "python": minor,
        },
        sort_keys=True,
    ).encode()


def _transport_compilation_reference(candidate, owner, minor):
    content = _transport_compilation_bytes(candidate, owner, minor)
    return {
        "path": f"compilation-evidence/{owner}-{minor}/compilation.json",
        "filename": "compilation.json",
        "size": len(content),
        "sha256": hashlib.sha256(content).hexdigest(),
    }


def _transport_replay_reference(candidate):
    # Stable candidate-specific reference: replacing a candidate requires new
    # evidence rather than accepting a generic caller-supplied success marker.
    return {
        "path": "consumer-evidence/replay.json",
        "filename": "replay.json",
        "size": len(_transport_replay_bytes(candidate)),
        "sha256": hashlib.sha256(_transport_replay_bytes(candidate)).hexdigest(),
    }


def _transport_replay_bytes(candidate):
    return canonical_json_bytes(
        {
            "fixture": "transport only; no execution claim",
            "root": _transport_resource_root(),
            "candidate_sha256": canonical_json_sha256(candidate),
        }
    )


def canonical_json_bytes(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":")).encode()


@pytest.fixture(scope="module")
def release_transport_files(tmp_path_factory):
    """Assemble once; expose only immutable bytes, never shared mutable paths."""
    root = tmp_path_factory.mktemp("release-transport")
    with pytest.MonkeyPatch.context() as patch:
        snapshot = _prepare_release_source(root, patch)
        wheel, candidates = _assemble_transport_inputs(root, snapshot)
    paths = [wheel, *sorted(path for path in candidates.rglob("*") if path.is_file())]
    return tuple(
        (path.relative_to(root).as_posix(), path.read_bytes()) for path in paths
    )


@pytest.fixture
def release_inputs(
    tmp_path: Path,
    release_evidence_inputs,
    release_transport_files,
    consumer_transport_boundary,
):
    # Every test receives independent files, including receipts and archives it
    # may deliberately corrupt. No hardlinks or mutable session objects escape.
    for relative, content in release_transport_files:
        destination = tmp_path / relative
        destination.parent.mkdir(parents=True, exist_ok=True)
        destination.write_bytes(content)
    return dict(
        candidate_root=tmp_path / "candidates",
        wheel=tmp_path / "molt-1.0.001-py3-none-any.whl",
        **release_evidence_inputs,
    )


def _consumer_transport_receipt(
    candidate, *, python_minor=None, lane_values=EXPECTED_LANES
):
    """Independent literal command oracle; never compiler execution evidence."""
    windows = candidate["target"]["platform"] == "windows"
    root = "C:/consumer" if windows else "/consumer"
    bin_dir = f"{root}/bundle/molt-{candidate['version']}/bin"
    launcher = [f"{bin_dir}/molt.exe" if windows else f"{bin_dir}/molt"]
    guest_stdout = "MOLT_RELEASE_CONSUMER_OK|--guest-flag|two words\n"
    suffix = ".exe" if windows else ""
    # Each target minor's pinned source tag, read independently of the
    # release derivation that the policy uses.
    from molt.target_python_policy import SUPPORTED_TARGET_PYTHON_SHORT_VERSIONS

    pins = tomllib.loads(
        (ROOT / "config/cpython_regrtest_sources.toml").read_text(encoding="utf-8")
    )["source"]
    tags = {row["python"]: row["tag"].removeprefix("v") for row in pins}
    references = [tags[minor] for minor in SUPPORTED_TARGET_PYTHON_SHORT_VERSIONS]
    policy_bytes = (ROOT / "config/verified_subset.toml").read_bytes()
    python_policy_sha256 = hashlib.sha256(
        json.dumps(
            {
                "coordinates": [
                    [minor, tags[minor]]
                    for minor in SUPPORTED_TARGET_PYTHON_SHORT_VERSIONS
                ],
                "policy_sha256": hashlib.sha256(policy_bytes).hexdigest(),
            },
            sort_keys=True,
            separators=(",", ":"),
        ).encode("utf-8")
    ).hexdigest()

    if python_minor is not None:
        references = [
            r for r in references if ".".join(r.split(".")[:2]) == python_minor
        ]

    def command(role, argv, stdout=""):
        return {
            "role": role,
            "argv": argv,
            "returncode": 0,
            "duration_seconds": 0.125,
            "stdout_sha256": hashlib.sha256(stdout.encode()).hexdigest(),
            "stderr_sha256": hashlib.sha256(b"").hexdigest(),
        }

    python_proofs = []
    for reference in references:
        minor = ".".join(reference.split(".")[:2])
        major, minor_number = minor.split(".")
        coordinate_root = f"{root}/python-{minor}"
        project = f"{coordinate_root}/project"
        source = f"{project}/release_consumer.py"
        guest_source = (
            "import sys\n"
            f"assert sys.version_info[:2] == ({major}, {minor_number})\n"
            "print('|'.join(['MOLT_RELEASE_CONSUMER_OK'] + sys.argv[1:]))\n"
        )
        python = f"{coordinate_root}/venv/" + (
            "Scripts/python.exe" if windows else "bin/python"
        )
        worker = "molt-worker.exe" if windows else "molt-worker"
        worker_bin = f"{root}/worker/molt-worker-{candidate['version']}/bin"
        commands = [
            command(
                "environment",
                [
                    "uv",
                    "venv",
                    "--no-config",
                    "--python",
                    reference,
                    f"{coordinate_root}/venv",
                ],
            ),
            command("cli_setup", [*launcher, "setup", "--install-cli-dependencies"]),
            command("cli_help", [*launcher, "--help"]),
            command("worker_help", [f"{worker_bin}/{worker}", "--help"]),
        ]
        cells = []
        for values in lane_values:
            backend, target, profile, _runtime, _compiler = values
            lane_id = "-".join(values)
            cell = f"{project}/{lane_id}"
            diagnostics = f"{cell}/diagnostics.json"
            if target == "native":
                output = artifact = f"{cell}/release_consumer{suffix}"
                target_flags = [
                    "--backend",
                    "llvm" if backend == "llvm" else "cranelift",
                ]
                requested_output = "/work/output/program"
            else:
                output = f"{cell}/release_consumer.wasm"
                artifact = f"{cell}/release_consumer_linked.wasm"
                target_flags = ["--linked", "--require-linked"]
                requested_output = "/work/output/program.wasm"
            commands.append(
                command(
                    f"build_{lane_id}",
                    [
                        *launcher,
                        "build",
                        "--target",
                        target,
                        *target_flags,
                        "--profile",
                        profile,
                        "--python-version",
                        minor,
                        "--diagnostics-file",
                        "/work/output/diagnostics.json",
                        "--output",
                        requested_output,
                        "--capture-link-inputs",
                        "/app/source.py",
                    ],
                )
            )
            cells.append(
                {
                    "lane": dict(zip(LANE_FIELDS, values, strict=True)),
                    "diagnostics": diagnostics,
                    "output": output,
                    "compiler_sha256": candidate["compiler"]["sha256"],
                    "compiler_fingerprint": "b" * 64,
                    "artifact": {"path": artifact, "sha256": "e" * 64, "size": 8192},
                    "manifest": {
                        "path": f"{cell}/manifest.json",
                        "filename": "manifest.json",
                        "sha256": "f" * 64,
                        "size": 512,
                    }
                    if target == "wasm"
                    else None,
                }
            )
        # Independently authored capture argv above is required once cold and
        # once after retaining that generation; roles are exact and ordered.
        cold_commands = [
            {**copy.deepcopy(row), "role": "cold_" + row["role"]}
            for row in commands[4:]
        ]
        commands[4:4] = cold_commands
        python_proofs.append(
            {
                "python": minor,
                "reference_python": reference,
                "execution": {
                    "host": {
                        "platform": candidate["target"]["platform"],
                        "arch": candidate["target"]["arch"],
                        "pointer_bits": 64,
                    },
                    "python": {
                        "implementation": "CPython",
                        "version": reference,
                        "executable": python,
                        "sha256": "d" * 64,
                        "size": 4096,
                        "gil_disabled": False,
                    },
                },
                "source": source,
                "source_sha256": hashlib.sha256(guest_source.encode()).hexdigest(),
                "commands": commands,
                "cells": cells,
                "compilation": _transport_compilation_reference(
                    candidate, "bundle", minor
                ),
            }
        )
    wheel_record = next(
        record for record in candidate["artifacts"] if record["name"] == "molt-wheel"
    )
    first = python_proofs[0]
    first_reference, first_minor = first["reference_python"], first["python"]
    pip_venv = f"{root}/pip/venv"
    pip_python = f"{pip_venv}/" + ("Scripts/python.exe" if windows else "bin/python")
    pip_molt = f"{pip_venv}/" + ("Scripts/molt.exe" if windows else "bin/molt")
    pip_project = f"{root}/pip/project"
    # Transport both projections of the same independent command fixture; no
    # production command/schema helper synthesizes the admission oracle.
    pip_products = json.loads(
        json.dumps(
            {
                "source": first["source"],
                "cells": first["cells"],
                "commands": first["commands"][4:],
            }
        )
        .replace(f"{root}/python-{first_minor}/project", pip_project)
        .replace(launcher[0], pip_molt)
    )
    for row in pip_products["commands"]:
        row["role"] = "pip_" + row["role"]
    pip_commands = [
        command(
            "pip_environment",
            ["uv", "venv", "--no-config", "--python", first_reference, pip_venv],
        ),
        command(
            "pip_install",
            [
                "uv",
                "pip",
                "install",
                "--no-config",
                "--python",
                pip_python,
                f"{root}/candidate/{wheel_record['filename']}",
            ],
        ),
        *pip_products["commands"],
        command(
            "pip_uninstall", ["uv", "pip", "uninstall", "--python", pip_python, "molt"]
        ),
    ]
    count = (len(references) + 1) * len(lane_values)
    return {
        "schema": "molt.release-consumer-proof.v13",
        "candidate": "candidate.json",
        "candidate_sha256": canonical_json_sha256(candidate),
        "target": candidate["target"],
        "source_sha": candidate["source_sha"],
        "selected": count,
        "executed": count,
        "passed": count,
        "failed": 0,
        "errors": 0,
        "uninstall_verified": True,
        "compiler": candidate["compiler"],
        "launcher": candidate["launcher"],
        "wasm_facts": candidate["wasm_facts"],
        "runtime": candidate["runtime"],
        "pip_proof": {
            "wheel": {key: wheel_record[key] for key in ("filename", "sha256", "size")},
            "python": first_minor,
            "reference_python": first_reference,
            "execution": {
                **copy.deepcopy(first["execution"]),
                "python": {**first["execution"]["python"], "executable": pip_python},
            },
            "commands": pip_commands,
            "source": pip_products["source"],
            "source_sha256": first["source_sha256"],
            "cells": pip_products["cells"],
            "compilation": _transport_compilation_reference(
                candidate, "pip", first_minor
            ),
            "compiler_sha256": candidate["compiler"]["sha256"],
            "wasm_facts_sha256": candidate["wasm_facts"]["sha256"],
        },
        "guest_cells": [
            dict(zip(LANE_FIELDS, values, strict=True)) for values in lane_values
        ],
        "expected_stdout": guest_stdout,
        "python_policy_sha256": python_policy_sha256,
        "python_proofs": python_proofs,
        "standalone": _transport_replay_reference(candidate),
    }


def test_candidate_matrix_builds_one_collision_free_signed_index(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    release_inputs: dict[str, object],
) -> None:
    publish = tmp_path / "publish"
    manifest = release_authority.assemble_index(**release_inputs, output=publish)
    artifacts = manifest["artifacts"]
    # Four per target (bundle, worker, platform wheel, consumer evidence); the
    # package wheel is never published (HF-250).
    assert len(artifacts) == 24
    assert len({artifact["filename"] for artifact in artifacts}) == 24
    assert all((publish / artifact["filename"]).is_file() for artifact in artifacts)
    # 24 artifacts, the evidence archive, and the H0 manifest and attestation.
    assert len((publish / "SHA256SUMS").read_text(encoding="utf-8").splitlines()) == 27
    sbom = json.loads((publish / "release.spdx.json").read_text(encoding="utf-8"))
    assert sbom["spdxVersion"] == "SPDX-2.3"
    assert len(sbom["files"]) == 27
    expected_targets = {
        "linux-x86-64": "linux-x86_64",
        "linux-aarch64": "linux-aarch64",
        "macos-x86-64": "macos-x86_64",
        "macos-arm64": "macos-arm64",
        "windows-x86-64": "windows-x86_64",
        "windows-arm64": "windows-arm64",
    }
    llvm_packages = {
        item["SPDXID"].removeprefix("SPDXRef-LLVM-SDK-"): item
        for item in sbom["packages"]
        if item["SPDXID"].startswith("SPDXRef-LLVM-SDK-")
    }
    assert set(llvm_packages) == set(expected_targets)
    for identity, package in llvm_packages.items():
        candidate = json.loads(
            (
                release_inputs["candidate_root"]
                / expected_targets[identity]
                / "candidate.json"
            ).read_text("utf-8")
        )
        inputs = candidate["native_build"]["llvm"]
        assert json.loads(package["sourceInfo"]) == inputs
        assert package["versionInfo"] == "22.1.8"
        assert package["checksums"] == [
            {
                "algorithm": "SHA256",
                "checksumValue": inputs["upstream_release"]["source_sha256"],
            }
        ]
        assert package["downloadLocation"] == inputs["upstream_release"]["url"]
        assert package["licenseDeclared"] == "Apache-2.0 WITH LLVM-exception"
    release_model.validate_spdx_llvm_inputs(sbom)
    # Exercise the real receiver on independently forged JSON spellings.
    # The last-member-wins case reconstructs the original semantic record;
    # it must still fail at the shared exact decoder, before projection.
    original = llvm_packages["linux-x86-64"]["sourceInfo"]
    assert original.count('"upstream_release":{') == 1
    duplicate_records = (
        '{"linkage":"shared",' + original[1:],
        original[:-1] + ',"linkage":"shared"}',
        original.replace(
            '"upstream_release":{',
            '"upstream_release":{"source_sha256":"' + "f" * 64 + '",',
            1,
        ),
    )
    for forged_source in duplicate_records:
        invalid_sbom = copy.deepcopy(sbom)
        entry = next(
            item
            for item in invalid_sbom["packages"]
            if item["SPDXID"] == "SPDXRef-LLVM-SDK-linux-x86-64"
        )
        entry["sourceInfo"] = forged_source
        with pytest.raises(ValueError, match="LLVM input record is invalid") as error:
            release_model.validate_spdx_llvm_inputs(invalid_sbom)
        assert isinstance(error.value.__cause__, ExactJsonError)
        assert "duplicate JSON key" in str(error.value.__cause__)
    for corruption in (
        "omitted",
        "duplicate",
        "shared",
        "version",
        "checksum",
        "substituted-archive",
        "malformed",
    ):
        invalid_sbom = copy.deepcopy(sbom)
        packages = invalid_sbom["packages"]
        entry = next(
            item
            for item in packages
            if item["SPDXID"] == "SPDXRef-LLVM-SDK-linux-x86-64"
        )
        if corruption == "omitted":
            packages.remove(entry)
        elif corruption == "duplicate":
            packages.append(copy.deepcopy(entry))
        elif corruption == "version":
            entry["versionInfo"] = "23.1.0"
        elif corruption == "checksum":
            entry["checksums"][0]["checksumValue"] = "e" * 64
        elif corruption == "malformed":
            entry["sourceInfo"] = "[]"
        else:
            inputs = json.loads(entry["sourceInfo"])
            if corruption == "shared":
                inputs["linkage"] = "prefer-static"
            else:
                inputs["link_plan"]["libraries"][0]["kind"] = "dylib"
            entry["sourceInfo"] = json.dumps(inputs)
        with pytest.raises(ValueError):
            release_model.validate_spdx_llvm_inputs(invalid_sbom)
    assert (
        manifest["evidence_archive"]["sha256"] == release_inputs["release_exit_sha256"]
    )
    # The first release carries its H0 phase exit like every release.
    assert set(manifest["phase_exit"]) == {"manifest", "attestation"}
    assert manifest["attestation"]["signature"] == "Sigstore keyless OIDC certificate"
    assert (
        update_manifests._load_manifest(publish / "release_manifest.json") == manifest
    )
    projections = tmp_path / "projections"
    monkeypatch.setattr(update_manifests, "OUTPUT", projections)
    update_manifests._render_homebrew(artifacts, "1.0.001")
    update_manifests._render_scoop(artifacts, "1.0.001")
    update_manifests._render_winget(artifacts, "1.0.001")
    assert len([path for path in projections.rglob("*") if path.is_file()]) == 10

    receipt = (
        release_inputs["candidate_root"] / "linux-x86_64" / "consumer-verification.json"
    )
    invalid = json.loads(receipt.read_text(encoding="utf-8"))
    invalid["passed"] = 0
    release_model.write_json(receipt, invalid)
    with pytest.raises(ValueError, match="release consumer proof header is invalid"):
        release_authority.assemble_index(
            **release_inputs,
            output=tmp_path / "rejected-publish",
        )


def test_index_rejects_incomplete_target_matrix(
    tmp_path: Path, release_inputs: dict[str, object]
) -> None:
    candidates = tmp_path / "empty-candidates"
    candidates.mkdir()
    with pytest.raises(ValueError, match="matrix mismatch"):
        release_authority.assemble_index(
            **{**release_inputs, "candidate_root": candidates},
            output=tmp_path / "publish",
        )


def test_signed_release_uses_generated_spdx_predicate(
    tmp_path, monkeypatch, release_inputs
):
    publish = tmp_path / "publish"
    manifest = release_authority.assemble_index(**release_inputs, output=publish)
    for name in release_authority._RELEASE_SIDECARS:
        (publish / name).write_text("{}", encoding="utf-8")
    calls = []
    monkeypatch.setattr(
        release_evidence,
        "verify_provenance",
        lambda subject, **kwargs: calls.append((subject, kwargs)),
    )
    release_authority.verify_signed_release(publish, source_sha="a" * 40)
    sbom_calls = [
        (subject, kwargs)
        for subject, kwargs in calls
        if kwargs["bundle"].name == "release.sbom.sigstore.json"
    ]
    assert {subject.name for subject, _ in sbom_calls} == {
        record["filename"] for record in release_model.release_subjects(manifest)
    }
    assert all(
        kwargs["predicate_type"] == "https://spdx.dev/Document/v2.3"
        for _, kwargs in sbom_calls
    )


def test_promotion_verifier_rejects_missing_or_changed_assets(
    tmp_path: Path, release_inputs: dict[str, object]
) -> None:
    local = tmp_path / "local"
    remote = tmp_path / "remote"
    release_authority.assemble_index(**release_inputs, output=local)
    for name in release_authority._RELEASE_SIDECARS:
        (local / name).write_text("{}", encoding="utf-8")
    shutil.copytree(local, remote)
    release_authority.verify_promotion(local, remote, source_sha="a" * 40)
    (remote / "RELEASE_NOTES.md").write_bytes(b"different")
    with pytest.raises(ValueError, match="digest mismatch"):
        release_authority.verify_promotion(local, remote, source_sha="a" * 40)
    (local / "stray").write_text("unexpected", encoding="utf-8")
    (remote / "stray").write_text("unexpected", encoding="utf-8")
    with pytest.raises(ValueError, match="asset set mismatch"):
        release_authority.verify_promotion(local, remote, source_sha="a" * 40)


def test_release_topology_has_one_atomic_promotion_and_separate_deployments() -> None:
    release = (ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8")
    cloudflare = (ROOT / ".github/workflows/deploy-cloudflare.yml").read_text(
        encoding="utf-8"
    )
    modal = (ROOT / ".github/workflows/deploy-modal.yml").read_text(encoding="utf-8")
    lean = (ROOT / ".github/actions/setup-lean/action.yml").read_text(encoding="utf-8")
    pyproject = tomllib.loads((ROOT / "pyproject.toml").read_text(encoding="utf-8"))

    assert "softprops/action-gh-release" not in release
    assert "deploy-worker:" not in release
    assert "deploy-modal:" not in release
    assert "gh release create" not in release
    assert release.count("release_authority promote-release") == 1
    assert "gh api --method PATCH" not in release
    assert "environment: release-production" in release
    assert "python -m build" not in release
    assert release.count("uv build --offline --wheel --no-build-isolation") == 2
    assert release.count('--python "$UV_PROJECT_ENVIRONMENT/bin/python"') == 2
    assert "release_authority verify-wheel" in release
    assert "verify_consumer" in release
    attestation_action = "uses: actions/attest@1e69f48acb82d1966a394da916b4c1698aa569d6"
    assert release.count(attestation_action) == 3
    subset = (ROOT / ".github/workflows/verified-subset.yml").read_text(
        encoding="utf-8"
    )
    assert subset.count(attestation_action) == 1
    assert "release.provenance.sigstore.json" in release
    assert "release.sbom.sigstore.json" in release
    assert (
        "release:" in cloudflare and "environment: cloudflare-production" in cloudflare
    )
    # Wrangler is exact; its version lives only in the deploy workflow.
    assert re.search(r'^\s+wranglerVersion: "\d+\.\d+\.\d+"$', cloudflare, re.M)
    assert "release:" in modal and "environment: modal-production" in modal
    assert "pip install modal" not in modal
    assert pyproject["dependency-groups"]["deployment"] == ["modal==1.6.2"]
    assert "elan/master" not in lean
    assert "release_supply_chain.toml" in lean or "fetch_pinned_tool" in lean


def test_installers_verify_exact_release_digest_and_replace_atomically() -> None:
    shell = (ROOT / "packaging/install.sh").read_text(encoding="utf-8")
    powershell = (ROOT / "packaging/install.ps1").read_text(encoding="utf-8")

    assert "SHA256SUMS" in shell
    assert 'if [ "$checksum_count" -ne 1 ]' in shell
    assert "sha256sum" in shell and "shasum -a 256" in shell
    assert 'archive_root="molt-${VERSION}"' in shell
    assert 'stage="${MOLT_PREFIX}.new.$$"' in shell
    assert 'backup="${MOLT_PREFIX}.old.$$"' in shell
    assert 'rm -rf -- "$MOLT_PREFIX"' not in shell
    assert "MOLT_HOME" not in shell
    assert "UPDATE_PATH=0" in shell and "--add-path)" in shell
    assert "if ($AddPath)" in powershell

    assert "RuntimeInformation]::OSArchitecture" in powershell
    assert '"Arm64" { "arm64" }' in powershell
    assert 'Join-Path $workdir "SHA256SUMS"' in powershell
    assert "$checksumLines.Count -ne 1" in powershell
    assert "Get-FileHash -LiteralPath $zipPath -Algorithm SHA256" in powershell
    assert '$staged = "$Prefix.new-$PID"' in powershell
    assert '$backup = "$Prefix.old-$PID"' in powershell
    assert 'Join-Path $binPath "molt.exe"' in powershell


def test_windows_package_projections_cover_x64_and_arm64() -> None:
    for relative in (
        "packaging/templates/scoop/molt.json",
        "packaging/templates/scoop/molt-worker.json",
    ):
        template = json.loads((ROOT / relative).read_text(encoding="utf-8"))
        assert set(template["architecture"]) == {"64bit", "arm64"}
        assert set(template["autoupdate"]["architecture"]) == {"64bit", "arm64"}
    for relative in (
        "packaging/templates/winget/molt.installer.yaml",
        "packaging/templates/winget/molt-worker.installer.yaml",
    ):
        template = (ROOT / relative).read_text(encoding="utf-8")
        assert template.count("Architecture: x64") == 1
        assert template.count("Architecture: arm64") == 1


def test_homebrew_projection_preserves_admissible_bundle_layout(tmp_path, monkeypatch):
    """Real bundle/archive/filesystem admission, not a Homebrew execution receipt."""
    from molt.compiler_distribution import (
        COMPILER_BUNDLE_DIRECTORIES,
        installed_compiler,
    )

    snapshot = _prepare_release_source(
        tmp_path, monkeypatch, extra_files={".cargo/config.toml": b"[build]\n"}
    )
    platform, arch = current_host_coordinate()
    suffix = ".exe" if platform == "windows" else ""
    compiler = tmp_path / f"molt-backend{suffix}"
    launcher = tmp_path / f"molt{suffix}"
    compiler.write_bytes(b"transport-compiler")
    launcher.write_bytes(b"transport-launcher")
    facts = tmp_path / f"molt-wasm-facts{suffix}"
    facts.write_bytes(b"transport-facts")
    cells = _runtime_cells(
        tmp_path / "cells", platform=platform, arch=arch, snapshot=snapshot
    )
    archive = tmp_path / ("bundle.zip" if platform == "windows" else "bundle.tar.gz")
    build_bundle.build_bundle(
        version="0.0.001",
        platform=platform,
        arch=arch,
        kind="molt",
        output=archive,
        source_date_epoch=1_700_000_000,
        worker=None,
        compiler=compiler,
        launcher=launcher,
        wasm_facts=facts,
        snapshot=snapshot,
        runtime_cells=cells,
        llvm_inputs=llvm_input_fixture(snapshot, platform=platform, arch=arch),
    )
    extracted = tmp_path / "extracted"
    verify_consumer._extract(archive, extracted)
    bundle = extracted / "molt-0.0.001"
    assert (bundle / "share/molt/LLVM-LICENSE.TXT").read_bytes() == (
        ROOT / "vendor/llvm/LICENSE.TXT"
    ).read_bytes()
    assert (
        hashlib.sha256(
            (bundle / "share/molt/LLVM-LICENSE.TXT").read_bytes()
        ).hexdigest()
        == "8d85c1057d742e597985c7d4e6320b015a9139385cff4cbae06ffc0ebe89afee"
    )
    artifacts = [
        {
            "name": kind,
            "platform": target.platform,
            "arch": target.arch,
            "url": f"https://example.invalid/{kind}-{target.platform}-{target.arch}",
            "sha256": "a" * 64,
        }
        for target in release_model.release_targets()
        for kind in ("molt", "molt-worker")
    ]
    projections = tmp_path / "projections"
    monkeypatch.setattr(update_manifests, "OUTPUT", projections)
    update_manifests._render_homebrew(artifacts, "0.0.001")
    formula = (projections / "homebrew/molt.rb").read_text(encoding="utf-8")
    # These are the actual arguments emitted to Homebrew's prefix.install.
    install = next(
        line.strip()
        for line in formula.splitlines()
        if line.strip().startswith("prefix.install ")
    )
    directories = json.loads("[" + install.removeprefix("prefix.install ") + "]")
    assert set(directories) == {entry.name for entry in bundle.iterdir()}
    assert tuple(directories) == COMPILER_BUNDLE_DIRECTORIES
    for damage in (None, "missing-runtime", "missing-hidden-source"):
        prefix = tmp_path / (damage or "installed")
        for directory in directories:
            if damage == "missing-runtime" and directory == "runtime":
                continue
            shutil.copytree(
                bundle / directory,
                prefix / directory,
                ignore=shutil.ignore_patterns(".cargo")
                if damage == "missing-hidden-source" and directory == "source"
                else None,
            )
        installed = installed_compiler(prefix / "source")
        assert installed is not None
        if damage == "missing-runtime":
            with pytest.raises((ValueError, FileNotFoundError)):
                installed.verify_runtime()
        elif damage == "missing-hidden-source":
            with pytest.raises(ValueError, match="closure is not exact"):
                installed.verify_sources()
        else:
            assert (prefix / "source/.cargo/config.toml").read_bytes() == b"[build]\n"
            installed.verify_sources()
            installed.verify_binary(("native-backend", "llvm"), "release")
            installed.verify_runtime()


def test_package_manager_installs_keep_release_source_immutable() -> None:
    homebrew = (ROOT / "packaging/templates/homebrew/molt.rb").read_text(
        encoding="utf-8"
    )
    scoop = json.loads(
        (ROOT / "packaging/templates/scoop/molt.json").read_text(encoding="utf-8")
    )
    assert "prefix.install {{BUNDLE_DIRECTORIES}}" in homebrew
    assert 'source.install Dir["source/*"]' not in homebrew  # drops .cargo
    assert 'depends_on "uv"' in homebrew
    assert "skip_clean :all" in homebrew
    assert (
        'libexec.install_symlink Formula["python@3.14"].opt_bin/"python3.14" => "python"'
        in homebrew
    )
    assert scoop["extract_dir"] == "molt-{{VERSION}}"
    assert scoop["autoupdate"]["extract_dir"] == "molt-$version"
    assert scoop["bin"] == [r"bin\molt.exe"]
    assert "persist" not in scoop
    worker = json.loads(
        (ROOT / "packaging/templates/scoop/molt-worker.json").read_text(
            encoding="utf-8"
        )
    )
    assert worker["extract_dir"] == "molt-worker-{{VERSION}}"
    assert worker["autoupdate"]["extract_dir"] == "molt-worker-$version"
    assert "persist" not in worker
    molt_winget = (ROOT / "packaging/templates/winget/molt.installer.yaml").read_text(
        encoding="utf-8"
    )
    assert "molt-worker" not in molt_winget
    for kind, executable in (("molt", "molt.exe"), ("molt-worker", "molt-worker.exe")):
        template = (
            ROOT / f"packaging/templates/winget/{kind}.installer.yaml"
        ).read_text(encoding="utf-8")
        assert (
            template.count(
                f"RelativeFilePath: {kind}-{{{{VERSION}}}}\\bin\\{executable}"
            )
            == 2
        )


def test_release_workflow_uses_exact_input_cardinality_without_shell_listing() -> None:
    release = (ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8")
    assert release.count("release_authority select-one") == 4
    assert re.search(r"(?<![\w.-])ls\s", release) is None
    assert "find dist/wheel" not in release


@pytest.mark.parametrize(
    "report",
    [
        release_exit_gate.ReleaseGateReport("b" * 40, "PASS", True, (), (), "1.0.0"),
        release_exit_gate.ReleaseGateReport("a" * 40, "FAIL", False, (), (), "1.0.0"),
        release_exit_gate.ReleaseGateReport(
            "a" * 40, "PASS", True, ("tampered receipt",), (), "1.0.0"
        ),
        release_exit_gate.ReleaseGateReport(
            "a" * 40,
            "FAIL",
            False,
            (),
            ("HF-7", "V1-3"),
            "1.0.0",
            holding_findings=("HF-7", "V1-3"),
        ),
    ],
)
def test_evidence_binding_rejects_other_source_failure_or_problems(
    tmp_path, monkeypatch, report
):
    monkeypatch.setattr(
        release_exit_gate, "verify_release_bundle", lambda *_a, **_k: report
    )
    with pytest.raises(ValueError) as exc_info:
        release_evidence.verify_release_exit_manifest(
            tmp_path / "release-exit.json", source_sha="a" * 40
        )
    if report.open_findings:
        assert "holding findings: HF-7, V1-3" in str(exc_info.value)


def test_no_release_version_can_admit_a_missing_semantic_bundle(tmp_path):
    with pytest.raises(ValueError):
        release_evidence.verify_evidence(
            tmp_path / "missing.json", source_sha="a" * 40, version="0.0.1"
        )


@pytest.mark.parametrize(
    "command,input_flag",
    [("archive-exit", "--manifest"), ("extract-exit", "--archive")],
)
def test_evidence_cli_rejects_epoch_different_from_commit(
    tmp_path, monkeypatch, command, input_flag
):
    monkeypatch.setattr(
        release_authority,
        "_git",
        lambda *args: "a" * 40 if args == ("rev-parse", "HEAD") else "1700000000",
    )
    monkeypatch.setattr(release_authority, "source_commit_epoch", lambda *_: 1700000000)
    output = tmp_path / "output"
    monkeypatch.setattr(
        sys,
        "argv",
        [
            "release_authority",
            command,
            "--source-sha",
            "a" * 40,
            "--source-date-epoch",
            "1700000001",
            input_flag,
            str(tmp_path / "input"),
            "--output",
            str(output),
        ],
    )
    with pytest.raises(ValueError, match="epoch differs from source commit"):
        release_authority.main()
    assert not output.exists()


def test_plan_admits_original_evidence_digest_and_exact_matrix(release_evidence_inputs):
    result = release_authority.plan_release(
        "v1.0.001",
        "a" * 40,
        release_exit_archive=release_evidence_inputs["release_exit_archive"],
    )
    assert len(json.loads(result["matrix"])["include"]) == 6
    assert (
        result["release_exit_sha256"] == release_evidence_inputs["release_exit_sha256"]
    )


def test_index_rejects_plan_archive_drift_without_publishing(tmp_path, release_inputs):
    output = tmp_path / "publish"
    with pytest.raises(ValueError, match="differs from admitted plan"):
        release_authority.assemble_index(
            **{**release_inputs, "release_exit_sha256": "f" * 64}, output=output
        )
    assert not output.exists()
    assert not list(tmp_path.glob(".release-index-*"))


def test_index_keeps_h0_gate_before_artifact_publication(
    tmp_path, monkeypatch, release_inputs
):
    # Stable indexing cannot publish artifacts before authenticated H0 admission.
    from tools import phase_exit_manifest as pem

    monkeypatch.setattr(
        pem,
        "verify_phase_manifest",
        lambda *_a, **_k: pem.PhaseReport("H0", "a" * 40, False, ("not green",)),
    )
    with pytest.raises(ValueError, match="H0 phase exit is not green"):
        release_authority.assemble_index(**release_inputs, output=tmp_path / "publish")
    assert not (tmp_path / "publish").exists()


def test_manifest_consumers_reject_unbound_evidence_and_inexact_matrix(
    tmp_path, release_inputs
):
    valid = release_authority.assemble_index(
        **release_inputs, output=tmp_path / "valid"
    )
    for field, invalid in (
        ("filename", "../escape.zip"),
        ("kind", "wheel"),
        ("sha256", "invalid"),
        ("size", True),
    ):
        payload = copy.deepcopy(valid)
        payload["evidence_archive"][field] = invalid
        with pytest.raises(ValueError):
            release_model.validate_release_manifest(payload)
    for key, invalid in (
        ("schema", "molt.release-manifest.v2"),
        ("phase_exit", valid["evidence_archive"]),
        ("artifacts", valid["artifacts"][:-1]),
    ):
        payload = copy.deepcopy(valid)
        payload[key] = invalid
        path = tmp_path / "invalid.json"
        path.write_text(json.dumps(payload), encoding="utf-8")
        with pytest.raises(ValueError):
            update_manifests._load_manifest(path)


def test_candidate_admission_is_typed_and_never_publishes_malformed_proofs(
    tmp_path, release_inputs
):
    candidate_path = (
        release_inputs["candidate_root"] / "linux-x86_64" / "candidate.json"
    )
    valid = json.loads(candidate_path.read_text(encoding="utf-8"))
    variants = []
    for key, invalid in (("target", []), ("reproducibility", []), ("artifacts", {})):
        payload = copy.deepcopy(valid)
        payload[key] = invalid
        variants.append(payload)
    for count in (2.0, True):
        payload = copy.deepcopy(valid)
        payload["reproducibility"]["independent_worker_builds"] = count
        variants.append(payload)
    for field, invalid in (
        ("schema", "molt.release-worker-build.v1"),
        ("source_date_epoch", valid["source_date_epoch"] + 1),
        ("artifacts", {}),
    ):
        payload = copy.deepcopy(valid)
        payload["native_build"][field] = invalid
        variants.append(payload)
    payload = copy.deepcopy(valid)
    payload["native_build"]["artifacts"]["compiler"]["sha256"] = "d" * 64
    variants.append(payload)
    for mutate in (
        lambda p: p.pop("wasm_facts"),
        lambda p: p["native_build"]["artifacts"].pop("wasm_facts"),
        lambda p: p["wasm_facts"].update(sha256="f" * 64),
        lambda p: p["reproducibility"].update(wasm_facts_sha256="f" * 64),
        lambda p: p["reproducibility"].update(independent_wasm_facts_builds=True),
    ):
        payload = copy.deepcopy(valid)
        mutate(payload)
        variants.append(payload)
    for i, payload in enumerate(variants):
        candidate_path.write_text(json.dumps(payload), encoding="utf-8")
        output = tmp_path / f"invalid-{i}"
        with pytest.raises(ValueError):
            release_authority.assemble_index(**release_inputs, output=output)
        assert not output.exists()


def test_candidate_retains_distinct_observations_and_refuses_resealed_foreign_cells(
    release_inputs,
):
    """Transport evidence stays exact even when both delivered products match."""
    directory = release_inputs["candidate_root"] / "linux-x86_64"
    candidate_path = directory / "candidate.json"
    candidate = release_authority._load_candidate(candidate_path)
    primary, secondary = (
        json.loads((directory / row["filename"]).read_text(encoding="utf-8"))
        for row in candidate["runtime_builds"]
    )
    assert primary["source"] == secondary["source"] == candidate["runtime"]["source"]
    assert primary["cells"][0]["cell_id"] == secondary["cells"][0]["cell_id"]
    assert (
        primary["cells"][0]["cargo_environment"]
        != secondary["cells"][0]["cargo_environment"]
    )
    record = candidate["runtime_builds"][0]
    path = directory / record["filename"]
    primary["cells"][0]["cell_id"] = "e" * 64
    path.write_text(json.dumps(primary), encoding="utf-8")
    candidate["runtime_builds"][0] = release_model.file_record(
        path, kind="runtime-build-observations"
    )
    candidate_path.write_text(json.dumps(candidate), encoding="utf-8")
    # The outer file record is valid: only the product/evidence join can fail.
    with pytest.raises(ValueError, match="observations differ from product inventory"):
        release_authority._load_candidate(candidate_path)


@pytest.mark.parametrize("changed", ["worker", "source", "wasm_facts"])
def test_installed_consumer_rejects_extracted_native_receipt_substitution(
    tmp_path, monkeypatch, release_inputs, changed
):
    target = next(
        target
        for target in release_model.release_targets()
        if (target.platform, target.arch) == current_host_coordinate()
    )
    candidate_dir = release_inputs["candidate_root"] / target.id
    original_extract = verify_consumer._extract

    def extract(archive, destination):
        original_extract(archive, destination)
        if changed == "worker" and destination.name == "worker":
            workers = list(destination.glob(f"*/bin/{target.worker_filename}"))
            assert len(workers) == 1 and workers[0].is_file()
            binary = workers[0]
            binary.write_bytes(binary.read_bytes() + b"substituted worker")
        elif changed == "source" and destination.name == "bundle":
            manifest_path = next(destination.rglob(compiler_payload.MANIFEST_NAME))
            manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
            record = manifest["files"][0]
            source_file = manifest_path.parent / record["path"]
            data = source_file.read_bytes() + b"substituted source"
            source_file.write_bytes(data)
            record.update(sha256=hashlib.sha256(data).hexdigest(), size=len(data))
            manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
        elif changed == "wasm_facts" and destination.name == "bundle":
            manifest_path = next(destination.rglob(compiler_payload.MANIFEST_NAME))
            manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
            binary = manifest_path.parent.parent / manifest["wasm_facts"]["path"]
            binary.write_bytes(binary.read_bytes() + b"substituted facts")

    monkeypatch.setattr(verify_consumer, "_extract", extract)
    monkeypatch.setattr(
        verify_consumer, "consumer_python_policy", lambda *_: ([], "unused")
    )
    message = {
        "worker": "Bundle worker identity",
        "source": "Bundle source inventory",
        "wasm_facts": "Installed WASM facts tool differs",
    }[changed]
    # This is a fresh verifier output, not the prebuilt transport-only receipt.
    receipt = candidate_dir / "consumer-verification.json"
    receipt.unlink()
    from tools.release import consumer_replay

    (
        candidate_dir
        / consumer_replay.archive_filename(
            release_authority._load_candidate(candidate_dir / "candidate.json")
        )
    ).unlink()
    shutil.rmtree(candidate_dir / "consumer-evidence")
    shutil.rmtree(candidate_dir / "compilation-evidence")
    with pytest.raises(ValueError, match=message):
        verify_consumer.verify(
            candidate_dir,
            receipt,
            compilation_projection=verify_consumer.SealedExecutionProjection.compilation(
                memory_max_bytes=2**30,
                workspace_max_bytes=2**28,
                runtime_max_seconds=60,
            ),
        )
    assert not receipt.exists()


def test_snapshot_rust_channel_ignores_replacement_blobs(tmp_path, monkeypatch):
    snapshot = _prepare_release_source(tmp_path, monkeypatch)
    repo = tmp_path / "source-repo"
    entry = next(
        entry
        for entry in snapshot.files
        if entry.relative.as_posix() == "rust-toolchain.toml"
    )
    replacement = (
        _COMMANDS.check_output(
            ["git", "hash-object", "-w", "--stdin"],
            cwd=repo,
            input=b'[toolchain]\nchannel="1.97.0"\n',
            timeout=30,
        )
        .decode()
        .strip()
    )
    _COMMANDS.run(
        ["git", "replace", entry.blob_oid, replacement],
        cwd=repo,
        check=True,
        timeout=30,
    )
    from tools.release.native_build import snapshot_rust_channel

    assert snapshot_rust_channel(repo, snapshot) == "1.96.1"
    git = Path(shutil.which("git"))
    data = git_source_snapshot.read_git_source_file(
        snapshot,
        "rust-toolchain.toml",
        repo_root=repo,
        git=git,
        environment={**os.environ, "GIT_NO_REPLACE_OBJECTS": "0"},
        max_bytes=65536,
    )
    assert b'channel="1.96.1"' in data


@pytest.mark.parametrize("corrupt", [False, True])
def test_consumer_replay_requires_uninstalled_owners_and_unchanged_bytes(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, corrupt: bool
):
    # Exercise real removal and content identity; only process execution is
    # substituted. This proves ordering/custody, not compiled-program behavior.
    bundle = tmp_path / "bundle"
    worker = tmp_path / "worker"
    coordinates = (("3.12", "3.12.13"), ("3.13", "3.13.12"))
    homes = [tmp_path / f"python-{minor}" / "molt-home" for minor, _ in coordinates]
    for owner in (bundle, worker, *homes):
        owner.mkdir(parents=True)
        (owner / "installed").write_bytes(b"owner")
    proofs = []
    for minor, _ in coordinates:
        project = tmp_path / f"python-{minor}" / "project"
        project.mkdir()
        cells = []
        for target, profile in (
            ("native", "dev"),
            ("native", "release"),
            ("wasm", "dev"),
            ("wasm", "release"),
        ):
            output = project / f"{target}-{profile}"
            content = f"{minor}/{profile}".encode()
            output.write_bytes(content)
            cells.append(
                {
                    "target": target,
                    "profile": profile,
                    "output": str(output),
                    "artifact": {
                        "path": str(output),
                        "sha256": hashlib.sha256(content).hexdigest(),
                        "size": len(content),
                    },
                }
            )
        proofs.append({"cells": cells, "commands": []})
    if corrupt:
        Path(proofs[0]["cells"][0]["output"]).write_bytes(b"substituted")
    probes = []
    monkeypatch.setattr(
        verify_consumer, "_absent_probe", lambda python, **kwargs: probes.append(python)
    )
    monkeypatch.setenv("PYTHON", "ambient-interpreter-must-not-leak")
    calls = []

    def execute(**kwargs):
        assert all(not owner.exists() for owner in (bundle, worker, *homes))
        assert len(probes) == 2
        assert (
            kwargs["expected_stdout"]
            == "MOLT_RELEASE_CONSUMER_OK|--guest-flag|two words\n"
        )
        calls.append(kwargs["replay"])
        return {"retained": True}

    from tools.release import consumer_replay

    monkeypatch.setattr(consumer_replay, "execute", execute)
    replay = {"cells": "all native and WASM cells use the one prepared root"}
    kwargs = dict(
        root=tmp_path,
        bundle_root=bundle,
        worker_root=worker,
        coordinates=coordinates,
        proofs=proofs,
        evidence=tmp_path / "evidence",
        replay=replay,
        supervisor=tmp_path / "supervisor",
    )
    if corrupt:
        with pytest.raises(RuntimeError, match="changed before its standalone run"):
            verify_consumer._uninstall_and_replay(**kwargs)
        assert calls == []
    else:
        assert verify_consumer._uninstall_and_replay(**kwargs) == {"retained": True}
        assert calls == [replay]
    assert all(proof["commands"] == [] for proof in proofs)


def test_consumer_guest_program_stdout_is_its_argv_under_cpython(tmp_path: Path):
    # CPython is the independent oracle every installed cell must reproduce.
    minor = f"{sys.version_info.major}.{sys.version_info.minor}"
    source = tmp_path / "release_consumer.py"
    source.write_bytes(release_authority.consumer_guest_source(minor).encode())
    result = _COMMANDS.run(
        [sys.executable, "-I", "-B", str(source), "--guest-flag", "two words"],
        capture_output=True,
        check=True,
        timeout=30,
    )
    stdout = result.stdout.replace(b"\r\n", b"\n")
    assert stdout == b"MOLT_RELEASE_CONSUMER_OK|--guest-flag|two words\n"
    assert stdout == release_authority.CONSUMER_EXPECTED_STDOUT.encode()


@pytest.mark.parametrize("invalid_path", [None, 0, False, [], {}])
def test_consumer_admission_rejects_nontext_manifest_path(release_inputs, invalid_path):
    candidate_dir = release_inputs["candidate_root"] / "linux-x86_64"
    candidate = release_authority._load_candidate(candidate_dir / "candidate.json")
    receipt_path = candidate_dir / "consumer-verification.json"
    payload = json.loads(receipt_path.read_text(encoding="utf-8"))
    cell = next(
        row
        for row in payload["python_proofs"][0]["cells"]
        if row["lane"]["target"] == "wasm"
    )
    cell["manifest"]["path"] = invalid_path
    release_model.write_json(receipt_path, payload)
    with pytest.raises(
        ValueError,
        match="release consumer wasm-wasm-dev-dev-fast-release manifest identity",
    ):
        release_authority._admit_candidate(
            candidate,
            candidate_dir,
            version=release_inputs["version"],
            source_sha=release_inputs["source_sha"],
            source_date_epoch=release_inputs["source_date_epoch"],
            wheel_record=candidate["wheel"],
            supervisor=Path("/fixture-supervisor"),
        )


def test_consumer_admission_requires_bound_target_profile_python_closure(
    release_inputs,
):
    candidate_dir = release_inputs["candidate_root"] / "linux-x86_64"
    candidate = release_authority._load_candidate(candidate_dir / "candidate.json")
    receipt_path = candidate_dir / "consumer-verification.json"
    valid = json.loads(receipt_path.read_text(encoding="utf-8"))

    def admit(payload):
        release_model.write_json(receipt_path, payload)
        return release_authority._admit_candidate(
            candidate,
            candidate_dir,
            version=release_inputs["version"],
            source_sha=release_inputs["source_sha"],
            source_date_epoch=release_inputs["source_date_epoch"],
            wheel_record=candidate["wheel"],
            supervisor=Path("/fixture-supervisor"),
        )

    admitted = admit(valid)
    assert admitted[:-1] == candidate["artifacts"]
    assert admitted[-1]["kind"] == "molt-consumer-evidence"
    # Mutate independent transport transcripts, never validator expectations.
    elsewhere = "/consumer/elsewhere/release_consumer.py"

    def role(p, name):
        return next(command for command in p["commands"] if command["role"] == name)

    def collide_wasm_outputs(p):
        # The sealed argv uses /work in both cells. Only the host outputs alias.
        dev, release = p["cells"][8:10]
        release.update(output=dev["output"], artifact=copy.deepcopy(dev["artifact"]))

    variants = []
    for field in (
        "cells",
        "commands",
        "execution",
        "reference_python",
        "source",
        "source_sha256",
        "compilation",
    ):
        payload = copy.deepcopy(valid)
        del payload["python_proofs"][0][field]
        variants.append(payload)
    for key, value in (
        ("role", "run_native-native-release-release-output-release"),
        ("returncode", False),
        ("returncode", 1),
        ("duration_seconds", True),
        ("duration_seconds", -1),
        ("stdout_sha256", "invalid"),
    ):
        payload = copy.deepcopy(valid)
        payload["python_proofs"][0]["commands"][-1][key] = value
        variants.append(payload)
    for mutate in (
        # Missing or rebound cold evidence cannot be replaced by warm success.
        lambda p: p["commands"].remove(
            role(p, "cold_build_native-native-dev-dev-fast-release")
        ),
        lambda p: role(p, "cold_build_native-native-dev-dev-fast-release")[
            "argv"
        ].__setitem__(9, "3.11"),
        lambda p: role(p, "cold_build_wasm-wasm-dev-dev-fast-release")[
            "argv"
        ].__setitem__(0, "/consumer/other-molt"),
        lambda p: role(p, "cold_build_wasm-wasm-dev-dev-fast-release").update(
            role="build_wasm-wasm-dev-dev-fast-release"
        ),
        # Missing installed commands and unbound native/WASM inputs.
        lambda p: p["commands"].pop(),
        lambda p: p["commands"].__delitem__(slice(-2, None)),
        lambda p: p["cells"][8]["manifest"].update(path="/another/manifest.json"),
        lambda p: p["cells"][0].update(manifest={}),
        # Wrong launcher, target, profile, Python, source or build mode.
        lambda p: role(p, "build_native-native-release-release-output-release")[
            "argv"
        ].__setitem__(7, "dev"),
        lambda p: role(p, "build_native-native-dev-dev-fast-release")[
            "argv"
        ].__setitem__(9, "3.11"),
        lambda p: role(p, "build_native-native-dev-dev-fast-release")[
            "argv"
        ].__delitem__(slice(8, 10)),
        lambda p: role(p, "build_wasm-wasm-dev-dev-fast-release")["argv"].__setitem__(
            0, "/consumer/molt"
        ),
        lambda p: role(p, "build_wasm-wasm-release-release-output-release")[
            "argv"
        ].__setitem__(3, "native"),
        lambda p: role(p, "build_wasm-wasm-release-release-output-release")[
            "argv"
        ].__setitem__(7, "dev"),
        lambda p: role(p, "build_wasm-wasm-dev-dev-fast-release")["argv"].__setitem__(
            9, "3.11"
        ),
        lambda p: role(p, "build_wasm-wasm-dev-dev-fast-release")["argv"].__setitem__(
            -1, elsewhere
        ),
        lambda p: role(p, "build_wasm-wasm-dev-dev-fast-release")["argv"].pop(),
        lambda p: role(p, "build_wasm-wasm-release-release-output-release")[
            "argv"
        ].__setitem__(1, "run"),
        lambda p: role(p, "build_wasm-wasm-dev-dev-fast-release")["argv"].remove(
            "--require-linked"
        ),
        lambda p: p.update(source=elsewhere),
        lambda p: p.update(source="relative/release_consumer.py"),
        lambda p: p.update(source_sha256="f" * 64),
        lambda p: role(p, "cli_setup")["argv"].__setitem__(0, "/consumer/bootstrap.py"),
        lambda p: role(p, "worker_help").update(argv=["/other/molt-worker", "--help"]),
        lambda p: role(p, "worker_help")["argv"].__setitem__(1, "--version"),
        lambda p: role(p, "environment")["argv"].__setitem__(4, "3.12"),
        # Missing, duplicate, misordered and relabelled target/profile cells.
        lambda p: p["cells"].pop(),
        lambda p: p["cells"].__setitem__(3, copy.deepcopy(p["cells"][2])),
        lambda p: p["cells"].reverse(),
        lambda p: p["cells"][8]["lane"].update(target="native"),
        lambda p: p["cells"][1]["lane"].update(guest_profile="dev"),
        lambda p: p["cells"][0].update(unexpected=True),
        # Wrong production compiler and output binding.
        lambda p: p["cells"][2].update(compiler_sha256="f" * 64),
        lambda p: p["cells"][3].update(compiler_fingerprint="c" * 64),
        lambda p: p["cells"][0].update(compiler_fingerprint="z" * 64),
        lambda p: p["cells"][0]["artifact"].update(path=p["cells"][1]["output"]),
        lambda p: p["cells"][2]["artifact"].update(
            path=p["cells"][3]["artifact"]["path"]
        ),
        lambda p: p["cells"][3]["artifact"].update(size=0),
        lambda p: p["cells"][3]["artifact"].update(sha256="invalid"),
        collide_wasm_outputs,
    ):
        payload = copy.deepcopy(valid)
        mutate(payload["python_proofs"][0])
        variants.append(payload)
    for proofs in (
        [],
        valid["python_proofs"][:-1],
        [valid["python_proofs"][0]] * len(valid["python_proofs"]),
        list(reversed(valid["python_proofs"])),
    ):
        payload = copy.deepcopy(valid)
        payload["python_proofs"] = proofs
        variants.append(payload)
    payload = copy.deepcopy(valid)
    del payload["python_proofs"]
    variants.append(payload)
    for key, value in (
        ("python", "3.99"),
        ("reference_python", "3.12.0"),
    ):
        payload = copy.deepcopy(valid)
        payload["python_proofs"][0][key] = value
        variants.append(payload)
    for section, key, value in (
        ("host", "platform", "macos"),
        ("host", "arch", "aarch64"),
        ("host", "pointer_bits", 32),
        ("host", "pointer_bits", True),
        ("python", "version", "3.12.0"),
        ("python", "implementation", "PyPy"),
        ("python", "gil_disabled", True),
        ("python", "gil_disabled", 0),
        ("python", "executable", "relative/python"),
        ("python", "sha256", "invalid"),
        ("python", "size", True),
        ("python", "size", 0),
    ):
        payload = copy.deepcopy(valid)
        payload["python_proofs"][0]["execution"][section][key] = value
        variants.append(payload)
    for key, value in (
        ("schema", "molt.release-consumer-proof.v4"),
        ("python_policy_sha256", "f" * 64),
        ("candidate_sha256", "f" * 64),
        ("passed", True),
        ("selected", len(valid["python_proofs"]) * 2),
        ("executed", float(valid["executed"])),
        ("guest_cells", [["native", "dev"], ["native", "release"]]),
        ("expected_stdout", "MOLT_RELEASE_CONSUMER_OK\n"),
    ):
        payload = copy.deepcopy(valid)
        payload[key] = value
        variants.append(payload)
    payload = copy.deepcopy(valid)
    for cell in payload["python_proofs"][1]["cells"]:
        cell["compiler_fingerprint"] = "c" * 64
    variants.append(payload)
    payload = copy.deepcopy(valid)
    first, second = payload["python_proofs"][:2]
    second["execution"]["python"]["executable"] = first["execution"]["python"][
        "executable"
    ]
    second["commands"][0]["argv"][-1] = first["commands"][0]["argv"][-1]
    variants.append(payload)
    # A consistent coordinate from another installed bundle is not one install.
    payload = copy.deepcopy(valid)
    payload["python_proofs"][1] = json.loads(
        json.dumps(payload["python_proofs"][1]).replace(
            "/consumer/bundle/", "/consumer/other/"
        )
    )
    variants.append(payload)
    for payload in variants:
        with pytest.raises(ValueError, match="release consumer"):
            admit(payload)
    admitted = admit(valid)
    assert admitted[:-1] == candidate["artifacts"]
    assert admitted[-1]["kind"] == "molt-consumer-evidence"


@pytest.mark.parametrize(
    ("system", "machine", "expected"),
    [
        ("Linux", "AMD64", ("linux", "x86_64")),
        ("Linux", "arm64", ("linux", "aarch64")),
        ("Darwin", "aarch64", ("macos", "arm64")),
        ("Windows", "AMD64", ("windows", "x86_64")),
        ("Windows", "ARM64", ("windows", "arm64")),
    ],
)
def test_consumer_host_normalization_policy(system, machine, expected):
    # Alias policy only: this does not claim execution on these foreign hosts.
    assert host_coordinate(system, machine) == expected


def test_index_rehashes_all_staged_destinations_before_publication(
    tmp_path, monkeypatch, release_inputs
):
    real_copy = release_authority._copy_verified_release_file
    count = 0

    def corrupt_prior_asset(source, destination, expected):
        nonlocal count
        real_copy(source, destination, expected)
        count += 1
        # Copies 1-3 stage the evidence archive and the H0 manifest and
        # attestation; corrupt the archive after a later asset is verified.
        if count == 5:
            (
                destination.parent / release_inputs["release_exit_archive"].name
            ).write_bytes(b"changed after verification")

    monkeypatch.setattr(
        release_authority, "_copy_verified_release_file", corrupt_prior_asset
    )
    with pytest.raises(ValueError, match="digest mismatch"):
        release_authority.assemble_index(**release_inputs, output=tmp_path / "publish")
    assert not (tmp_path / "publish").exists()


def test_extract_rejects_noncanonical_zip_and_preserves_foreign_destination(
    tmp_path, release_evidence_inputs
):
    archive = (
        tmp_path / "noncanonical" / release_evidence_inputs["release_exit_archive"].name
    )
    archive.parent.mkdir()
    with zipfile.ZipFile(archive, "w") as handle:
        handle.writestr("release-exit.json", json.dumps({"source_sha": "a" * 40}))
    output = tmp_path / "extracted"
    output.mkdir()
    (output / "foreign").write_bytes(b"preserve")
    with pytest.raises(ValueError, match="canonical reproducible ZIP"):
        release_evidence.extract_release_exit(
            archive=archive,
            source_sha="a" * 40,
            source_date_epoch=1_700_000_000,
            output=output,
        )
    assert (output / "foreign").read_bytes() == b"preserve"


def test_provenance_checks_repository_workflow_source_and_hosted_signer(
    tmp_path, monkeypatch
):
    subject = tmp_path / "receipt.json"
    subject.write_text("{}", encoding="utf-8")
    calls = []
    monkeypatch.setattr(
        release_evidence,
        "_COMMANDS",
        SimpleNamespace(run=lambda command, **kwargs: calls.append(command)),
    )
    release_evidence.verify_provenance(
        subject, source_sha="a" * 40, workflow="verified-subset.yml"
    )
    command = calls[0]
    repository = release_model.load_config()["repository"]
    name = f"{repository['owner']}/{repository['name']}"
    assert command[command.index("--repo") + 1] == name
    assert (
        command[command.index("--signer-workflow") + 1]
        == f"{name}/.github/workflows/verified-subset.yml"
    )
    assert command[command.index("--source-digest") + 1] == "a" * 40
    assert "--deny-self-hosted-runners" in command
    assert "https://slsa.dev/provenance/v1" in command


def test_provenance_failure_is_not_a_digest_only_success(tmp_path, monkeypatch):
    subject = tmp_path / "subject.json"
    subject.write_text("{}", encoding="utf-8")

    def reject(command, **kwargs):
        raise subprocess.CalledProcessError(1, command)

    monkeypatch.setattr(release_evidence, "_COMMANDS", SimpleNamespace(run=reject))
    with pytest.raises(subprocess.CalledProcessError):
        release_evidence.verify_provenance(
            subject, source_sha="a" * 40, workflow="release.yml"
        )


def test_e3_provenance_cannot_succeed_with_an_empty_subject_glob(tmp_path):
    manifest = tmp_path / "release-exit.json"
    manifest.write_text(
        json.dumps(
            {"source_sha": "a" * 40, "findings": {"version": "1.0.0"}, "evidence": []}
        ),
        encoding="utf-8",
    )
    with pytest.raises(ValueError, match="every exact E3"):
        release_evidence.verify_e3_provenance(
            manifest,
            report=release_exit_gate.ReleaseGateReport(
                "a" * 40, "PASS", True, (), (), "1.0.0", ("e3_verified_subset.example",)
            ),
        )


def test_release_workflow_binds_all_admission_and_publication_consumers():
    workflow = (ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8")
    assert "push:" not in workflow
    assert "gh release create" not in workflow
    assert "--release-exit-sha256" in workflow
    assert "--release-exit-archive" in workflow
    assert "--release-id" in workflow
    assert "phase_exit_manifest prepare" in workflow
    assert "phase_exit_manifest seal" in workflow
    assert "subject-path: dist/publish/*" in workflow
    assert "release_authority verify-signed" in workflow
    assert "release_authority download-evidence" in workflow
    assert "release_authority promote-release" in workflow
    assert "gh api --method PATCH" not in workflow
    assert "--evidence-asset-id" in workflow
    assert "--clobber" not in workflow
    assert "gh release upload" not in workflow
    assert "gh release download" not in workflow
    assert workflow.count("attestations: read") == 2
    assert "find dist/release-exit" not in workflow


def test_promotion_cli_binds_ids_and_shared_verifiers(tmp_path, monkeypatch):
    calls = []
    monkeypatch.setattr(
        release_authority,
        "promote_release",
        lambda *args, **kwargs: calls.append((args, kwargs)),
    )
    monkeypatch.setattr(
        sys,
        "argv",
        [
            "release_authority",
            "promote-release",
            "--version",
            "0.0.1",
            "--source-sha",
            "a" * 40,
            "--release-id",
            "17",
            "--evidence-asset-id",
            "23",
            "--local",
            str(tmp_path),
        ],
    )
    release_authority.main()
    assert calls == [
        (
            ("0.0.1", "a" * 40),
            {
                "release_id": 17,
                "evidence_asset_id": 23,
                "local": tmp_path,
                "verify_local": release_authority.verify_signed_release,
                "verify_copy": release_authority._verify_release_copy,
            },
        )
    ]


def test_consumer_archive_cannot_change_during_semantic_admission(
    release_inputs, monkeypatch
):
    from tools.release import consumer_replay

    candidate_dir = release_inputs["candidate_root"] / "linux-x86_64"
    candidate = release_authority._load_candidate(candidate_dir / "candidate.json")
    archive = candidate_dir / consumer_replay.archive_filename(candidate)
    original_validate = consumer_replay.validate

    def validate_then_replace(*args, **kwargs):
        original_validate(*args, **kwargs)
        archive.write_bytes(b"unvalidated replacement after extraction")

    monkeypatch.setattr(consumer_replay, "validate", validate_then_replace)
    with pytest.raises(ValueError, match="changed"):
        consumer_replay.admit_archive(
            candidate_dir=candidate_dir,
            candidate=candidate,
            supervisor=Path("/fixture-supervisor"),
        )


def test_consumer_archive_candidate_is_the_admitted_object(release_inputs):
    from tools.release import consumer_replay

    candidate_dir = release_inputs["candidate_root"] / "linux-x86_64"
    candidate = release_authority._load_candidate(candidate_dir / "candidate.json")
    different = copy.deepcopy(candidate)
    different["source_sha"] = "f" * 40
    # Same path and filename; an in-memory source object must not be silently
    # replaced by whatever candidate happens to be packaged on disk.
    with pytest.raises(ValueError, match="candidate differs from admitted"):
        consumer_replay.admit_archive(
            candidate_dir=candidate_dir,
            candidate=different,
            supervisor=Path("/fixture-supervisor"),
        )


@pytest.mark.parametrize("defect", ["unreferenced-buffer", "unretired-root"])
def test_consumer_resource_transport_refuses_extra_storage(release_inputs, defect):
    from tools.release import consumer_replay

    candidate_dir = release_inputs["candidate_root"] / "linux-x86_64"
    consumer = json.loads(
        (candidate_dir / "consumer-verification.json").read_text(encoding="utf-8")
    )
    if defect == "unreferenced-buffer":
        (candidate_dir / "execution-inputs/extra").write_bytes(b"unadmitted")
    else:
        (candidate_dir / "consumer-evidence/rootfs").mkdir()
    with pytest.raises(ValueError, match="resource closure|unretired root"):
        consumer_replay.validate_resources(
            evidence_root=candidate_dir, consumer=consumer
        )


@pytest.mark.parametrize("indices", [(0,), (8,), (0, 8)])
def test_component_scope_retains_transport_closure_but_never_release_acceptance(
    release_inputs, indices
):
    # Reuse the independent literal command oracle and retained transport bytes.
    # Native supervisor execution remains the explicitly mocked fixture boundary.
    candidate_dir = release_inputs["candidate_root"] / "linux-x86_64"
    candidate = release_authority._load_candidate(candidate_dir / "candidate.json")
    lane_values = tuple(EXPECTED_LANES[index] for index in indices)
    lanes = tuple(release_authority.consumer_lanes()[index] for index in indices)
    component = release_authority.ConsumerComponent("3.12", lanes, "micro")
    payload = _consumer_transport_receipt(
        candidate, python_minor="3.12", lane_values=lane_values
    )
    payload.update(
        schema="molt.release-consumer-component-proof.v3",
        scope={
            "python": "3.12",
            "lanes": [dict(zip(LANE_FIELDS, row, strict=True)) for row in lane_values],
            "stdlib_profile": "micro",
        },
    )
    kwargs = dict(evidence_root=candidate_dir, supervisor=Path("/fixture-supervisor"))
    release_authority.validate_component_consumer_proof(
        payload, candidate, component=component, **kwargs
    )
    # Exercise the actual candidate release consumer, not only the helper.
    release_model.write_json(candidate_dir / "consumer-verification.json", payload)
    with pytest.raises(ValueError, match="release consumer proof header is invalid"):
        release_authority._admit_candidate(
            candidate,
            candidate_dir,
            version=release_inputs["version"],
            source_sha=release_inputs["source_sha"],
            source_date_epoch=release_inputs["source_date_epoch"],
            wheel_record=candidate["wheel"],
            supervisor=kwargs["supervisor"],
        )
    # A genuine focused receipt cannot grant full acceptance, even if relabelled.
    for promote in (False, True):
        invalid = copy.deepcopy(payload)
        if promote:
            invalid["schema"] = "molt.release-consumer-proof.v13"
            invalid.pop("scope")
        with pytest.raises(ValueError):
            release_authority.validate_consumer_proof(invalid, candidate, **kwargs)
    for mutate in (
        lambda p: p["scope"].update(python="3.13"),
        lambda p: p["scope"].update(stdlib_profile="full"),
        lambda p: p["python_proofs"].clear(),
        lambda p: p["python_proofs"][0]["cells"].clear(),
        lambda p: p["pip_proof"]["commands"].pop(2),
        lambda p: p["python_proofs"][0]["commands"].__setitem__(
            4, p["python_proofs"][0]["commands"][-1]
        ),
    ):
        invalid = copy.deepcopy(payload)
        mutate(invalid)
        with pytest.raises(ValueError):
            release_authority.validate_component_consumer_proof(
                invalid, candidate, component=component, **kwargs
            )


@pytest.mark.parametrize(
    "selection", ["native", "wasm", "duplicate", "partial", "unknown-python"]
)
def test_component_consumer_cli_dispatch_is_explicit_and_source_derived(
    monkeypatch, tmp_path, selection
):
    import sys

    lanes = release_authority.consumer_lanes()
    lane = (
        next(lane for lane in lanes if lane.backend == selection)
        if selection in {"native", "wasm"}
        else lanes[0]
    )
    args = [
        "verify_consumer",
        "--candidate",
        str(tmp_path),
        "--receipt",
        str(tmp_path / "consumer-component-verification.json"),
        "--execution-archive-cache",
        str(tmp_path / "archives"),
        "--compile-memory-max-bytes",
        "1073741824",
        "--compile-workspace-max-bytes",
        "1073741824",
        "--compile-runtime-max-seconds",
        "60",
        "--component-python",
        "9.9" if selection == "unknown-python" else "3.12",
        "--component-lane",
        lane.id,
    ]
    if selection != "partial":
        args += ["--component-stdlib-profile", "micro"]
    if selection == "duplicate":
        args += ["--component-lane", lane.id]
    monkeypatch.setattr(sys, "argv", args)
    calls = []
    monkeypatch.setattr(
        verify_consumer, "verify", lambda *a, **kw: calls.append((a, kw)) or {}
    )
    if selection in {"native", "wasm"}:
        verify_consumer.main()
        assert len(calls) == 1
        assert calls[0][1]["component"] == release_authority.ConsumerComponent(
            "3.12", (lane,), "micro"
        )
    else:
        with pytest.raises(SystemExit) as error:
            verify_consumer.main()
        assert error.value.code == 2 and calls == []


def test_preview_index_publishes_exact_tier1_hosts_and_authenticated_consumer_scope(
    tmp_path: Path,
    release_source: compiler_payload.GitSourceSnapshot,
    release_evidence_inputs: dict[str, object],
    consumer_transport_boundary: None,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    # Transport fixtures exercise real scope, hash, role and index validation.
    # Their sealed command/provider boundaries do not qualify either flagship.
    version = "0.9.0"
    monkeypatch.setattr(release_authority, "_project_version", lambda: version)
    fixture_git = release_authority._git
    monkeypatch.setattr(
        release_authority,
        "_git",
        lambda *args: (
            f"v{version}"
            if args == ("tag", "--points-at", "HEAD", "--list", f"v{version}")
            else fixture_git(*args)
        ),
    )
    sha = release_evidence_inputs["source_sha"]
    wheel, candidates = _assemble_transport_inputs(
        tmp_path, release_source, version=version, preview=True
    )
    from tests.tools.test_known_issues import _LEDGER

    ledger = _LEDGER.replace("HF-1 | v0_1_blocking", "HF-1 | tier2").replace(
        "| HF-3 | post_v0_1 |", "| HF-3 | post_v0_1 |\n| HF-4 | post_v0_1 |"
    )
    findings = release_exit_gate.SourceFindings(
        "b" * 40, release_exit_gate.finding_status.project(ledger), version
    )
    assert not findings.status.problems and not findings.holding_findings
    monkeypatch.setattr(
        release_exit_gate, "source_findings", lambda root, source_sha: findings
    )
    monkeypatch.setattr(
        release_exit_gate,
        "verify_release_bundle",
        lambda manifest, **kwargs: release_exit_gate.ReleaseGateReport(
            sha,
            "PASS",
            True,
            (),
            (),
            version,
            ("e3_verified_subset.one", "e3_verified_subset.two"),
        ),
    )
    authentications = []
    monkeypatch.setattr(
        release_evidence,
        "verify_e3_provenance",
        lambda manifest, *, report: authentications.append(report.version),
    )
    output = tmp_path / "publish"
    inputs = {
        **release_evidence_inputs,
        "version": version,
        "phase_exit_manifest": None,
        "wheel": wheel,
        "candidate_root": candidates,
    }
    manifest = release_authority.assemble_index(**inputs, output=output)
    assert authentications == [version]
    assert "phase_exit" not in manifest
    assert {
        candidate["platform"] + "-" + candidate["arch"]
        for candidate in manifest["artifacts"]
    } == {"linux-x86_64", "macos-arm64"}
    assert len(manifest["artifacts"]) == 8
    assert len((output / "SHA256SUMS").read_text(encoding="utf-8").splitlines()) == 9
    assert not (output / wheel.name).exists()
    notes = (output / "RELEASE_NOTES.md").read_text(encoding="utf-8")
    assert sha in notes and "Fails only on Windows" in notes and "Later work" in notes
    for key, value in (("phase_exit", {}), ("version", "1.0.0")):
        with pytest.raises(ValueError):
            release_model.validate_release_manifest({**manifest, key: value})
    for host in ("linux-x86_64", "macos-arm64"):
        directory = candidates / host
        candidate = json.loads(
            (directory / "candidate.json").read_text(encoding="utf-8")
        )
        wrong = _consumer_transport_receipt(candidate)
        with pytest.raises(ValueError, match="proof header"):
            release_authority.validate_consumer_proof(
                wrong,
                candidate,
                evidence_root=directory,
                supervisor=Path("/fixture-supervisor"),
            )


def test_e3_signer_checks_exact_selected_subjects_and_rejects_a_carried_role(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    sha = "a" * 40
    rows = []
    for name in ("linux", "macos"):
        path = tmp_path / f"{name}.json"
        path.write_text(name, encoding="utf-8")
        rows.append(
            {
                "role": release_exit_gate.verified_subset_evidence_role(name),
                "path": path.name,
                "sha256": release_model.sha256_file(path),
                "size": path.stat().st_size,
            }
        )
    report = release_exit_gate.ReleaseGateReport(
        sha, "PASS", True, (), (), "0.9.0", tuple(row["role"] for row in rows)
    )
    manifest = tmp_path / "release-exit.json"
    payload = {
        "source_sha": sha,
        "findings": {"version": report.version},
        "evidence": rows,
    }
    release_model.write_json(manifest, payload)
    signatures = []
    monkeypatch.setattr(
        release_evidence,
        "verify_provenance",
        lambda path, *, source_sha, workflow: signatures.append(
            (path.name, source_sha, workflow)
        ),
    )
    release_evidence.verify_e3_provenance(manifest, report=report)
    assert signatures == [
        (name + ".json", sha, "verified-subset.yml") for name in ("linux", "macos")
    ]
    rows.append(
        {**rows[0], "role": release_exit_gate.verified_subset_evidence_role("extra")}
    )
    release_model.write_json(manifest, payload)
    with pytest.raises(ValueError, match="every exact E3"):
        release_evidence.verify_e3_provenance(manifest, report=report)
