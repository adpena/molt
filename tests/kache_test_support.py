"""Hermetic selectors and receipt-backed tool inputs for compiler-cache tests."""

from pathlib import Path
import os
import sys

import pytest

from molt.cargo_execution_policy import (
    CARGO_WRAPPER_ENV_NAMES,
    KACHE_ENV_NAMES,
    RUST_COMPILER_CACHE_ENV,
)


def isolate_compiler_cache_environment(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    """Select no ambient wrapper, kache setting or installed tool; mode off.

    A compiler-cache test selects mode kache itself.
    """
    for name in tuple(os.environ):
        if name.upper() in {
            *CARGO_WRAPPER_ENV_NAMES,
            *KACHE_ENV_NAMES,
            RUST_COMPILER_CACHE_ENV,
        }:
            monkeypatch.delenv(name, raising=False)
    monkeypatch.setenv("MOLT_TARGET_ROOT", str(tmp_path / "unprovisioned-tools"))
    monkeypatch.setenv(RUST_COMPILER_CACHE_ENV, "off")


def provision_fixture_kache(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> tuple[Path, Path]:
    """Provision and discover an attested kache pin; never execute it.

    The selection contract needs a provisioned tool, not kache's compiler or
    daemon behavior. The fixture pins the running native Python image as both
    executables through the real archive, manifest and receipt boundaries.
    """
    from molt import tool_releases
    from tests.test_tool_releases import _sha256, _write_manifest, _zip_archive

    source = tmp_path / "fixture-source"
    source.mkdir()
    downloads = tmp_path / "downloads"
    downloads.mkdir()
    archive = downloads / "kache-1.2.3.zip"
    suffix = ".exe" if os.name == "nt" else ""
    image = Path(sys.executable).read_bytes()
    _zip_archive(
        archive,
        f"kache{suffix}",
        image,
        extra={f"kache-engine{suffix}": image + b"engine"},
    )
    data = archive.read_bytes()
    _write_manifest(
        source,
        {
            "url": f"https://github.com/o/r/releases/download/v1.2.3/{archive.name}",
            "size": len(data),
            "sha256": _sha256(data),
            "archive_member": f"kache{suffix}",
        },
        tool="kache",
        companions=("kache-engine",),
    )
    releases = tool_releases.load_tool_releases(source)
    monkeypatch.setattr(tool_releases, "load_tool_releases", lambda _root: releases)
    root = tmp_path / "provisioned-tools"
    discovery = tool_releases.provision_tool(
        releases["kache"], root, downloads=downloads
    )
    return root, discovery.executable
