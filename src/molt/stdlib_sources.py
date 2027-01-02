"""One revision-addressed copy of the pinned CPython sources.

A build reads `Lib` and the C sources. The reference and test-input files have
their own directories, and no function here gives a build their place.
"""

from __future__ import annotations

import hashlib
from collections.abc import Iterator, Mapping
from pathlib import Path
from typing import TYPE_CHECKING, NamedTuple

from molt import input_report

if TYPE_CHECKING:
    from molt._stdlib_members_generated import Member, ReleaseIndex, SourcePin
    from molt._stdlib_reference_pins_generated import ReferencePin, ReferenceUse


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
    input_report.report_probe(lib)
    if not lib.is_dir() or lib.resolve(strict=True) != lib:
        raise RuntimeError(
            f"missing pinned CPython {release} sources at {lib}. "
            f"Run molt setup --install-stdlib-sources {release}"
        )
    return lib


class _SourceTree(NamedTuple):
    """Pinned files that become visible together or not at all."""

    root: Path
    upstream: str
    files: Mapping[str, Member | SourcePin | ReferencePin]
    # Set for a tree that no build reads.
    use: ReferenceUse | None = None


def _pins_digest(files: Mapping[str, SourcePin | ReferencePin]) -> str:
    pins = "".join(f"{path} {pin.git_object}\n" for path, pin in sorted(files.items()))
    return hashlib.sha256(pins.encode("ascii")).hexdigest()


def pinned_c_digest(index: ReleaseIndex) -> str:
    """The identity of the C text that Molt admits from one release."""
    return _pins_digest(index.c_sources)


def _pinned_name(prefix: str, files: Mapping[str, SourcePin | ReferencePin]) -> str:
    # The admitted files change without a new revision, so their pins name
    # the directory.
    return f"{prefix}-{_pins_digest(files)[:16]}"


def _c_tree(checkout: Path, index: ReleaseIndex) -> _SourceTree:
    name = _pinned_name("c", index.c_sources)
    return _SourceTree(_directory(checkout, index) / name, "", index.c_sources)


def _reference_trees(checkout: Path, index: ReleaseIndex) -> tuple[_SourceTree, ...]:
    """One directory for each use, apart from every root a build admits."""
    from molt._stdlib_reference_pins_generated import REFERENCE_PINS, ReferenceUse

    pins = REFERENCE_PINS.get(index.release, {})
    trees = []
    for use in ReferenceUse:
        files = {path: pin for path, pin in pins.items() if pin.use is use}
        if files:
            name = _pinned_name(use.value.replace("_", "-"), files)
            trees.append(
                _SourceTree(_directory(checkout, index) / name, "", files, use)
            )
    return tuple(trees)


def _installed(tree: _SourceTree) -> bool:
    """Absent, or a real directory. Anything else at the root is refused."""
    root = tree.root
    if not root.is_symlink() and not root.exists():
        return False
    if not root.is_dir() or root.resolve(strict=True) != root:
        raise ValueError(
            f"invalid pinned CPython source root at {root}: it is not a real "
            "directory. Remove it by hand; install does not replace it"
        )
    return True


def upstream_c_sources(checkout: Path, release: str) -> Path:
    """The root of the pinned `Include` and `Modules` files."""
    root = _c_tree(checkout, source_index(release)).root
    input_report.report_probe(root)
    if not root.is_dir() or root.resolve(strict=True) != root:
        raise RuntimeError(
            f"missing pinned CPython {release} C sources at {root}. "
            f"Run molt setup --install-stdlib-sources {release}"
        )
    return root


def verified_c_sources(checkout: Path, release: str) -> Path:
    """The same root, after a check of every file against its pin."""
    root = upstream_c_sources(checkout, release)
    try:
        for _ in _verified_files(_c_tree(checkout, source_index(release)), root):
            pass
    except (OSError, ValueError) as error:
        raise RuntimeError(
            f"{error}. The build compiles only the pinned text. Run "
            f"molt setup --install-stdlib-sources {release}"
        ) from error
    return root


def git_blob_id(data: bytes) -> str:
    payload = hashlib.sha1(f"blob {len(data)}\0".encode("ascii"), usedforsecurity=False)
    payload.update(data)
    return payload.hexdigest()


def verify_member(
    path: str, pin: Member | SourcePin | ReferencePin, data: bytes
) -> None:
    observed = git_blob_id(data)
    sha256 = hashlib.sha256(data).hexdigest()
    if observed != pin.git_object or sha256 != pin.sha256:
        raise ValueError(
            f"pinned source changed for {path}: "
            f"expected Git blob {pin.git_object}, SHA-256 {pin.sha256}, "
            f"got {observed}, {sha256}"
        )


def _verified_files(tree: _SourceTree, root: Path) -> Iterator[Path]:
    for relative, pin in tree.files.items():
        path = root / relative
        if path.resolve(strict=True) != path or not path.is_file():
            raise ValueError(f"invalid pinned CPython source at {path}")
        verify_member(f"{tree.upstream}{relative}", pin, path.read_bytes())
        yield path


def _lib_tree(index: ReleaseIndex, lib: Path) -> _SourceTree:
    members = {member.relative: member for member in index.upstream.values()}
    return _SourceTree(lib, "Lib/", members)


def verified_stdlib_sources(index: ReleaseIndex, lib: Path) -> Iterator[Path]:
    return _verified_files(_lib_tree(index, lib), lib)


def _source_trees(checkout: Path, index: ReleaseIndex) -> tuple[_SourceTree, ...]:
    lib = _lib_tree(index, _directory(checkout, index) / "Lib")
    return (lib, _c_tree(checkout, index)) if index.c_sources else (lib,)


def verify_stdlib(checkout: Path, release: str) -> str:
    """Verify what a build reads, and each reference tree that is installed.

    A build needs `Lib` and the C sources, so their absence fails. No build
    reads a reference tree, so its absence is reported and does not fail.
    """
    index = source_index(release)
    upstream_lib(checkout, release)
    if index.c_sources:
        upstream_c_sources(checkout, release)
    counts = []
    for tree in (*_source_trees(checkout, index), *_reference_trees(checkout, index)):
        if tree.use is not None and not _installed(tree):
            counts.append(f"{tree.use.value} files not installed")
            continue
        counts.append(
            f"{sum(1 for _ in _verified_files(tree, tree.root))} files in {tree.root}"
        )
    return f"CPython {release} at {index.revision}, {', '.join(counts)}"


def install_stdlib(checkout: Path, release: str) -> str:
    """The explicit setup action is the sole network boundary."""
    index = source_index(release)
    store = _directory(checkout, index)
    store.mkdir(parents=True, exist_ok=True)
    if store.resolve(strict=True) != store:
        raise ValueError(f"unsafe CPython source store at {store}")
    for tree in (*_source_trees(checkout, index), *_reference_trees(checkout, index)):
        if not _installed(tree):
            _install_tree(tree, index.revision)
    return verify_stdlib(checkout, release)


def _install_tree(tree: _SourceTree, revision: str) -> None:
    import http.client
    import tempfile
    import time
    from concurrent.futures import ThreadPoolExecutor
    from urllib.parse import quote

    deadline = time.monotonic() + 600
    with tempfile.TemporaryDirectory(dir=tree.root.parent, prefix=".sources-") as made:
        staged = Path(made) / tree.root.name

        def fetch(
            item: tuple[str, Member | SourcePin | ReferencePin],
        ) -> str | None:
            relative, pin = item
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError(f"source install timed out at {relative}")
            path = f"/python/cpython/{revision}/{tree.upstream}{quote(relative)}"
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
                verify_member(f"{tree.upstream}{relative}", pin, data)
            except ValueError as exc:
                return str(exc)
            target = staged / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            with target.open("xb") as output:
                output.write(data)
            return None

        pool = ThreadPoolExecutor(max_workers=8)
        try:
            failures = [
                error
                for error in pool.map(fetch, tree.files.items(), timeout=600)
                if error
            ]
            if failures:
                raise ValueError("\n".join(failures))
        finally:
            pool.shutdown(wait=True, cancel_futures=True)
        # Refuse a partial or damaged write before publishing a root. A
        # concurrent setup can only win by publishing these same files.
        for _ in _verified_files(tree, staged):
            pass
        try:
            staged.rename(tree.root)
        except OSError:
            if not tree.root.is_dir():
                raise
