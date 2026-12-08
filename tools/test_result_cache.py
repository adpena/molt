"""Content-keyed reuse of passing pytest files in presubmit.

A test file that passed under a key naming everything its outcome can depend on
is not run again by a presubmit that computes the same key
(docs/design/presubmit_test_strategy.md, "Test result cache"). The key covers
the environment authority, the cohort's pytest options, the Git blob ids of the
file's dependency closure in ``tools/test_dependency_graph`` and the compiler
surface. Only whole-file passes are recorded; postsubmit never reads the cache
and is its independent oracle.

Prior art: Bazel's test result cache, Buck2 ``--skip-cached-tests``, Go's test
cache, pytest-testmon.
"""

from __future__ import annotations

import hashlib
import json
from collections.abc import Iterable, Mapping, Sequence
from dataclasses import dataclass, field
from pathlib import Path
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from tools.molt_dev_policy import LandingBackendCargoProfile
    from tools.test_dependency_graph import DependencyGraph

SCHEMA = "molt.test-result-cache.v1"

# The compiler surface: every input a test that builds or runs Molt can read
# through a child process. A change here reruns every cached file.
COMPILER_SURFACE_PREFIXES = ("src/", "runtime/", "vendor/rust/", "config/")
COMPILER_SURFACE_FILES = frozenset(
    {
        "Cargo.lock",
        "Cargo.toml",
        "rust-toolchain.toml",
        ".python-version",
        "uv.lock",
        "packaging/bootstrap.py",  # Embedded into the native launcher.
    }
)


def compiler_surface_digest(blobs: Mapping[str, str]) -> str:
    digest = hashlib.sha256(SCHEMA.encode())
    for path in sorted(blobs):
        if path.startswith(COMPILER_SURFACE_PREFIXES) or path in COMPILER_SURFACE_FILES:
            digest.update(f"{path}\0{blobs[path]}\n".encode())
    return digest.hexdigest()


def environment_key() -> str:
    """Bind a test result to the host environment and interpreter."""
    from tools.test_environment_identity import environment_identity

    return environment_identity(cwd="<checkout>")


def file_key(
    graph: DependencyGraph,
    test: str,
    *,
    options: Sequence[str],
    surface: str,
    environment: str,
    backend_cargo_profile: LandingBackendCargoProfile | None = None,
) -> str:
    blobs = graph.tree.blobs
    digest = hashlib.sha256()
    digest.update(
        json.dumps(
            {
                "schema": SCHEMA,
                "test": test,
                "options": list(options),
                "surface": surface,
                "environment": environment,
                "backend_cargo_profile": backend_cargo_profile,
            },
            sort_keys=True,
        ).encode()
    )
    for path in sorted(graph.dependencies(test) | {test}):
        digest.update(f"{path}\0{blobs.get(path, '-')}\n".encode())
    return digest.hexdigest()


def cache_directory() -> Path:
    from tools.test_dependency_graph import default_cache_path

    return default_cache_path().parent / SCHEMA


def _record_path(directory: Path, key: str) -> Path:
    return directory / key[:2] / f"{key}.json"


def recorded_pass(key: str, *, directory: Path | None = None) -> dict | None:
    path = _record_path(directory or cache_directory(), key)
    try:
        record = json.loads(path.read_bytes())
    except (OSError, ValueError):
        return None
    if not isinstance(record, dict) or record.get("schema") != SCHEMA:
        return None
    if record.get("key") != key:
        return None
    return record


def record_pass(
    key: str,
    test: str,
    nodes: Iterable[str],
    seconds: float,
    *,
    directory: Path | None = None,
) -> None:
    from molt.file_publication import atomic_write_bytes

    path = _record_path(directory or cache_directory(), key)
    path.parent.mkdir(parents=True, exist_ok=True)
    atomic_write_bytes(
        path,
        json.dumps(
            {
                "schema": SCHEMA,
                "key": key,
                "test": test,
                "nodes": sorted(nodes),
                "seconds": round(seconds, 3),
            },
            sort_keys=True,
        ).encode(),
    )


@dataclass
class PresubmitResultCache:
    """One presubmit's keys: which graph files it may skip and which it records."""

    graph: DependencyGraph
    # Files the landing changed or a red main failed: always run.
    always_run: frozenset[str]
    directory: Path | None = None
    surface: str = ""
    environment: str = ""
    keys: dict[tuple[str, tuple[str, ...]], str] = field(default_factory=dict)
    reused: dict[str, str] = field(default_factory=dict)
    backend_cargo_profile: LandingBackendCargoProfile | None = None

    def __post_init__(self) -> None:
        self.surface = compiler_surface_digest(self.graph.tree.blobs)
        self.environment = environment_key()

    def key(self, test: str, options: Sequence[str]) -> str | None:
        if "::" in test or test in self.always_run or test not in self.graph.inputs:
            return None
        slot = (test, tuple(options))
        if slot not in self.keys:
            self.keys[slot] = file_key(
                self.graph,
                test,
                options=options,
                surface=self.surface,
                environment=self.environment,
                backend_cargo_profile=self.backend_cargo_profile,
            )
        return self.keys[slot]

    def reusable(self, test: str, options: Sequence[str]) -> bool:
        key = self.key(test, options)
        if key is None or recorded_pass(key, directory=self.directory) is None:
            return False
        self.reused[test] = key
        return True

    def key_file(self, tests: Iterable[str], options: Sequence[str]) -> Path | None:
        """A content-addressed file naming each runnable test's key, for the plugin."""
        keys = {
            test: key for test in tests if (key := self.key(test, options)) is not None
        }
        if not keys:
            return None
        from molt.file_publication import atomic_write_bytes

        payload = json.dumps(keys, sort_keys=True).encode()
        directory = (self.directory or cache_directory()) / "keys"
        path = directory / f"{hashlib.sha256(payload).hexdigest()}.json"
        if not path.exists():
            directory.mkdir(parents=True, exist_ok=True)
            atomic_write_bytes(path, payload)
        return path
