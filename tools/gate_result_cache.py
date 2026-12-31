"""Reuse of passed gates by key (docs/design/presubmit_test_strategy.md, "Gate keys").

A gate's key names everything its verdict can depend on: its argv, the
environment facts it declares (toolchains, Cargo access, backend profile,
mode), the fingerprints of those toolchains, the interpreter, the host class and the Git object
ids of its declared inputs. A pytest gate declares its test files' closure in
``tools/test_dependency_graph`` plus the compiler surface; every other gate,
and a pytest target the graph does not know, takes the commit's root tree.
Ordinary reuse stores only passes. The separate base comparison slot holds
one closed observation, including a failure, and cannot supply a pass to
the ordinary cache. Each record carries its stdout and JUnit, so a
lookup is one open. The finder is untrusted: a record is accepted only when its
stored key equals the key recomputed from the current commit.

Prior art: Bazel's action cache, Buck2 ``--skip-cached-tests``, Go's test cache.
"""

from __future__ import annotations

from dataclasses import dataclass
import hashlib
import json
import shutil
import sys
from collections.abc import Mapping, Sequence
from pathlib import Path
from typing import TYPE_CHECKING, Any

if TYPE_CHECKING:
    from tools.test_dependency_graph import DependencyGraph

SCHEMA = "molt.gate-result.v1"

# Inputs every pytest gate can read through a compiler child process.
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


# What one changed-crate Cargo cell can read: the compiler surface, Cargo's
# configuration and the fixtures tests open. Keyed by Git tree id, never by
# the commit or root tree, so a commit outside it keeps every cell key.
CARGO_CELL_SURFACE = (
    *(prefix.rstrip("/") for prefix in COMPILER_SURFACE_PREFIXES),
    *sorted(COMPILER_SURFACE_FILES),
    ".cargo",
    "tests/fixtures",
    "tests/tools/fixtures",
    "wasm/wasm_abi_generated.json",  # Embedded by wasm_cdylib_exports.
)


def surface_inputs(ls_tree: str, surface: Sequence[str]) -> list[tuple[str, str]]:
    """(path, object id) of each declared Cargo input, read from
    ``git ls-tree -z TREE -- INPUTS``; an absent entry is ``-``."""
    ids = {}
    for line in ls_tree.removesuffix("\0").split("\0") if ls_tree else ():
        meta, _, path = line.partition("\t")
        ids[path] = meta.split()[2]
    return [(path, ids.get(path, "-")) for path in surface]


def declared_inputs(
    graph: DependencyGraph | None, targets: Sequence[str], root_tree: str
) -> list[tuple[str, str]]:
    """(path, object id) pairs a gate's verdict reads, or the root tree."""
    if graph is None or not targets:
        return [("", root_tree)]
    files = {target.partition("::")[0] for target in targets}
    if not files <= graph.inputs.keys():
        return [("", root_tree)]
    files.update(graph.dependencies(*files))
    blobs = graph.tree.blobs
    files |= {
        path
        for path in blobs
        if path.startswith(COMPILER_SURFACE_PREFIXES) or path in COMPILER_SURFACE_FILES
    }
    return sorted((path, blobs.get(path, "-")) for path in files)


def cargo_inputs(environment: Mapping[str, str]) -> dict[str, str]:
    """Cargo selectors shared by the compiled product and test result keys."""
    return {
        name: value
        for name, value in environment.items()
        if name
        in (
            "RUSTFLAGS",
            "CARGO_ENCODED_RUSTFLAGS",
            "RUSTC",
            "RUSTDOCFLAGS",
            "RUST_TEST_THREADS",
            "CARGO_BUILD_TARGET",
            "CARGO_BUILD_RUSTFLAGS",
            "RUSTC_WRAPPER",
            "RUSTC_WORKSPACE_WRAPPER",
        )
        or name.startswith(("CARGO_PROFILE_", "CARGO_TARGET_"))
        and name != "CARGO_TARGET_DIR"
    }


def environment_key() -> list[str]:
    """The interpreter a verdict ran under: its environment and its build.

    ``sys.prefix`` is the environment root, and a managed root's name carries
    its lock digest (``molt.uv_environment.environment_root``). The entry
    spelling is not identity: the landing worker starts ``bin/python3`` and
    the gate executor ``bin/python`` of the same root. The process
    environment holds per-run values (a farm run's unit and temporary
    paths), so it is not part of the key."""
    return [sys.prefix, sys.version, sys.platform]


def gate_key(facts: Mapping[str, Any], inputs: Sequence[tuple[str, str]]) -> str:
    digest = hashlib.sha256(
        json.dumps(
            {"schema": SCHEMA, "environment": environment_key(), **facts},
            sort_keys=True,
        ).encode()
    )
    for path, oid in inputs:
        # A test may name a path that is not valid Unicode, and the graph makes
        # that literal an input, so the key encodes every string it can hold.
        digest.update(f"{path}\0{oid}\n".encode("utf-8", "surrogatepass"))
    return digest.hexdigest()


def cache_directory(common_dir: Path) -> Path:
    """One repository's records, beside its consumer receipts; every worktree
    of the repository shares them, and a fixture repository has its own."""
    return common_dir / "molt" / "gate-results"


def _record_path(key: str, directory: Path) -> Path:
    return directory / key[:2] / f"{key}.json"


def recorded_pass(key: str, directory: Path) -> dict | None:
    """The pass recorded under ``key``, checked against ``key`` itself."""
    return _read(_record_path(key, directory), key)


def _read(path: Path, key: str) -> dict | None:
    try:
        record = json.loads(path.read_bytes())
    except (OSError, ValueError):
        return None
    if not isinstance(record, dict) or record.get("schema") != SCHEMA:
        return None
    if record.get("key") != key:
        return None
    logs = [path.with_suffix(f".{name}") for name in record.get("logs", ())]
    if not all(log.is_file() for log in logs):
        return None
    return {**record, "path": str(path)}


def restore_logs(record: dict, targets: Mapping[str, Path]) -> None:
    path = Path(record["path"])
    for name, target in targets.items():
        if name in record.get("logs", ()):
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(path.with_suffix(f".{name}"), target)


def record_pass(
    key: str,
    gate: str,
    seconds: float,
    source: Mapping[str, str],
    logs: Mapping[str, Path],
    directory: Path,
    result: Mapping[str, Any] | None = None,
) -> None:
    """Store one pass: its logs first, the record last. ``result`` holds
    what a reuse reports in place of the run (a cell's test counts)."""
    _store(_record_path(key, directory), key, gate, seconds, source, logs, result)


def _store(
    path: Path,
    key: str,
    gate: str,
    seconds: float,
    source: Mapping[str, str],
    logs: Mapping[str, Path],
    result: Mapping[str, Any] | None,
    *,
    replacing: bool = False,
) -> None:
    from molt.file_publication import atomic_write_bytes

    path.parent.mkdir(parents=True, exist_ok=True)
    kept = []
    checksums = {}
    for name, log in logs.items():
        if log.is_file():
            data = log.read_bytes()
            if replacing:
                checksums[name] = hashlib.sha256(data).hexdigest()
            atomic_write_bytes(path.with_suffix(f".{name}"), data)
            kept.append(name)
    atomic_write_bytes(
        path,
        json.dumps(
            {
                "schema": SCHEMA,
                "key": key,
                "gate": gate,
                "seconds": round(seconds, 3),
                "source": dict(source),
                "logs": kept,
                **({"checksums": checksums} if replacing else {}),
                **({"result": dict(result)} if result is not None else {}),
            },
            sort_keys=True,
        ).encode(),
    )


@dataclass(frozen=True, slots=True)
class BaseObservation:
    """One replaceable observation per execution slot. Never a pass lookup."""

    path: Path
    key: str

    @classmethod
    def bind(
        cls,
        directory: Path,
        *,
        base: str,
        controller: str,
        cell: str,
        gate: Mapping[str, object],
        toolchains: Mapping[str, object],
        inventory: str | None,
        part: tuple[Sequence[str], Sequence[str]] | None,
    ) -> BaseObservation:
        """``part`` holds the nodes a partial replay ran and the ones it
        reports as not run, ``None`` for the whole gate. A part answers for no
        other selection."""
        slot = gate_key({"gate": gate, "cell": cell}, ())
        key = gate_key(
            {
                "base": base,
                "controller": controller,
                "slot": slot,
                "toolchains": toolchains,
                "inventory": inventory,
                "part": None if part is None else [list(nodes) for nodes in part],
            },
            (),
        )
        return cls(_record_path(slot, directory / "base"), key)

    def read(self) -> dict | None:
        record = _read(self.path, self.key)
        if record is None:
            return None
        # An interrupted replacement may have overwritten only some logs.
        try:
            for name in record["logs"]:
                data = self.path.with_suffix(f".{name}").read_bytes()
                if hashlib.sha256(data).hexdigest() != record["checksums"][name]:
                    return None
        except (OSError, KeyError, TypeError):
            return None
        return record

    def store(
        self, source: Mapping[str, str], logs: Mapping[str, Path], unit: dict
    ) -> None:
        _store(
            self.path,
            self.key,
            str(unit["gate"]["command"]),
            0,
            source,
            logs,
            unit,
            replacing=True,
        )
