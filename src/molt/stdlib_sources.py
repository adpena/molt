"""One revision-addressed CPython Lib for discovery and source audits."""

from __future__ import annotations

import hashlib
from collections.abc import Iterator
from pathlib import Path
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from molt._stdlib_members_generated import Member, ReleaseIndex


def source_index(release: str) -> ReleaseIndex:
    from molt._stdlib_members_generated import STDLIB_INDEX

    index = STDLIB_INDEX.get(release.rpartition(".")[0])
    if index is None or index.release != release:
        supported = ", ".join(row.release for row in STDLIB_INDEX.values())
        raise ValueError(
            f"expected an exact CPython source release ({supported}), got {release!r}"
        )
    return index


def _directory(checkout: Path, index: ReleaseIndex) -> Path:
    from molt.dx import repository_toolchain_root

    store = repository_toolchain_root(checkout, require_exists=False).resolve()
    return store / "cpython-stdlib" / index.revision


def upstream_lib(checkout: Path, release: str) -> Path:
    """Discovery checks selected hashes at capture. Do no whole-tree work here."""
    index = source_index(release)
    lib = _directory(checkout, index) / "Lib"
    if not lib.is_dir() or lib.resolve(strict=True) != lib:
        raise RuntimeError(
            f"missing pinned CPython {release} sources at {lib}. "
            f"Run molt setup --install-stdlib-sources {release}"
        )
    return lib


def git_blob_id(data: bytes) -> str:
    payload = hashlib.sha1(f"blob {len(data)}\0".encode("ascii"), usedforsecurity=False)
    payload.update(data)
    return payload.hexdigest()


def verify_member(member: Member, data: bytes) -> None:
    observed = git_blob_id(data)
    sha256 = hashlib.sha256(data).hexdigest()
    if observed != member.git_object or sha256 != member.sha256:
        raise ValueError(
            f"pinned source changed for Lib/{member.relative}: "
            f"expected Git blob {member.git_object}, SHA-256 {member.sha256}, "
            f"got {observed}, {sha256}"
        )


def verified_stdlib_sources(index: ReleaseIndex, lib: Path) -> Iterator[Path]:
    for member in index.upstream.values():
        path = lib / member.relative
        if path.resolve(strict=True) != path or not path.is_file():
            raise ValueError(f"invalid pinned CPython source at {path}")
        verify_member(member, path.read_bytes())
        yield path


def verify_stdlib(checkout: Path, release: str) -> str:
    index = source_index(release)
    lib = upstream_lib(checkout, release)
    count = sum(1 for _ in verified_stdlib_sources(index, lib))
    return f"CPython {release} at {index.revision}, {count} upstream Lib files in {lib}"


def install_stdlib(checkout: Path, release: str) -> str:
    """The explicit setup action is the sole network boundary."""
    import http.client
    import tempfile
    import time
    from concurrent.futures import ThreadPoolExecutor
    from urllib.parse import quote

    index = source_index(release)
    destination = _directory(checkout, index)
    if destination.exists():
        return verify_stdlib(checkout, release)
    store = destination.parent
    store.mkdir(parents=True, exist_ok=True)
    if store.resolve(strict=True) != store:
        raise ValueError(f"unsafe CPython source store at {store}")
    deadline = time.monotonic() + 600
    with tempfile.TemporaryDirectory(dir=store, prefix=".stdlib-") as temporary:
        staged = Path(temporary) / index.revision
        lib = staged / "Lib"

        def fetch(member: Member) -> str | None:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError(f"source install timed out at {member.relative}")
            path = f"/python/cpython/{index.revision}/Lib/{quote(member.relative)}"
            # Fixed upstream, no redirects. Bound error bodies and source bytes.
            connection = http.client.HTTPSConnection(
                "raw.githubusercontent.com", timeout=min(remaining, 30)
            )
            try:
                connection.request("GET", path)
                with connection.getresponse() as response:
                    if response.status != 200:
                        raise OSError(f"CPython {path}: HTTP {response.status}")
                    data = response.read(8 * 1024 * 1024 + 1)
            finally:
                connection.close()
            try:
                verify_member(member, data)
            except ValueError as exc:
                return str(exc)
            target = lib / member.relative
            target.parent.mkdir(parents=True, exist_ok=True)
            with target.open("xb") as output:
                output.write(data)
            return None

        pool = ThreadPoolExecutor(max_workers=8)
        try:
            failures = [
                error
                for error in pool.map(fetch, index.upstream.values(), timeout=600)
                if error
            ]
            if failures:
                raise ValueError("\n".join(failures))
        finally:
            pool.shutdown(wait=True, cancel_futures=True)
        # Refuse a partial or damaged write before publishing a root. A
        # concurrent setup can only win by publishing this same revision.
        for _ in verified_stdlib_sources(index, lib):
            pass
        try:
            staged.rename(destination)
        except OSError:
            if not destination.is_dir():
                raise
    return verify_stdlib(checkout, release)
