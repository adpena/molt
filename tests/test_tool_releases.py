"""Pinned tool releases: one manifest, digest-verified provisioning, attested discovery."""

from __future__ import annotations

import hashlib
import io
import json
import os
import shutil
import tarfile
import zipfile
from pathlib import Path

import pytest

from molt import tool_releases
from molt.dx import TOOLCHAINS_DIRNAME
from tests.process_guard_common import current_thread_only

ROOT = Path(__file__).resolve().parents[1]


def _sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def test_repository_manifest_pins_every_host_asset_of_wasm_tools() -> None:
    releases = tool_releases.load_tool_releases(ROOT)
    release = releases["wasm-tools"]
    assert release.executable == "wasm-tools"
    assert set(release.assets) >= {
        "x86_64-windows",
        "x86_64-linux",
        "aarch64-linux",
        "x86_64-macos",
        "aarch64-macos",
    }
    for asset in release.assets.values():
        assert asset.url.startswith(
            "https://github.com/bytecodealliance/wasm-tools/releases/download/"
            f"v{release.version}/"
        )
        assert asset.archive_member.endswith(("wasm-tools", "wasm-tools.exe"))
    assert release.prefix_name == f"wasm-tools-{release.version}"
    assert release.provenance.kind == tool_releases.PROVENANCE_GITHUB_RELEASE


def test_repository_manifest_pins_uv_for_every_managed_host() -> None:
    release = tool_releases.tool_release("uv", ROOT)
    assert release.version == "0.13.6"
    assert release.executable == "uv"
    assert release.provenance.release_id == 424920657
    assert release.provenance.url == (
        "https://api.github.com/repos/astral-sh/uv/releases/tags/0.13.6"
    )
    assert set(release.assets) == {
        f"{arch}-{system}"
        for arch in ("x86_64", "aarch64")
        for system in ("windows", "linux", "macos")
    }
    triples = {
        "windows": "pc-windows-msvc",
        "linux": "unknown-linux-musl",
        "macos": "apple-darwin",
    }
    for key, asset in release.assets.items():
        arch, system = key.split("-", 1)
        stem = f"uv-{arch}-{triples[system]}"
        suffix = "zip" if system == "windows" else "tar.gz"
        assert asset.url == (
            f"https://github.com/astral-sh/uv/releases/download/0.13.6/{stem}.{suffix}"
        )
        assert asset.archive_member == (
            "uv.exe" if system == "windows" else f"{stem}/uv"
        )


def test_repository_manifest_pins_node_from_the_official_distribution() -> None:
    release = tool_releases.load_tool_releases(ROOT)["node"]
    assert release.provenance.kind == tool_releases.PROVENANCE_CHECKSUM_MANIFEST
    assert release.provenance.url == (
        f"https://nodejs.org/dist/v{release.version}/SHASUMS256.txt"
    )
    assert release.provenance.release_id is None
    assert set(release.assets) == {
        "x86_64-windows",
        "aarch64-windows",
        "x86_64-linux",
        "aarch64-linux",
        "x86_64-macos",
        "aarch64-macos",
    }
    for asset in release.assets.values():
        assert asset.url.startswith(f"https://nodejs.org/dist/v{release.version}/")
        assert asset.archive_member.endswith(("/bin/node", "/node.exe"))


def test_checksum_manifest_assets_must_live_in_the_manifest_directory(
    tmp_path: Path,
) -> None:
    (tmp_path / "config").mkdir(parents=True)
    manifest = tmp_path / "config" / "tool_releases.toml"

    def write(asset_url: str, provenance_url: str) -> None:
        manifest.write_text(
            "\n".join(
                [
                    f"schema_version = {tool_releases.TOOL_RELEASES_SCHEMA_VERSION}",
                    "[tools.demo]",
                    'version = "1.2.3"',
                    'executable = "demo"',
                    "[tools.demo.provenance]",
                    'kind = "checksum-manifest"',
                    f'url = "{provenance_url}"',
                    f"[tools.demo.assets.{tool_releases.host_asset_key()}]",
                    f'url = "{asset_url}"',
                    "size = 1",
                    f'sha256 = "{"a" * 64}"',
                    'archive_member = "demo-1.2.3/demo"',
                ]
            )
            + "\n",
            encoding="utf-8",
        )

    write(
        "https://dist.example/v1.2.3/demo-1.2.3.tar.gz",
        "https://dist.example/v1.2.3/SHASUMS256.txt",
    )
    assert tool_releases.load_tool_releases(tmp_path)["demo"].provenance.kind == (
        tool_releases.PROVENANCE_CHECKSUM_MANIFEST
    )
    write(
        "https://dist.example/v1.2.4/demo-1.2.3.tar.gz",
        "https://dist.example/v1.2.3/SHASUMS256.txt",
    )
    with pytest.raises(
        tool_releases.ToolReleaseError, match=r"own\s+version directory"
    ):
        tool_releases.load_tool_releases(tmp_path)
    write(
        "https://dist.example/v1.2.3/demo-1.2.3.tar.gz",
        "https://dist.example/v1.2.3/checksums.txt",
    )
    with pytest.raises(tool_releases.ToolReleaseError, match="SHASUMS256"):
        tool_releases.load_tool_releases(tmp_path)


def _write_manifest(
    root: Path,
    asset: dict[str, object],
    *,
    tool: str = "demo",
    companions: tuple[str, ...] = (),
) -> None:
    (root / "config").mkdir(parents=True, exist_ok=True)
    lines = [
        f"schema_version = {tool_releases.TOOL_RELEASES_SCHEMA_VERSION}",
        f"[tools.{tool}]",
        'version = "1.2.3"',
        f'executable = "{tool}"',
        *([f"companions = {json.dumps(list(companions))}"] if companions else []),
        f"[tools.{tool}.provenance]",
        'kind = "github-release"',
        'url = "https://api.github.com/repos/o/r/releases/tags/v1.2.3"',
        "release_id = 7",
        f"[tools.{tool}.assets.{tool_releases.host_asset_key()}]",
        *(f"{key} = {json.dumps(value)}" for key, value in asset.items()),
    ]
    (root / "config" / "tool_releases.toml").write_text(
        "\n".join(lines) + "\n", encoding="utf-8"
    )


def _zip_archive(
    path: Path, member: str, payload: bytes, *, extra: dict[str, bytes] | None = None
) -> None:
    with zipfile.ZipFile(path, "w") as bundle:
        bundle.writestr(member, payload)
        for name, content in (extra or {}).items():
            bundle.writestr(name, content)


def test_manifest_refuses_unpinned_or_escaping_assets(tmp_path: Path) -> None:
    good = {
        "url": "https://github.com/o/r/releases/download/v1.2.3/demo-1.2.3.zip",
        "size": 10,
        "sha256": "a" * 64,
        "archive_member": "demo-1.2.3/demo",
    }
    _write_manifest(tmp_path, good)
    assert "demo" in tool_releases.load_tool_releases(tmp_path)
    for defect, message in (
        ({"url": "https://example.com/demo.zip"}, "tag-addressed GitHub release"),
        ({"sha256": "A" * 64}, "64 lowercase hex"),
        ({"size": 0}, "positive integer"),
        ({"archive_member": "../demo"}, "escapes archive"),
    ):
        _write_manifest(tmp_path, {**good, **defect})
        with pytest.raises(tool_releases.ToolReleaseError, match=message):
            tool_releases.load_tool_releases(tmp_path)


def _tool_fixture_archive(path: Path, member: str, payload: bytes) -> None:
    if path.name.endswith(".zip"):
        _zip_archive(path, member, payload)
    else:
        with tarfile.open(path, "w:xz") as archive:
            entry = tarfile.TarInfo(member)
            entry.size = len(payload)
            archive.addfile(entry, io.BytesIO(payload))


def _pinned_release(
    tmp_path: Path, payload: bytes, *, archive_kind: str = "zip"
) -> tuple[tool_releases.ToolRelease, Path]:
    exe = "demo.exe" if os.name == "nt" else "demo"
    archive = tmp_path / f"demo-1.2.3.{archive_kind}"
    _tool_fixture_archive(archive, f"demo-1.2.3/{exe}", payload)
    data = archive.read_bytes()
    _write_manifest(
        tmp_path,
        {
            "url": f"https://github.com/o/r/releases/download/v1.2.3/{archive.name}",
            "size": len(data),
            "sha256": _sha256(data),
            "archive_member": f"demo-1.2.3/{exe}",
        },
    )
    return tool_releases.tool_release("demo", tmp_path), archive


def test_provisioning_installs_and_attests_only_a_byte_exact_download(
    tmp_path: Path,
) -> None:
    release, archive = _pinned_release(tmp_path, b"demo binary")
    downloads = tmp_path / "downloads"
    downloads.mkdir()
    (downloads / archive.name).write_bytes(archive.read_bytes())
    toolchain_root = tmp_path / "target-root"

    discovery = tool_releases.provision_tool(
        release, toolchain_root, downloads=downloads
    )
    assert discovery.prefix == toolchain_root / TOOLCHAINS_DIRNAME / "demo-1.2.3"
    assert discovery.executable.read_bytes() == b"demo binary"
    assert discovery.executable_sha256 == _sha256(b"demo binary")
    attestation = json.loads(
        (discovery.prefix / tool_releases.TOOL_ATTESTATION_FILENAME).read_text(
            encoding="utf-8"
        )
    )
    assert attestation["schema"] == tool_releases.TOOL_ATTESTATION_SCHEMA
    assert attestation["executable_sha256"] == discovery.executable_sha256
    assert tool_releases.discover_tool(release, toolchain_root) == discovery
    from molt.checkout_state import (
        read_checkout_owner,
        CheckoutOwner,
        checkout_state_retirement,
        toolchain_state_use,
    )

    assert read_checkout_owner(discovery.prefix) == CheckoutOwner(
        toolchain_root, "toolchains"
    )
    with toolchain_state_use((discovery.prefix,)):
        with checkout_state_retirement(discovery.prefix) as available:
            assert not available
    with checkout_state_retirement(discovery.prefix) as available:
        assert available
    assert (
        tool_releases.provision_tool(release, toolchain_root, downloads=downloads)
        == discovery
    )


@pytest.mark.skipif(os.name == "nt", reason="Windows never consults the digest cache")
def test_warm_discovery_reuses_the_executable_digest_and_sees_a_rewrite(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    import time

    from molt import toolchain_facts, toolchain_identity

    monkeypatch.setattr(toolchain_identity, "DIGEST_RACY_WINDOW_NS", 0)
    store = toolchain_facts.file_digest_cache_path(
        toolchain_facts._default_molt_cache()
    )

    def next_process() -> None:
        # A new process: a fresh cache over the same host store.
        toolchain_identity._FILE_DIGEST_CACHES.pop(store, None)

    release, archive = _pinned_release(tmp_path, b"demo binary")
    downloads = tmp_path / "downloads"
    downloads.mkdir()
    (downloads / archive.name).write_bytes(archive.read_bytes())
    toolchain_root = tmp_path / "target-root"
    provisioned = tool_releases.provision_tool(
        release, toolchain_root, downloads=downloads
    )
    time.sleep(0.01)  # the install now predates every cache made below
    next_process()
    assert tool_releases.discover_tool(release, toolchain_root) == provisioned

    next_process()
    opened: list[str] = []
    real_os_open, real_io_open = os.open, io.open

    def os_open(path, *args, **kwargs):
        opened.append(os.fspath(path))
        return real_os_open(path, *args, **kwargs)

    def io_open(file, *args, **kwargs):
        if isinstance(file, (str, bytes, os.PathLike)):
            opened.append(os.fsdecode(file))
        return real_io_open(file, *args, **kwargs)

    with pytest.MonkeyPatch.context() as reads:
        reads.setattr(os, "open", os_open)
        reads.setattr(io, "open", io_open)
        assert tool_releases.discover_tool(release, toolchain_root) == provisioned
    executable = provisioned.executable.name
    assert [path for path in opened if Path(path).name == executable] == []

    # Same size, same mtime: only ctime (which no caller can set) shows the write.
    before = provisioned.executable.stat()
    provisioned.executable.write_bytes(b"demo binarX")
    os.utime(provisioned.executable, ns=(before.st_atime_ns, before.st_mtime_ns))
    next_process()
    assert tool_releases.discover_tool(release, toolchain_root) is None


def _counted_discoveries(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> tuple[tool_releases.ToolRelease, Path, tool_releases.ToolDiscovery, list[Path]]:
    """A provisioned demo tool and the executables each discovery hashes."""
    release, archive = _pinned_release(tmp_path, b"demo binary")
    downloads = tmp_path / "downloads"
    downloads.mkdir()
    (downloads / archive.name).write_bytes(archive.read_bytes())
    toolchain_root = tmp_path / "target-root"
    provisioned = tool_releases.provision_tool(
        release, toolchain_root, downloads=downloads
    )
    # Discoveries below start from an empty memo, whatever provisioning did.
    monkeypatch.setattr(tool_releases, "_VERIFIED_DISCOVERIES", {})
    hashed: list[Path] = []
    real_sha256 = tool_releases._file_sha256

    def counted(path: Path, *, label: str) -> str:
        hashed.append(path)
        return real_sha256(path, label=label)

    monkeypatch.setattr(tool_releases, "_file_sha256", counted)
    return release, toolchain_root, provisioned, hashed


def test_a_verified_discovery_is_reused_in_process_until_a_rewrite(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    import time

    from molt import file_hashing

    release, toolchain_root, provisioned, hashed = _counted_discoveries(
        tmp_path, monkeypatch
    )
    monkeypatch.setattr(file_hashing, "DIGEST_RACY_WINDOW_NS", 0)
    time.sleep(0.01)  # the install now predates the first discovery
    assert tool_releases.discover_tool(release, toolchain_root) == provisioned
    assert tool_releases.discover_tool(release, toolchain_root) == provisioned
    assert len(hashed) == 1, "the second discovery reuses the first"

    # Same bytes length, same mtime: only ctime shows the write, and the
    # rewritten executable is verified again and refused.
    before = provisioned.executable.stat()
    provisioned.executable.write_bytes(b"demo binarX")
    os.utime(provisioned.executable, ns=(before.st_atime_ns, before.st_mtime_ns))
    assert tool_releases.discover_tool(release, toolchain_root) is None
    assert len(hashed) == 2


def test_a_discovery_inside_the_racy_window_is_verified_again(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # The install was just written: a later write in the same timestamp tick
    # could keep its signature, so nothing is reused yet.
    release, toolchain_root, provisioned, hashed = _counted_discoveries(
        tmp_path, monkeypatch
    )
    assert tool_releases.discover_tool(release, toolchain_root) == provisioned
    assert tool_releases.discover_tool(release, toolchain_root) == provisioned
    assert len(hashed) == 2


def test_tampered_or_stale_installs_are_not_discoveries(tmp_path: Path) -> None:
    release, archive = _pinned_release(tmp_path, b"demo binary")
    downloads = tmp_path / "downloads"
    downloads.mkdir()
    (downloads / archive.name).write_bytes(archive.read_bytes())
    toolchain_root = tmp_path / "target-root"
    discovery = tool_releases.provision_tool(
        release, toolchain_root, downloads=downloads
    )

    discovery.executable.write_bytes(b"replaced")
    assert tool_releases.discover_tool(release, toolchain_root) is None
    reprovisioned = tool_releases.provision_tool(
        release, toolchain_root, downloads=downloads
    )
    assert reprovisioned.executable.read_bytes() == b"demo binary"

    attestation = discovery.prefix / tool_releases.TOOL_ATTESTATION_FILENAME
    attestation.write_text("{}", encoding="utf-8")
    assert tool_releases.discover_tool(release, toolchain_root) is None
    attestation.unlink()
    assert tool_releases.discover_tool(release, toolchain_root) is None


def test_a_missing_pinned_executable_is_an_input_to_build_reuse(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    import time

    from molt import build_record, input_report

    release, archive = _pinned_release(tmp_path, b"demo binary")
    downloads = tmp_path / "downloads"
    downloads.mkdir()
    (downloads / archive.name).write_bytes(archive.read_bytes())
    toolchain_root = tmp_path / "target-root"
    discovery = tool_releases.provision_tool(
        release, toolchain_root, downloads=downloads
    )
    payload = discovery.executable.read_bytes()
    discovery.executable.unlink()
    ledger = build_record.InputLedger(time.time_ns() + 10 * 10**9)
    monkeypatch.setattr(input_report, "_SINK", ledger)
    assert tool_releases.discover_tool(release, toolchain_root) is None
    monkeypatch.setattr(input_report, "_SINK", None)
    output = tmp_path / "app"
    output.write_bytes(b"compiled output")
    record = build_record.record_path(tmp_path / "state", "a" * 64)
    from molt.build_output_selection import BuildOutputSelection

    selection = BuildOutputSelection.capture(
        str(output), output, out_dir=None, project_root=tmp_path
    )
    from tests.build_record_launcher import LauncherHit, launcher_check

    key = bytes.fromhex("a" * 64)
    assert build_record.write_record(record, key, ledger, output=selection) is None
    assert isinstance(launcher_check(record, key), LauncherHit)
    discovery.executable.write_bytes(payload)
    assert tool_releases.discover_tool(release, toolchain_root) is not None
    assert isinstance(launcher_check(record, key), str)


def test_download_that_disagrees_with_the_pin_is_refused(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    release, archive = _pinned_release(tmp_path, b"demo binary")
    forged = tmp_path / "forged.zip"
    _zip_archive(forged, "demo-1.2.3/demo", b"something else")

    class Response:
        def __init__(self) -> None:
            self._data = forged.read_bytes()

        def __enter__(self) -> Response:
            return self

        def __exit__(self, *_exc: object) -> None:
            return None

        status = 200
        headers = {}

        def geturl(self):
            return next(iter(release.assets.values())).url

        def read(self, size: int = -1) -> bytes:
            data, self._data = (
                self._data[:size] if size > 0 else self._data,
                (self._data[size:] if size > 0 else b""),
            )
            return data

    monkeypatch.setattr(
        tool_releases.urllib.request,
        "build_opener",
        lambda *_: type(
            "Opener", (), {"open": lambda self, request, timeout: Response()}
        )(),
    )
    downloads = tmp_path / "downloads"
    with pytest.raises(tool_releases.ToolReleaseError, match="pinned identity"):
        tool_releases.provision_tool(
            release, tmp_path / "target-root", downloads=downloads
        )
    assert not (downloads / archive.name).exists()
    assert tool_releases.discover_tool(release, tmp_path / "target-root") is None


def test_pinned_executable_prefers_a_provisioned_release(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # No release pinned for the name, or pinned but not provisioned: None, so
    # callers fall back to host discovery rather than a partial install.
    assert tool_releases.pinned_executable("no-such-tool", ROOT) is None
    release = tool_releases.tool_release("node", ROOT)
    toolchain_root = tmp_path / "toolchains"

    monkeypatch.setenv("MOLT_TARGET_ROOT", str(toolchain_root))
    assert tool_releases.pinned_executable("node", ROOT) is None

    prefix = tool_releases.tool_prefix(toolchain_root, release)
    executable = tool_releases.tool_executable(prefix, release)
    executable.parent.mkdir(parents=True)
    executable.write_bytes(b"pinned")
    asset = tool_releases.host_asset(release)
    (prefix / tool_releases.TOOL_ATTESTATION_FILENAME).write_text(
        json.dumps(
            tool_releases._attestation_payload(
                release, asset, hashlib.sha256(b"pinned").hexdigest()
            )
        ),
        encoding="utf-8",
    )
    assert tool_releases.pinned_executable("node", ROOT) == executable


def _installed_demo(tmp_path, monkeypatch):
    release, archive = _pinned_release(tmp_path, b"managed executable generation")
    downloads = tmp_path / "downloads"
    downloads.mkdir()
    (downloads / archive.name).write_bytes(archive.read_bytes())
    toolchain_root = tmp_path / "target-root"
    discovery = tool_releases.provision_tool(
        release, toolchain_root, downloads=downloads
    )
    monkeypatch.setenv("MOLT_TARGET_ROOT", str(toolchain_root))
    return discovery


def test_required_tool_ignores_ambient_path_and_never_provisions(tmp_path, monkeypatch):
    discovery = _installed_demo(tmp_path, monkeypatch)
    # A tripwire must catch this call from any module, so it stays process-wide.
    # Only this thread meets the fake; other threads reach the real function.
    monkeypatch.setattr(
        shutil,
        "which",
        current_thread_only(
            lambda *_a, **_k: pytest.fail("ambient PATH"), shutil.which
        ),
    )
    monkeypatch.setattr(
        tool_releases,
        "provision_tool",
        lambda *_a, **_k: pytest.fail("implicit install"),
    )
    assert tool_releases.require_pinned_tool("demo", tmp_path) == discovery
    discovery.executable.unlink()
    with pytest.raises(
        tool_releases.ToolReleaseError, match="attested toolchain custody"
    ):
        tool_releases.require_pinned_tool("demo", tmp_path)


def test_pinned_tool_runner_preserves_guard_options_and_exact_entrypoint(
    tmp_path, monkeypatch
):
    discovery = _installed_demo(tmp_path, monkeypatch)
    seen = []

    def run(argv, **kwargs):
        seen.append((argv, kwargs))
        return "validated"

    assert (
        tool_releases.run_pinned_tool(
            "demo",
            ["validate", "guest.wasm"],
            run=run,
            repo_root=tmp_path,
            memory_guard_prefix="MOLT_BUILD",
            timeout=60,
        )
        == "validated"
    )
    assert seen == [
        (
            [str(discovery.executable), "validate", "guest.wasm"],
            {"memory_guard_prefix": "MOLT_BUILD", "timeout": 60},
        )
    ]


def test_pinned_tool_runner_rejects_replacement_after_discovery(tmp_path, monkeypatch):
    discovery = _installed_demo(tmp_path, monkeypatch)

    def replaced(*_args, **_kwargs):
        discovery.executable.write_bytes(b"changed after discovery")
        return discovery

    monkeypatch.setattr(tool_releases, "require_pinned_tool", replaced)
    with pytest.raises(
        tool_releases.ToolReleaseError, match="changed after attested discovery"
    ):
        tool_releases.run_pinned_tool(
            "demo",
            ["validate"],
            repo_root=tmp_path,
            run=lambda *_a, **_k: pytest.fail("must not run replacement"),
        )


def test_pinned_tool_runner_rejects_mutation_during_execution(tmp_path, monkeypatch):
    discovery = _installed_demo(tmp_path, monkeypatch)

    def run(*_args, **_kwargs):
        discovery.executable.write_bytes(b"changed during execution")
        return "not accepted"

    with pytest.raises(
        tool_releases.ToolReleaseError, match="execution identity failed"
    ):
        tool_releases.run_pinned_tool(
            "demo",
            ["validate"],
            run=run,
            repo_root=tmp_path,
        )


def test_cli_exports_only_attested_tool_directory(tmp_path: Path, monkeypatch) -> None:
    discovery = _installed_demo(tmp_path, monkeypatch)
    output = tmp_path / "github-path"
    output.write_text("existing-directory\n", encoding="utf-8")
    assert (
        tool_releases.main(
            [
                "discover",
                "demo",
                "--repo-root",
                str(tmp_path),
                "--github-path",
                str(output),
            ]
        )
        == 0
    )
    assert output.read_text(encoding="utf-8").splitlines() == [
        "existing-directory",
        str(discovery.executable.parent),
    ]
    discovery.executable.write_bytes(b"tampered")
    before = output.read_bytes()
    assert (
        tool_releases.main(
            [
                "discover",
                "demo",
                "--repo-root",
                str(tmp_path),
                "--github-path",
                str(output),
            ]
        )
        == 1
    )
    assert output.read_bytes() == before


class _ArchiveBody(io.BytesIO):
    status = 200

    def __init__(self, data, url, headers=None):
        super().__init__(data)
        self.url = url
        self.headers = {} if headers is None else headers
        self.read_sizes = []

    def geturl(self):
        return self.url

    def read(self, size=-1):
        assert size > 0, "archive transfer must use finite reads"
        self.read_sizes.append(size)
        return super().read(size)


def _archive_network(monkeypatch, body, *, before_open=None):
    calls = []

    class Opener:
        def open(self, request, timeout):
            calls.append(request.full_url)
            assert timeout == 180
            assert request.get_header("Authorization") is None
            if before_open:
                before_open()
            return body

    monkeypatch.setattr(
        tool_releases.urllib.request, "build_opener", lambda *_: Opener()
    )
    return calls


@pytest.mark.parametrize("archive_kind", ["zip", "tar.xz"])
def test_archive_provisioning_and_tool_install_share_one_verified_cache(
    tmp_path, monkeypatch, archive_kind
):
    release, original = _pinned_release(
        tmp_path, b"exact binary", archive_kind=archive_kind
    )
    asset = next(iter(release.assets.values()))
    body = _ArchiveBody(original.read_bytes(), asset.url)
    calls = _archive_network(monkeypatch, body)
    cache = tmp_path / "cache"
    result = tool_releases.provision_archive(
        url=asset.url, size=asset.size, sha256=asset.sha256, downloads=cache
    )
    assert result.read_bytes() == original.read_bytes()
    installed = tool_releases.provision_tool(
        release, tmp_path / "toolchains", downloads=cache
    )
    assert installed.executable.read_bytes() == b"exact binary"
    assert calls == [asset.url]
    assert all(n <= 1024 * 1024 for n in body.read_sizes)
    assert not any(child.is_dir() for child in cache.iterdir())


@pytest.mark.parametrize(
    "defect",
    [
        "short",
        "long",
        "digest",
        "length",
        "encoding",
        "status",
        "network",
        "publication",
    ],
)
def test_archive_failure_never_replaces_existing_generation(
    tmp_path, monkeypatch, defect
):
    expected = b"expected archive"
    data = {
        "short": expected[:-1],
        "long": expected + b"x" * 100000,
        "digest": b"X" * len(expected),
    }.get(defect, expected)
    url = "https://nodejs.org/dist/v1/archive.tar.xz"
    headers = (
        {"Content-Length": str(len(expected) + 1)}
        if defect == "length"
        else {"Content-Encoding": "gzip"}
        if defect == "encoding"
        else {}
    )
    body = _ArchiveBody(data, url, headers)
    if defect == "status":
        body.status = 206

    def fail_network():
        if defect == "network":
            raise TimeoutError("fixture transport interruption")

    _archive_network(monkeypatch, body, before_open=fail_network)
    if defect == "publication":

        def failed_publication(*_):
            raise OSError("independent publication interruption")

        monkeypatch.setattr(tool_releases, "durable_replace", failed_publication)
    cache = tmp_path / "cache"
    cache.mkdir()
    original = cache / "archive.tar.xz"
    original.write_bytes(b"previous generation")
    with pytest.raises((tool_releases.ToolReleaseError, OSError)):
        tool_releases.provision_archive(
            url=url, size=len(expected), sha256=_sha256(expected), downloads=cache
        )
    assert original.read_bytes() == b"previous generation"
    assert not any(child.is_dir() for child in cache.iterdir())
    if defect == "long":
        assert body.read_sizes == [len(expected) + 1]


def test_archive_refuses_to_overwrite_concurrent_cache_replacement(
    tmp_path, monkeypatch
):
    cache = tmp_path / "cache"
    cache.mkdir()
    path = cache / "archive.tar.xz"
    path.write_bytes(b"old generation")
    expected = b"expected archive"
    url = "https://nodejs.org/dist/v1/archive.tar.xz"

    def replace():
        new = tmp_path / "replacement"
        new.write_bytes(b"someone else's generation")
        os.replace(new, path)

    _archive_network(monkeypatch, _ArchiveBody(expected, url), before_open=replace)
    with pytest.raises(tool_releases.ToolReleaseError, match="changed"):
        tool_releases.provision_archive(
            url=url, size=len(expected), sha256=_sha256(expected), downloads=cache
        )
    assert path.read_bytes() == b"someone else's generation"


def test_archive_rejects_indirect_cache_leaf_before_network(tmp_path, monkeypatch):
    outside = tmp_path / "outside"
    outside.write_bytes(b"keep")
    cache = tmp_path / "cache"
    cache.mkdir()
    (cache / "archive.tar.xz").symlink_to(outside)
    monkeypatch.setattr(
        tool_releases.urllib.request,
        "build_opener",
        lambda *_: pytest.fail("indirect cache must fail before network"),
    )
    with pytest.raises(tool_releases.ToolReleaseError, match="indirect"):
        tool_releases.provision_archive(
            url="https://nodejs.org/dist/v1/archive.tar.xz",
            size=4,
            sha256=_sha256(b"keep"),
            downloads=cache,
        )
    assert outside.read_bytes() == b"keep"


@pytest.mark.parametrize(
    "url",
    [
        "http://nodejs.org/a",
        "https://user:password@nodejs.org/a",
        "https://nodejs.org:8443/a",
        "https://nodejs.org/a#hidden",
        "https://nodejs.org/a\n",
        "https://nodejs.org/%2e%2e",
        "https://nodejs.org/a?selector=other",
    ],
)
def test_archive_rejects_unadmitted_source_urls_without_network(
    tmp_path, monkeypatch, url
):
    monkeypatch.setattr(
        tool_releases.urllib.request,
        "build_opener",
        lambda *_: pytest.fail("invalid URL must fail before network"),
    )
    with pytest.raises((ValueError, tool_releases.ToolReleaseError)):
        tool_releases.provision_archive(
            url=url, size=1, sha256=_sha256(b"x"), downloads=tmp_path / "cache"
        )


def test_archive_redirects_admit_only_same_origin_and_exact_github_asset_host():
    start = "https://github.com/o/r/releases/download/v1/archive.zip"
    policy = tool_releases._ArchiveRedirects(start)
    request = tool_releases.urllib.request.Request(start)
    for target in (
        start + "?download=1",
        "https://release-assets.githubusercontent.com/asset?sig=provider-signature",
    ):
        assert (
            policy.redirect_request(request, None, 302, "Found", {}, target).full_url
            == target
        )
    for target in (
        "http://github.com/asset",
        "https://objects.githubusercontent.com/asset",
        "https://release-assets.githubusercontent.com.evil.invalid/asset",
        "https://user@release-assets.githubusercontent.com/asset",
        "https://release-assets.githubusercontent.com:444/asset",
        "https://127.0.0.1/asset",
        "file:///host/file",
    ):
        with pytest.raises(tool_releases.ToolReleaseError):
            policy.redirect_request(request, None, 302, "Found", {}, target)
    for start in (
        "https://nodejs.org/dist/v1/node.tar.xz",
        "https://deb.debian.org/pool/libc.deb",
    ):
        policy = tool_releases._ArchiveRedirects(start)
        with pytest.raises(tool_releases.ToolReleaseError):
            policy.admit("https://release-assets.githubusercontent.com/asset")


@pytest.mark.parametrize(
    "mutation", ["replace-before-open", "replace-after-pin", "overwrite-after-pin"]
)
@pytest.mark.parametrize("archive_kind", ["zip", "tar.xz"])
def test_tool_extraction_cannot_attest_an_archive_substitution(
    tmp_path, monkeypatch, mutation, archive_kind
):
    release, original = _pinned_release(
        tmp_path, b"expected tool executable", archive_kind=archive_kind
    )
    asset = next(iter(release.assets.values()))
    cache = tmp_path / "cache"
    cache.mkdir()
    path = cache / original.name
    path.write_bytes(original.read_bytes())
    forged = tmp_path / f"forged.{archive_kind}"
    _tool_fixture_archive(forged, asset.archive_member, b"unadmitted replacement tool")
    if mutation == "replace-before-open":
        actual_provision = tool_releases.provision_archive

        def replace_after_provision(**kwargs):
            admitted = actual_provision(**kwargs)
            os.replace(forged, path)
            return admitted

        monkeypatch.setattr(tool_releases, "provision_archive", replace_after_provision)
    else:
        real_identity = tool_releases.stable_regular_file_handle_identity
        # Corrupt-cache discovery is a separate read: mutate only extraction.
        count = 0

        def mutate_after_pin(opened, **kwargs):
            nonlocal count
            identity = real_identity(opened, **kwargs)
            if opened.path == path:
                count += 1
                if count == 2:
                    if mutation == "replace-after-pin":
                        os.replace(forged, path)
                    else:
                        path.write_bytes(forged.read_bytes())
            return identity

        monkeypatch.setattr(
            tool_releases, "stable_regular_file_handle_identity", mutate_after_pin
        )
    toolchain = tmp_path / "toolchains"
    with pytest.raises(
        (
            ValueError,
            OSError,
            zipfile.BadZipFile,
            tarfile.TarError,
            tool_releases.ToolReleaseError,
        )
    ):
        tool_releases.provision_tool(release, toolchain, downloads=cache)
    prefix = tool_releases.tool_prefix(toolchain, release)
    assert not tool_releases.tool_executable(prefix, release).exists()
    assert not (prefix / tool_releases.TOOL_ATTESTATION_FILENAME).exists()


def test_archive_lock_timeout_is_typed_but_programming_errors_propagate(
    tmp_path, monkeypatch
):
    def busy(_path, **kwargs):
        raise RuntimeError(kwargs["timeout_message"])

    monkeypatch.setattr(tool_releases, "_acquire_file_lock", busy)
    arguments = dict(
        url="https://nodejs.org/dist/v1/archive.zip",
        size=1,
        sha256=_sha256(b"x"),
        downloads=tmp_path,
    )
    with pytest.raises(
        tool_releases.ToolReleaseError, match="cache is busy"
    ) as refusal:
        tool_releases.provision_archive(**arguments)
    assert type(refusal.value.__cause__) is RuntimeError
    failure = RuntimeError("independent programming defect")

    def broken(*_, **__):
        raise failure

    monkeypatch.setattr(tool_releases, "_acquire_file_lock", broken)
    with pytest.raises(RuntimeError) as observed:
        tool_releases.provision_archive(**arguments)
    assert observed.value is failure


def test_pinned_discovery_leaves_indirect_download_cache_untouched(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    release, archive = _pinned_release(tmp_path, b"demo binary")
    original_archive = archive.read_bytes()
    root = tmp_path / "tools"
    cache = root / TOOLCHAINS_DIRNAME / tool_releases.DOWNLOADS_DIRNAME
    cache.mkdir(parents=True)
    (cache / archive.name).symlink_to(archive)
    monkeypatch.setattr(tool_releases, "tool_release", lambda _: release)
    monkeypatch.setattr(
        tool_releases,
        "provision_tool",
        lambda *_args, **_kwargs: pytest.fail("discovery must not provision"),
    )
    monkeypatch.setattr(
        tool_releases,
        "provision_archive",
        lambda *_args, **_kwargs: pytest.fail("discovery must not read download cache"),
    )
    assert tool_releases.discover_tool(release, root) is None
    assert tool_releases.discover_tool(release, root) is None
    assert (cache / archive.name).is_symlink()
    assert archive.read_bytes() == original_archive
    assert not tool_releases.tool_prefix(root, release).exists()


@pytest.mark.parametrize("source_kind", ["checkout", "bundle", "unrelated-source"])
def test_pinned_discovery_keeps_explicit_tool_state_across_source_and_cwd(
    tmp_path, monkeypatch, source_kind
):
    discovery = _installed_demo(tmp_path, monkeypatch)
    source = tmp_path / source_kind / "source"
    (source / "config").mkdir(parents=True)
    (source / "config/tool_releases.toml").write_bytes(
        (tmp_path / "config/tool_releases.toml").read_bytes()
    )
    if source_kind == "bundle":
        (source / "release-compiler-source.json").write_text(
            "layout marker only", encoding="utf-8"
        )
    guest = tmp_path / "unrelated guest"
    guest.mkdir()
    monkeypatch.chdir(guest)
    monkeypatch.setenv("MOLT_SOURCE_ROOT", str(source))
    monkeypatch.setattr(
        tool_releases, "provision_tool", lambda *a, **k: pytest.fail("read provisioned")
    )
    before = {
        str(p.relative_to(tmp_path)): p.read_bytes()
        for p in tmp_path.rglob("*")
        if p.is_file()
    }
    assert tool_releases.require_pinned_tool("demo") == discovery
    assert tool_releases.require_pinned_tool("demo", source) == discovery
    assert before == {
        str(p.relative_to(tmp_path)): p.read_bytes()
        for p in tmp_path.rglob("*")
        if p.is_file()
    }
    assert not (source / "target-root").exists()


def test_explicit_tool_root_miss_never_uses_default_or_ambient_tool(
    tmp_path, monkeypatch
):
    discovery = _installed_demo(tmp_path, monkeypatch)
    monkeypatch.setenv("MOLT_TARGET_ROOT", str(tmp_path / "absent selected root"))
    monkeypatch.setenv("PATH", str(discovery.executable.parent))
    assert tool_releases.discover_pinned_tool("demo", tmp_path) is None
    with pytest.raises(
        tool_releases.ToolReleaseError, match="attested toolchain custody"
    ):
        tool_releases.require_pinned_tool("demo", tmp_path)
    assert not (tmp_path / "absent selected root").exists()


def test_tool_runner_selects_child_environment_not_ambient_state(tmp_path, monkeypatch):
    discovery = _installed_demo(tmp_path, monkeypatch)
    child = {"MOLT_TARGET_ROOT": str(discovery.prefix.parent.parent)}
    monkeypatch.setenv("MOLT_TARGET_ROOT", str(tmp_path / "ambient wrong root"))
    calls = []
    assert (
        tool_releases.run_pinned_tool(
            "demo",
            ["validate"],
            repo_root=tmp_path,
            env=child,
            run=lambda argv, **kwargs: calls.append((argv, kwargs)) or "ok",
        )
        == "ok"
    )
    assert calls == [([str(discovery.executable), "validate"], {"env": child})]


def test_installed_tool_discovery_uses_home_default_without_creating_state(
    tmp_path, monkeypatch
):
    discovery = _installed_demo(tmp_path, monkeypatch)
    monkeypatch.delenv("MOLT_TARGET_ROOT")
    monkeypatch.setenv("MOLT_HOME", str(tmp_path))
    source = tmp_path / "bundle/source"
    (source / "config").mkdir(parents=True)
    (source / "config/tool_releases.toml").write_bytes(
        (tmp_path / "config/tool_releases.toml").read_bytes()
    )
    (source / "release-compiler-source.json").write_text(
        "layout marker only", encoding="utf-8"
    )
    assert tool_releases.require_pinned_tool("demo", source) == discovery
    assert not (tmp_path / "source/target-root").exists()


def test_tool_cli_provision_and_discover_share_selected_state(tmp_path, monkeypatch):
    discovery = _installed_demo(tmp_path, monkeypatch)
    monkeypatch.setattr(tool_releases, "compiler_source_root", lambda: tmp_path)
    assert tool_releases.main(["discover", "demo"]) == 0
    # This is a warm actual provisioner call, using the already-attested fixture.
    assert tool_releases.main(["provision", "demo"]) == 0
    assert tool_releases.require_pinned_tool("demo", tmp_path) == discovery


# Runtime tools: a package (npm) that a pinned native tool (Node) runs.


def test_repository_manifest_pins_npm_as_a_runtime_tool_on_the_pinned_node() -> None:
    releases = tool_releases.load_tool_releases(ROOT)
    npm = releases["npm"]
    assert (npm.runtime, npm.entrypoint) == ("node", "bin/npm-cli.js")
    assert releases["node"].runtime is None
    (asset,) = npm.assets.values()
    assert asset.key == tool_releases.NOARCH_ASSET_KEY
    assert (asset.archive_tree, asset.archive_member) == ("package", None)
    assert asset.url == tool_releases.npm_registry_tarball_url(npm.provenance)
    assert npm.provenance.url == f"https://registry.npmjs.org/npm/{npm.version}"
    assert tool_releases.host_asset(npm) is asset


def _npm_tarball(path: Path, files: dict[str, bytes], *, links: tuple[str, ...] = ()):
    with tarfile.open(path, "w:gz") as archive:
        for name, payload in files.items():
            entry = tarfile.TarInfo(name)
            entry.size = len(payload)
            entry.mode = 0o755 if name.endswith("-cli.js") else 0o644
            archive.addfile(entry, io.BytesIO(payload))
        for name in links:
            entry = tarfile.TarInfo(name)
            entry.type = tarfile.SYMTYPE
            entry.linkname = "/etc/passwd"
            archive.addfile(entry)


def _runtime_root(tmp_path: Path, npm_files=None, *, links=()) -> Path:
    """A root pinning a native `node` and an npm package that runs on it, with
    both archives already in the toolchain root's download cache."""
    root = tmp_path / "repo"
    downloads = tmp_path / "target-root" / TOOLCHAINS_DIRNAME / "downloads"
    downloads.mkdir(parents=True)
    node = downloads / "node-1.0.0.zip"
    node_member = "node-1.0.0/" + ("node.exe" if os.name == "nt" else "node")
    _zip_archive(node, node_member, b"node runtime")
    npm = downloads / "npm-1.2.3.tgz"
    files = {
        "package/package.json": b'{"name": "npm", "version": "1.2.3"}',
        "package/bin/npm-cli.js": b"#!/usr/bin/env node\nrequire('../lib/cli')\n",
        "package/lib/cli.js": b"module.exports = 1\n",
    }
    _npm_tarball(npm, files if npm_files is None else npm_files, links=links)
    (root / "config").mkdir(parents=True)
    host = tool_releases.host_asset_key()
    (root / "config" / "tool_releases.toml").write_text(
        "\n".join(
            [
                f"schema_version = {tool_releases.TOOL_RELEASES_SCHEMA_VERSION}",
                "[tools.node]",
                'version = "1.0.0"',
                'executable = "node"',
                "[tools.node.provenance]",
                'kind = "github-release"',
                'url = "https://api.github.com/repos/o/node/releases/tags/v1.0.0"',
                "release_id = 7",
                f"[tools.node.assets.{host}]",
                'url = "https://github.com/o/node/releases/download/v1.0.0/node-1.0.0.zip"',
                f"size = {node.stat().st_size}",
                f'sha256 = "{_sha256(node.read_bytes())}"',
                f'archive_member = "{node_member}"',
                "[tools.npm]",
                'version = "1.2.3"',
                'executable = "npm"',
                'runtime = "node"',
                'entrypoint = "bin/npm-cli.js"',
                "[tools.npm.provenance]",
                'kind = "npm-registry"',
                'url = "https://registry.npmjs.org/npm/1.2.3"',
                "[tools.npm.assets.any]",
                'url = "https://registry.npmjs.org/npm/-/npm-1.2.3.tgz"',
                f"size = {npm.stat().st_size}",
                f'sha256 = "{_sha256(npm.read_bytes())}"',
                'archive_tree = "package"',
            ]
        )
        + "\n",
        encoding="utf-8",
    )
    return root


def test_runtime_tool_manifest_rules(tmp_path: Path) -> None:
    root = _runtime_root(tmp_path)
    manifest = root / "config" / "tool_releases.toml"
    good = manifest.read_text(encoding="utf-8")
    assert tool_releases.load_tool_releases(root)["npm"].runtime == "node"
    for old, new, message in (
        ('entrypoint = "bin/npm-cli.js"\n', "", "both runtime and entrypoint"),
        ('entrypoint = "bin/npm-cli.js"', 'entrypoint = "../npm-cli.js"', "escapes"),
        ('runtime = "node"', 'runtime = "nodejs"', "must be a pinned native tool"),
        ('runtime = "node"', 'runtime = "npm"', "must be a pinned native tool"),
        ('archive_tree = "package"', 'archive_member = "package"', "archive_tree"),
        ("[tools.npm.assets.any]", "[tools.npm.assets.x86_64-linux]", "exactly one"),
        ("npm/-/npm-1.2.3.tgz", "npm/-/npm-1.2.4.tgz", "registry tarball"),
        ("registry.npmjs.org/npm/1.2.3", "example.com/npm/1.2.3", "npm registry"),
    ):
        manifest.write_text(good.replace(old, new), encoding="utf-8")
        with pytest.raises(tool_releases.ToolReleaseError, match=message):
            tool_releases.load_tool_releases(root)
    # A native tool may not claim the host-independent asset.
    manifest.write_text(
        good.replace(
            f"[tools.node.assets.{tool_releases.host_asset_key()}]",
            "[tools.node.assets.any]",
        ),
        encoding="utf-8",
    )
    with pytest.raises(tool_releases.ToolReleaseError, match="unknown host asset key"):
        tool_releases.load_tool_releases(root)


def test_runtime_tool_runs_its_attested_package_on_its_runtime_without_path(
    tmp_path, monkeypatch
) -> None:
    root = _runtime_root(tmp_path)
    toolchain_root = tmp_path / "target-root"
    monkeypatch.setenv("MOLT_TARGET_ROOT", str(toolchain_root))
    # An empty PATH proves no lookup: there is nothing on it to find.
    # Not provisioned yet: discovery never installs, and says how to.
    bare = {"PATH": "", "MOLT_TARGET_ROOT": str(toolchain_root)}
    with pytest.raises(tool_releases.ToolReleaseError, match="provision npm"):
        tool_releases.pinned_command("npm", root, environ=bare)

    command = tool_releases.pinned_command("npm", root, environ=bare, provision=True)
    package = toolchain_root / TOOLCHAINS_DIRNAME / "npm-1.2.3" / "package"
    assert command.argv == (
        str(command.runtime.executable),
        str(package / "bin" / "npm-cli.js"),
    )
    assert command.runtime.release.name == "node"
    assert (package / "lib" / "cli.js").read_bytes() == b"module.exports = 1\n"
    if os.name != "nt":
        assert os.access(package / "bin" / "npm-cli.js", os.X_OK)
    assert command.tool.tree_sha256 == tool_releases.tree_sha256(package)
    # Attested: discovery alone now finds both, still without PATH.
    again = tool_releases.pinned_command("npm", root, environ=bare)
    assert again == command

    # The package's children find the pinned runtime first on PATH, once.
    runtime_bin = str(command.runtime.executable.parent)
    environment = command.environment(
        {"PATH": os.pathsep.join(["/elsewhere", runtime_bin]), "KEEP": "1"}
    )
    assert environment["PATH"].split(os.pathsep) == [runtime_bin, "/elsewhere"]
    assert environment["KEEP"] == "1"

    # Any changed file of the package, not only the entrypoint, undoes the
    # attestation; provisioning restores the exact tree.
    (package / "lib" / "cli.js").write_bytes(b"tampered")
    release = tool_releases.tool_release("npm", root)
    assert tool_releases.discover_tool(release, toolchain_root) is None
    (package / "extra.js").write_bytes(b"")
    restored = tool_releases.pinned_command("npm", root, provision=True)
    assert restored.tool == command.tool
    assert not (package / "extra.js").exists()


@pytest.mark.parametrize(
    ("files", "links", "message"),
    [
        ({"package/lib/cli.js": b"x"}, (), "has no entrypoint"),
        (
            {"package/bin/npm-cli.js": b"x", "package/../evil.js": b"x"},
            (),
            "escapes",
        ),
        ({"package/bin/npm-cli.js": b"x"}, ("package/lib/link",), "not a regular file"),
        ({"other/bin/npm-cli.js": b"x"}, (), "no files under package/"),
    ],
)
def test_runtime_tool_package_admits_only_its_own_regular_files(
    tmp_path, monkeypatch, files, links, message
) -> None:
    root = _runtime_root(tmp_path, files, links=links)
    monkeypatch.setenv("MOLT_TARGET_ROOT", str(tmp_path / "target-root"))
    with pytest.raises(tool_releases.ToolReleaseError, match=message):
        tool_releases.pinned_command("npm", root, provision=True)
    assert not (tmp_path / "evil.js").exists()


def test_runner_starts_a_runtime_tool_on_its_attested_runtime(tmp_path, monkeypatch):
    root = _runtime_root(tmp_path)
    monkeypatch.setenv("MOLT_TARGET_ROOT", str(tmp_path / "target-root"))
    command = tool_releases.pinned_command("npm", root, provision=True)
    seen = []

    def run(argv, **kwargs):
        seen.append((argv, kwargs))
        return "ran"

    result = tool_releases.run_pinned_tool(
        "npm",
        ["ci"],
        run=run,
        repo_root=root,
        env={"PATH": "/usr/bin", "MOLT_TARGET_ROOT": str(tmp_path / "target-root")},
        timeout=5,
    )
    assert result == "ran"
    ((argv, kwargs),) = seen
    assert argv == [*command.argv, "ci"]
    assert kwargs["timeout"] == 5
    assert kwargs["env"]["PATH"].split(os.pathsep) == [
        str(command.runtime.executable.parent),
        "/usr/bin",
    ]


def test_cli_run_provisions_and_forwards_the_tool_arguments(monkeypatch) -> None:
    seen = []

    def fake(name, arguments, **kwargs):
        seen.append((name, list(arguments), kwargs["provision"]))
        return type("Completed", (), {"returncode": 3})()

    monkeypatch.setattr(tool_releases, "run_pinned_tool", fake)
    assert tool_releases.main(["run", "npm", "--", "ci", "--ignore-scripts"]) == 3
    assert seen == [("npm", ["ci", "--ignore-scripts"], True)]
    assert tool_releases.run_command("npm")[-3:] == ("run", "npm", "--")


def _provisioned_npm(tmp_path, monkeypatch):
    root = _runtime_root(tmp_path)
    toolchain_root = tmp_path / "target-root"
    monkeypatch.setenv("MOLT_TARGET_ROOT", str(toolchain_root))
    command = tool_releases.pinned_command("npm", root, provision=True)
    release = tool_releases.tool_release("npm", root)
    return root, toolchain_root, command, release


@pytest.mark.parametrize("change", ["rename", "add", "symlink", "exec-bit"])
def test_every_tree_component_undoes_the_attestation(
    tmp_path, monkeypatch, change
) -> None:
    root, toolchain_root, command, release = _provisioned_npm(tmp_path, monkeypatch)
    package = command.tool.prefix / tool_releases.PACKAGE_DIRNAME
    if change == "rename":
        (package / "lib" / "cli.js").rename(package / "lib" / "cli2.js")
    elif change == "add":
        (package / "lib" / "extra.js").write_bytes(b"")
    elif change == "symlink":
        (package / "lib" / "link.js").symlink_to(package / "lib" / "cli.js")
    else:
        if os.name == "nt":
            pytest.skip("Windows binds no executable bit")
        (package / "lib" / "cli.js").chmod(0o755)
    assert tool_releases.discover_tool(release, toolchain_root) is None
    assert (
        tool_releases.pinned_command("npm", root, provision=True).tool == command.tool
    )


def test_tree_extraction_refuses_hard_links_and_case_collisions(
    tmp_path, monkeypatch
) -> None:
    def tarball(path: Path, entries) -> None:
        with tarfile.open(path, "w:gz") as archive:
            for name, kind in entries:
                entry = tarfile.TarInfo(name)
                if kind == "link":
                    entry.type = tarfile.LNKTYPE
                    entry.linkname = "package/bin/npm-cli.js"
                    archive.addfile(entry)
                elif kind == "dir":
                    entry.type = tarfile.DIRTYPE
                    archive.addfile(entry)
                else:
                    entry.size = 1
                    archive.addfile(entry, io.BytesIO(b"x"))

    for entries, message in (
        ([("package/bin/npm-cli.js", "file"), ("package/lib/a.js", "link")], "regular"),
        (
            [
                ("package/bin/npm-cli.js", "file"),
                ("package/Lib/a.js", "file"),
                ("package/lib/b.js", "file"),
            ],
            "only in case",
        ),
        (
            [("package/bin/npm-cli.js", "file"), ("package/bin/npm-cli.js", "file")],
            "only in case|cannot extract",
        ),
        # A directory member that clashes with a file fails as a refusal too.
        (
            [("package/bin/npm-cli.js", "file"), ("package/bin/npm-cli.js", "dir")],
            "cannot extract",
        ),
        (
            [("package/bin/npm-cli.js", "file"), ("package/bin/npm-cli.js/x", "dir")],
            "cannot extract",
        ),
    ):
        case = tmp_path / f"case-{len(list(tmp_path.iterdir()))}"
        case.mkdir()
        root = _runtime_root(case)
        npm = case / "target-root" / TOOLCHAINS_DIRNAME / "downloads" / "npm-1.2.3.tgz"
        tarball(npm, entries)
        manifest = root / "config" / "tool_releases.toml"
        text = manifest.read_text(encoding="utf-8")
        old = text.split("[tools.npm.assets.any]", 1)[1]
        new = old.replace(
            old.split("size = ", 1)[1].split("\n", 1)[0], str(npm.stat().st_size), 1
        ).replace(
            old.split('sha256 = "', 1)[1].split('"', 1)[0], _sha256(npm.read_bytes()), 1
        )
        manifest.write_text(text.replace(old, new), encoding="utf-8")
        monkeypatch.setenv("MOLT_TARGET_ROOT", str(case / "target-root"))
        with pytest.raises(tool_releases.ToolReleaseError, match=message):
            tool_releases.pinned_command("npm", root, provision=True)


def test_provisioning_reclaims_staging_a_killed_provisioner_left(
    tmp_path, monkeypatch
) -> None:
    root = _runtime_root(tmp_path)
    toolchain_root = tmp_path / "target-root"
    monkeypatch.setenv("MOLT_TARGET_ROOT", str(toolchain_root))
    release = tool_releases.tool_release("npm", root)
    prefix = tool_releases.tool_prefix(toolchain_root, release)
    orphan = prefix / "molt-tool-killed" / "tree"
    orphan.mkdir(parents=True)
    (orphan / "half.js").write_bytes(b"")
    # A native tool stages its executable in its bin directory.
    node = tool_releases.tool_prefix(
        toolchain_root, tool_releases.tool_release("node", root)
    )
    native_orphan = node / "bin" / "molt-tool-killed"
    native_orphan.mkdir(parents=True)
    (native_orphan / "executable").write_bytes(b"")
    tool_releases.pinned_command("npm", root, provision=True)
    assert not (prefix / "molt-tool-killed").exists()
    assert not native_orphan.exists()


def test_an_os_error_while_provisioning_is_a_tool_release_error(tmp_path) -> None:
    """Provisioning I/O failures reach callers as ToolReleaseError (HF-456 v3
    review A3-6): here the toolchain root is a file, so no prefix can exist."""
    toolchain_root = tmp_path / "not-a-directory"
    toolchain_root.write_text("", encoding="utf-8")
    release = tool_releases.tool_release("uv", ROOT)
    with pytest.raises(tool_releases.ToolReleaseError, match="cannot provision uv"):
        tool_releases.provision_tool(release, toolchain_root)


def test_repository_manifest_pins_kache_with_its_engine_for_every_host() -> None:
    release = tool_releases.tool_release("kache", ROOT)
    assert release.companions == ("kache-engine",)
    assert set(release.assets) == {
        "x86_64-windows",
        "aarch64-windows",
        "x86_64-linux",
        "aarch64-linux",
        "x86_64-macos",
        "aarch64-macos",
    }
    for key, asset in release.assets.items():
        assert asset.url.startswith(
            "https://github.com/kunobi-ninja/kache/releases/download/"
            f"v{release.version}/"
        )
        windows = key.endswith("windows")
        assert asset.archive_member == ("kache.exe" if windows else "kache")
        assert asset.companion_member("kache-engine") == (
            "kache-engine.exe" if windows else "kache-engine"
        )


def test_manifest_refuses_companions_that_are_not_plain_sibling_names(
    tmp_path: Path,
) -> None:
    asset = {
        "url": "https://github.com/o/r/releases/download/v1.2.3/demo-1.2.3.zip",
        "size": 10,
        "sha256": "a" * 64,
        "archive_member": "demo-1.2.3/demo",
    }
    _write_manifest(tmp_path, asset, companions=("demo-engine",))
    release = tool_releases.load_tool_releases(tmp_path)["demo"]
    assert release.companions == ("demo-engine",)
    assert (
        release.assets[tool_releases.host_asset_key()].companion_member("demo-engine")
        == "demo-1.2.3/demo-engine"
    )
    for companions in (("demo",), ("../engine",), ("a", "a")):
        _write_manifest(tmp_path, asset, companions=companions)
        with pytest.raises(tool_releases.ToolReleaseError, match="companion"):
            tool_releases.load_tool_releases(tmp_path)


def test_companion_is_attested_and_its_tampering_voids_discovery(
    tmp_path: Path,
) -> None:
    downloads = tmp_path / "downloads"
    downloads.mkdir()
    archive = downloads / "demo-1.2.3.zip"
    suffix = ".exe" if os.name == "nt" else ""
    _zip_archive(
        archive,
        f"demo-1.2.3/demo{suffix}",
        b"main image",
        extra={f"demo-1.2.3/demo-engine{suffix}": b"engine image"},
    )
    data = archive.read_bytes()
    _write_manifest(
        tmp_path,
        {
            "url": f"https://github.com/o/r/releases/download/v1.2.3/{archive.name}",
            "size": len(data),
            "sha256": _sha256(data),
            "archive_member": f"demo-1.2.3/demo{suffix}",
        },
        companions=("demo-engine",),
    )
    release = tool_releases.load_tool_releases(tmp_path)["demo"]
    root = tmp_path / "tools"
    discovery = tool_releases.provision_tool(release, root, downloads=downloads)
    engine = discovery.executable.with_name(f"demo-engine{suffix}")
    assert engine.read_bytes() == b"engine image"
    attestation = json.loads(
        (discovery.prefix / tool_releases.TOOL_ATTESTATION_FILENAME).read_text(
            encoding="utf-8"
        )
    )
    assert attestation["companions"] == {engine.name: _sha256(b"engine image")}
    engine.write_bytes(b"substituted engine")
    assert tool_releases.discover_tool(release, root) is None
