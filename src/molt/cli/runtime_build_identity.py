"""Runtime input capture and family resolution; wire validation is pure."""

from __future__ import annotations

from molt.cli.wasm_link_args import wasm_undefined_allowlist_path

import hashlib
import os
import re
import stat as stat_module
import threading
from concurrent.futures import FIRST_COMPLETED, Future, ThreadPoolExecutor, wait
from dataclasses import dataclass, field
from pathlib import Path, PurePosixPath, PureWindowsPath
from time import time_ns
from typing import Callable, Mapping, Sequence, TypeVar, assert_never, cast

from molt import input_report as _input_report
from molt.cli.runtime_artifact_selection import RuntimeArtifactSelection
from molt.cli.runtime_source_closure import (
    runtime_source_paths,
    wasm_cpython_abi_source_paths,
)
from molt.cli.runtime_cargo_plan import RuntimeCargoPlan, resolve_runtime_cargo_plan
from molt.cli.runtime_identity_schema import (
    STDLIB_C_BUILD_SCRIPT_SCHEMA,
    RuntimeBuildIdentity,
    RuntimeBuildMemberPlan,
    RuntimePublicationAction,
    RuntimePublicationTransform,
    RuntimeToolchainContentManifest,
    runtime_publication_executor_paths,
    _FAMILY_SCHEMA,
    _digest,
    _freeze_json,
)
from molt.source_admission import admitted_source_files, source_directories
from molt import host_capacity
from molt.rust_toolchain import (
    RustLiteralRemapSource,
    RustLogicalRemapSource,
    RustPathRemap,
    rust_flag_spans,
)
from molt.file_publication import metadata_is_link_like
from molt.toolchain_identity import (
    StableRegularFileIdentity,
    StableRegularFileChangedError,
    StableRegularFileError,
    StableRegularFileHandle,
    StableRegularFileObservation,
    open_stable_regular_file,
    probe_executable,
    resolve_executable,
    _regular_file_identity,
)
from molt.wasi_sdk_identity import WASI_C_ABI_PLAN_ENV, wasi_c_abi_projection

_TREE_HASH_BUFFER_BYTES = 1024 * 1024
_TREE_HASH_BYTES_PER_WORKER = 2 * 1024 * 1024
_TREE_HASH_MEMORY_HEADROOM_BYTES = 256 * 1024 * 1024
_TREE_HASH_MAX_WORKERS = 32
_TREE_HASH_BATCH_SIZE = 32
_TREE_HASH_LOCAL = threading.local()


@dataclass(frozen=True)
class _TreeInputCandidate:
    label: str
    path: Path


@dataclass(frozen=True)
class _TreeInputFile(_TreeInputCandidate):
    opened: StableRegularFileHandle


def _tree_hash_worker_count(file_count: int) -> int:
    if file_count <= 0:
        return 1
    resource_ceiling = host_capacity.worker_count(
        bytes_per_worker=_TREE_HASH_BYTES_PER_WORKER,
        headroom_bytes=_TREE_HASH_MEMORY_HEADROOM_BYTES,
    )
    return max(1, min(file_count, _TREE_HASH_MAX_WORKERS, resource_ceiling))


def _tree_hash_buffer() -> bytearray:
    buffer = getattr(_TREE_HASH_LOCAL, "buffer", None)
    if buffer is None:
        buffer = bytearray(_TREE_HASH_BUFFER_BYTES)
        _TREE_HASH_LOCAL.buffer = buffer
    return buffer


def _sha256_open_file(handle: object) -> str:
    hasher = hashlib.sha256()
    buffer = _tree_hash_buffer()
    readinto = getattr(handle, "readinto")
    while count := readinto(buffer):
        hasher.update(memoryview(buffer)[:count])
    return hasher.hexdigest()


def _runtime_input_changed(file: _TreeInputCandidate) -> ValueError:
    return ValueError(
        f"runtime input changed while hashing {file.label!r}: {file.path}"
    )


def _hash_tree_input_file(file: _TreeInputFile) -> str:
    """Hash only the handle already admitted by the owning capture operation."""
    return _sha256_open_file(file.opened.stream)


def _capture_tree_input_file(
    candidate: _TreeInputCandidate,
) -> StableRegularFileIdentity:
    # Enumeration discovers names. Content admission, the one hash pass and
    # closing checks share one owned handle; there is no detached metadata
    # snapshot whose ChangeTime would have to uniquely identify later writes.
    try:
        with open_stable_regular_file(
            candidate.path, label=f"runtime input {candidate.label!r}"
        ) as opened:
            file = _TreeInputFile(candidate.label, candidate.path, opened)
            digest = _hash_tree_input_file(file)
            identity = _regular_file_identity(
                opened.path, opened.stat, opened.content_change_time_ns, digest
            )
        return identity
    except StableRegularFileChangedError as exc:
        raise _runtime_input_changed(candidate) from exc
    except StableRegularFileError as exc:
        if isinstance(exc.__cause__, OSError):
            raise OSError(
                f"runtime input hashing failed for {candidate.label!r}: "
                f"{candidate.path}: {exc}"
            ) from exc
        raise
    except (OSError, ValueError) as exc:
        if isinstance(exc, ValueError):
            raise
        raise OSError(
            f"runtime input hashing failed for {candidate.label!r}: "
            f"{candidate.path}: {exc}"
        ) from exc


_ParallelInput = TypeVar("_ParallelInput")
_ParallelOutput = TypeVar("_ParallelOutput")


def _bounded_parallel_map(
    inputs: Sequence[_ParallelInput],
    operation: Callable[[_ParallelInput], _ParallelOutput],
    *,
    workers: int,
) -> tuple[_ParallelOutput, ...]:
    """Keep ordered results and bounded batches without one future per file."""
    if not inputs:
        return ()
    if workers == 1:
        return tuple(operation(item) for item in inputs)

    results: list[_ParallelOutput | None] = [None] * len(inputs)
    max_pending = workers * 2
    # Keep small closures parallel and leave a second batch per worker when
    # possible, while amortizing dispatch for the large source/sysroot trees.
    batch_size = min(
        _TREE_HASH_BATCH_SIZE, (len(inputs) + max_pending - 1) // max_pending
    )
    iterator = iter(range(0, len(inputs), batch_size))

    def run_batch(start: int) -> tuple[_ParallelOutput, ...]:
        return tuple(
            operation(inputs[index])
            for index in range(start, min(start + batch_size, len(inputs)))
        )

    with ThreadPoolExecutor(
        max_workers=workers,
        thread_name_prefix="molt-runtime-identity",
    ) as executor:
        pending: dict[Future[tuple[_ParallelOutput, ...]], int] = {}

        def submit_one() -> bool:
            try:
                start = next(iterator)
            except StopIteration:
                return False
            pending[executor.submit(run_batch, start)] = start
            return True

        for _ in range(max_pending):
            if not submit_one():
                break
        while pending:
            completed, _ = wait(pending, return_when=FIRST_COMPLETED)
            for future in completed:
                start = pending.pop(future)
                try:
                    batch = future.result()
                    results[start : start + len(batch)] = batch
                except BaseException:
                    for remaining in pending:
                        remaining.cancel()
                    raise
            for _ in completed:
                submit_one()
    return cast(tuple[_ParallelOutput, ...], tuple(results))


def _capture_tree_input_files(
    candidates: Sequence[_TreeInputCandidate],
) -> dict[str, StableRegularFileIdentity]:
    captures = _bounded_parallel_map(
        candidates,
        _capture_tree_input_file,
        workers=_tree_hash_worker_count(len(candidates)),
    )
    return {
        candidate.label: capture
        for candidate, capture in zip(candidates, captures, strict=True)
    }


@dataclass(frozen=True)
class RuntimeTreeIndex:
    """One uncached hash pass over logical roots, projecting exact tree identities.

    ``_tree_identity`` is ``capture(roots).identity(roots)``. A caller comparing
    several receipts with one source tree captures the union of their roots once
    and projects each receipt's summary without hashing shared files again.
    Each worker owns at most one admitted file handle. Names are enumerated
    before content admission; this is not an atomic whole-filesystem snapshot.
    """

    root_paths: dict[str, Path]
    missing: frozenset[str]
    root_files: dict[str, tuple[str, ...]]
    root_directories: dict[str, tuple[str, ...]]
    sizes: dict[str, int]
    digests: dict[str, str]
    files: tuple[StableRegularFileIdentity, ...]
    directories: tuple[tuple[Path, tuple[int, int, int]], ...]
    root_versions: tuple[tuple[Path, tuple[int, int, int] | None], ...]
    capture_started_ns: int

    @classmethod
    def capture(cls, roots: Sequence[tuple[str, Path]]) -> RuntimeTreeIndex:
        capture_started_ns = time_ns()
        root_labels: dict[str, Path] = {}
        files: dict[str, _TreeInputCandidate] = {}
        root_files: dict[str, tuple[str, ...]] = {}
        root_directories: dict[str, tuple[str, ...]] = {}
        missing: set[str] = set()
        root_versions: dict[Path, tuple[int, int, int] | None] = {}
        canonical_roots: list[tuple[str, Path]] = []
        for logical_root, raw_path in roots:
            try:
                raw_stat = raw_path.lstat()
            except FileNotFoundError:
                raw_stat = None
            if raw_stat is not None and metadata_is_link_like(raw_stat):
                raise ValueError(
                    f"runtime input root alias is forbidden for {logical_root!r}: {raw_path}"
                )
            canonical_roots.append((logical_root, raw_path.resolve(strict=False)))
        admitted = admitted_source_files(
            tuple(path for _label, path in canonical_roots)
        )
        directory_roots = {
            os.path.normcase(os.fspath(path)): path for _label, path in canonical_roots
        }
        shortest_root = min(map(len, directory_roots), default=0)
        by_root: dict[Path, list[Path]] = {}
        for item in admitted:
            parent = os.fspath(item.parent)
            while len(parent) >= shortest_root:
                selected_root = directory_roots.get(os.path.normcase(parent))
                if selected_root is not None:
                    by_root.setdefault(selected_root, []).append(item)
                next_parent = os.path.dirname(parent)
                if next_parent == parent:
                    break
                parent = next_parent
        for logical_root, path in canonical_roots:
            prior_root = root_labels.get(logical_root)
            if prior_root is not None and prior_root != path:
                raise ValueError(
                    f"runtime input root label collision {logical_root!r}: "
                    f"{prior_root} vs {path}"
                )
            root_labels[logical_root] = path
            if logical_root in root_files or logical_root in missing:
                continue
            candidates: list[tuple[str, Path]] = []
            directories: list[str] = []
            try:
                root_stat = path.lstat()
            except FileNotFoundError:
                root_versions[path] = None
                missing.add(logical_root)
                continue
            root_versions[path] = (
                root_stat.st_dev,
                root_stat.st_ino,
                root_stat.st_mode,
            )
            if stat_module.S_ISREG(root_stat.st_mode):
                candidates.append((logical_root, path))
            elif stat_module.S_ISDIR(root_stat.st_mode):
                selected = tuple(by_root.get(path, ()))
                prefix_length = len(os.fspath(path).rstrip(os.sep) + os.sep)
                candidates.extend(
                    (
                        f"{logical_root}/{os.fspath(item)[prefix_length:].replace(os.sep, '/')}",
                        item,
                    )
                    for item in selected
                )
                for directory in source_directories(selected, (path,)):
                    relative = os.fspath(directory)[prefix_length:].replace(os.sep, "/")
                    directories.append(
                        logical_root
                        if directory == path
                        else f"{logical_root}/{relative}"
                    )
                    _input_report.report_directory(directory)
            else:
                raise ValueError(
                    f"runtime input root is not a regular file or directory: "
                    f"{logical_root!r}: {path}"
                )
            for label, candidate in candidates:
                prior = files.get(label)
                if prior is not None and prior.path != candidate:
                    raise ValueError(
                        f"runtime input file label collision {label!r}: "
                        f"{prior.path} vs {candidate}"
                    )
                files[label] = _TreeInputCandidate(
                    label=label,
                    path=candidate,
                )
            root_files[logical_root] = tuple(label for label, _path in candidates)
            root_directories[logical_root] = tuple(directories)
        captures = _capture_tree_input_files(
            tuple(files[label] for label in sorted(files))
        )
        if _input_report.active():
            for label, candidate in files.items():
                _input_report.report_file(candidate.path, captures[label].sha256)
            for logical_root in missing:
                _input_report.report_probe(root_labels[logical_root])
        return cls(
            root_paths=root_labels,
            missing=frozenset(missing),
            root_files=root_files,
            root_directories=root_directories,
            sizes={label: item.size for label, item in captures.items()},
            digests={label: item.sha256 for label, item in captures.items()},
            files=tuple(captures.values()),
            directories=tuple(
                (path, (metadata.st_dev, metadata.st_ino, metadata.st_mode))
                for path in source_directories(admitted, tuple(root_labels.values()))
                for metadata in (path.lstat(),)
            ),
            root_versions=tuple(root_versions.items()),
            capture_started_ns=capture_started_ns,
        )

    def verify(self) -> None:
        """Fence this hash observation, including absences and admitted membership."""
        roots = tuple(self.root_paths.values())
        for path, expected_root in self.root_versions:
            try:
                metadata = path.lstat()
            except FileNotFoundError:
                current_root = None
            else:
                current_root = (metadata.st_dev, metadata.st_ino, metadata.st_mode)
            if current_root != expected_root:
                raise ValueError("runtime input root changed after capture")
        current = admitted_source_files(roots)
        expected = tuple(sorted({item.path for item in self.files}))
        directories = tuple(
            (path, (metadata.st_dev, metadata.st_ino, metadata.st_mode))
            for path in source_directories(current, roots)
            for metadata in (path.lstat(),)
        )
        if current != expected or directories != self.directories:
            raise ValueError("runtime source membership changed after capture")
        for item in self.files:
            StableRegularFileObservation(item, self.capture_started_ns).verify(
                label="runtime source input"
            )

    def identity(
        self, roots: Sequence[tuple[str, Path]], *, require_all: bool
    ) -> dict[str, object]:
        """Project the exact ``_tree_identity`` summary of captured ``roots``."""
        root_labels: set[str] = set()
        labels: set[str] = set()
        directories: set[str] = set()
        missing: list[str] = []
        for logical_root, raw_path in roots:
            if self.root_paths.get(logical_root) != raw_path.resolve(strict=False):
                raise ValueError(
                    f"runtime input root {logical_root!r} is not in this tree index"
                )
            root_labels.add(logical_root)
            if logical_root in self.missing:
                missing.append(logical_root)
            else:
                labels.update(self.root_files[logical_root])
                directories.update(self.root_directories[logical_root])
        if require_all and missing:
            raise ValueError(
                "required runtime inputs are missing: " + ", ".join(missing)
            )
        hasher = hashlib.sha256()
        total_size = 0
        for label in sorted(directories):
            hasher.update(b"directory\0")
            hasher.update(label.encode())
            hasher.update(b"\0")
        for label in sorted(labels):
            size = self.sizes[label]
            total_size += size
            hasher.update(label.encode())
            hasher.update(b"\0")
            hasher.update(str(size).encode())
            hasher.update(b"\0")
            hasher.update(self.digests[label].encode())
            hasher.update(b"\0")
        for label in sorted(missing):
            hasher.update(b"missing\0")
            hasher.update(label.encode())
            hasher.update(b"\0")
        return {
            "digest": hasher.hexdigest(),
            "file_count": len(labels),
            "total_size": total_size,
            "roots": sorted(root_labels),
            "missing": sorted(missing),
        }


@dataclass(frozen=True)
class RuntimeBuildInputObservation:
    """Operation-owned source observations; never a portable expected identity."""

    trees: tuple[RuntimeTreeIndex, ...]
    source_roots: tuple[tuple[str, Path], ...]

    def verify(self, roots: Sequence[tuple[str, Path]]) -> None:
        if not self.trees or tuple(roots) != self.source_roots:
            raise ValueError("runtime source selection changed after capture")
        for tree in self.trees:
            tree.verify()


@dataclass
class RuntimeBuildInputCapture:
    """Collect the real resolver's tree observations before freezing its fence."""

    trees: list[RuntimeTreeIndex] = field(default_factory=list)
    source_roots: tuple[tuple[str, Path], ...] = ()

    def capture(
        self, roots: Sequence[tuple[str, Path]], *, require_all: bool
    ) -> dict[str, object]:
        tree = RuntimeTreeIndex.capture(roots)
        result = tree.identity(roots, require_all=require_all)
        self.trees.append(tree)
        return result

    def finish(self) -> RuntimeBuildInputObservation | None:
        if not self.trees:
            return None
        return RuntimeBuildInputObservation(tuple(self.trees), self.source_roots)


def _tree_identity(
    roots: Sequence[tuple[str, Path]],
    *,
    require_all: bool,
) -> dict[str, object]:
    """Hash an uncached logical-label closure with exact mutation checks."""

    return RuntimeTreeIndex.capture(roots).identity(roots, require_all=require_all)


def runtime_source_roots(
    project_root: Path, runtime_features: Sequence[str]
) -> list[tuple[str, Path]]:
    """Logical runtime source roots recorded as ``compile.sources``."""
    root = project_root.resolve(strict=False)
    source_roots: list[tuple[str, Path]] = []
    for path in runtime_source_paths(root, tuple(runtime_features)):
        resolved = path.resolve(strict=False)
        try:
            label = "source/" + resolved.relative_to(root).as_posix()
        except ValueError as exc:
            raise ValueError(
                f"runtime source escaped project root: {resolved}"
            ) from exc
        source_roots.append((label, resolved))
    return source_roots


def runtime_identity_source_facts(
    identity: RuntimeBuildIdentity,
) -> tuple[tuple[str, ...], Mapping[str, object]]:
    """The feature set and recorded source tree of one runtime build identity."""
    family = cast(Mapping[str, object], identity.payload["family"])
    compilation = cast(Mapping[str, object], family["compile"])
    return (
        identity.runtime_features,
        cast(Mapping[str, object], compilation["sources"]),
    )


def verify_runtime_source_trees(
    project_root: Path,
    facts: Sequence[tuple[Sequence[str], Mapping[str, object]]],
) -> None:
    """Require recorded runtime source trees to be ``project_root``'s.

    The union of every receipt's source roots is hashed once; each receipt's
    summary is then projected exactly as ``_tree_identity`` computes it.
    """
    requests = [
        (tuple(features), runtime_source_roots(project_root, features), recorded)
        for features, recorded in facts
    ]
    index = RuntimeTreeIndex.capture(
        list(dict.fromkeys(root for _features, roots, _r in requests for root in roots))
    )
    for features, roots, recorded in requests:
        if _digest(index.identity(roots, require_all=False)) != _digest(recorded):
            raise ValueError(
                "runtime build identity sources differ from the release source "
                f"(features: {', '.join(features) or 'none'})"
            )


def verify_runtime_source_identities(
    project_root: Path, identities: Sequence[RuntimeBuildIdentity]
) -> None:
    verify_runtime_source_trees(
        project_root, [runtime_identity_source_facts(item) for item in identities]
    )


def _command_path(command: str, env: Mapping[str, str]) -> Path | None:
    try:
        return resolve_executable(command, environment=env, label="runtime tool")
    except ValueError:
        return None


def _executable_identity(
    logical_name: str,
    command: str,
    *,
    env: Mapping[str, str],
) -> dict[str, object]:
    path = _command_path(command, env)
    if path is None:
        raise ValueError(f"runtime tool {logical_name} is unresolved")
    identity = probe_executable(
        path,
        version_arguments=(("--version",),),
        environment=env,
        label=f"runtime tool {logical_name}",
        version_pattern=re.compile(r"\b\d+(?:\.\d+)+(?:[-+][A-Za-z0-9._-]+)?\b"),
    )
    return {
        "logical_name": logical_name,
        **identity.as_record(),
    }


def _build_script_path(
    raw: str,
    *,
    build_script_root: Path,
) -> Path:
    path = Path(raw)
    if not path.is_absolute():
        path = build_script_root / path
    return path


_C_IDENTIFIER = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*$")


def _build_script_symbol_environment_value(
    name: str,
    env: Mapping[str, str],
) -> tuple[str, ...]:
    raw = env.get(name, "")
    symbols = tuple(
        sorted({symbol for symbol in re.split(r"[,;\s]+", raw.strip()) if symbol})
    )
    invalid = [symbol for symbol in symbols if _C_IDENTIFIER.fullmatch(symbol) is None]
    if invalid:
        raise ValueError(
            f"runtime build-script environment {name} contains invalid C symbols: "
            + ", ".join(invalid)
        )
    return symbols


def _runtime_build_script_environment_identity(
    env: Mapping[str, str],
    *,
    target_triple: str,
) -> dict[str, object]:
    """Return every output-bearing environment input read by molt-runtime/build.rs."""

    function_exports = _build_script_symbol_environment_value(
        "MOLT_WASM_CPYTHON_ABI_EXPORTS", env
    )
    data_exports = _build_script_symbol_environment_value(
        "MOLT_WASM_CPYTHON_ABI_DATA_EXPORTS", env
    )
    if not set(data_exports) <= set(function_exports):
        raise ValueError(
            "runtime build-script CPython ABI data exports are not a subset of "
            "the requested export set"
        )
    wasm_target = target_triple.startswith("wasm32-")
    return {
        "schema": "molt.runtime-build-script-environment.v4",
        "MOLT_WASM_CPYTHON_ABI_EXPORTS": list(function_exports)
        if wasm_target
        else "ignored-for-target",
        "MOLT_WASM_CPYTHON_ABI_DATA_EXPORTS": list(data_exports)
        if wasm_target
        else "ignored-for-target",
        WASI_C_ABI_PLAN_ENV: _wasi_c_abi_environment_identity(env, target_triple),
    }


def _wasi_c_abi_environment_identity(
    env: Mapping[str, str], target: str
) -> dict[str, object]:
    if target not in {"wasm32-wasip1", "wasm32-unknown-unknown"}:
        return {"state": "ignored-for-target"}
    plan = wasi_c_abi_projection(env)
    return {"state": "selected", "content": plan.content_identity()}


def _host_absolute_style(value: str) -> str | None:
    """Classify absolute paths lexically, independent of the current host OS."""

    if not value:
        return None
    windows = PureWindowsPath(value)
    if windows.is_absolute() or value.startswith("\\"):
        return "windows"
    if PurePosixPath(value).is_absolute():
        return "posix"
    return None


def _is_host_absolute(value: str) -> bool:
    return _host_absolute_style(value) is not None


@dataclass(frozen=True)
class _RuntimeFlagProjection:
    """Ordered logical paths captured once for one runtime identity operation.

    Resolved roots and their original text forms are local to this capture, never a
    process cache. Only successfully validated literal tokens are remembered
    within this capture. Absolute operands still resolve when inspected;
    response files retain the Cargo plan's separate content and custody checks.
    Fresh captures and prepended-root projections start with no remembered text.
    """

    roots: tuple[tuple[str, Path, str], ...]
    cargo_plan: RuntimeCargoPlan | None = None
    _literal_tokens: set[str] = field(
        default_factory=set, init=False, compare=False, repr=False
    )

    @classmethod
    def capture(
        cls,
        logical_paths: Sequence[tuple[str, Path]],
        *,
        cargo_plan: RuntimeCargoPlan | None = None,
    ) -> _RuntimeFlagProjection:
        return cls(
            roots=tuple(
                (label, resolved, os.fspath(root))
                for label, root in logical_paths
                for resolved in (root.resolve(strict=False),)
            ),
            cargo_plan=cargo_plan,
        )

    def prepend_root(self, label: str, root: Path) -> _RuntimeFlagProjection:
        prefix = self.capture(((label, root),), cargo_plan=self.cargo_plan)
        return type(self)(
            roots=prefix.roots + self.roots,
            cargo_plan=self.cargo_plan,
        )

    def path_operand(self, raw: str) -> str:
        value = raw.strip('"')
        style = _host_absolute_style(value)
        if style is None:
            return value
        native_style = "windows" if os.name == "nt" else "posix"
        if style != native_style:
            raise ValueError(
                f"unknown absolute host path in canonical runtime flags: {raw!r}"
            )
        candidate = Path(value).resolve(strict=False)
        for label, resolved_root, _text in self.roots:
            try:
                relative = candidate.relative_to(resolved_root)
            except ValueError:
                continue
            suffix = "" if not relative.parts else "/" + relative.as_posix()
            return f"${{{label}}}{suffix}"
        raise ValueError(
            f"unknown absolute host path in canonical runtime flags: {raw!r}"
        )

    def token(self, token: str) -> str:
        if token in self._literal_tokens:
            return token
        allowlist = wasm_undefined_allowlist_path(
            token.removeprefix("-Clink-arg=").removeprefix("link-arg=")
        )
        if "@" in token or allowlist is not None:
            if self.cargo_plan is None:
                raise ValueError(
                    "runtime response argument requires captured Cargo plan custody"
                    if "@" in token
                    else "runtime undefined-symbol allowlist requires captured Cargo plan custody"
                )
            return self.cargo_plan.project_link_arguments((token,))[0]
        for prefix in (
            "-Clink-arg=",
            "-Clinker=",
            "--sysroot=",
            "-Lnative=",
            "-Ldependency=",
            "/LIBPATH:",
            "-I",
            "-L",
        ):
            if token.startswith(prefix) and len(token) > len(prefix):
                operand = token[len(prefix) :]
                if prefix == "-Clink-arg=":
                    return prefix + self.token(operand)
                return prefix + self.path_operand(operand)
        if _is_host_absolute(token):
            return self.path_operand(token)
        if "=" in token:
            prefix, operand = token.split("=", 1)
            if _is_host_absolute(operand):
                return prefix + "=" + self.path_operand(operand)
        return self._validate_literal_token(token)

    def _validate_literal_token(self, token: str) -> str:
        # This boundary is reached only after path/response branches. Its call
        # count in MOLT_CLI_PROFILE records fresh literal validation work;
        # successful calls admit distinct text within this exact root capture.
        for _label, _root, root_text in self.roots:
            if token.find(root_text) > 0:
                raise ValueError(
                    f"embedded absolute host path in canonical runtime flags: {token!r}"
                )
        if (
            re.search(r"(?i)[a-z]:[\\/]", token)
            or "\\\\" in token
            or re.search(r"(?:^|[=@])[/\\][A-Za-z?]", token)
        ):
            raise ValueError(
                f"embedded absolute host path in canonical runtime flags: {token!r}"
            )
        self._literal_tokens.add(token)
        return token

    def rustflags(self, value: Sequence[str]) -> list[str]:
        # A str is a Sequence[str] too; splitting one here would guess a grammar.
        if isinstance(value, str):
            raise TypeError("runtime flag vectors are token sequences, not strings")
        result: list[str] = []
        for span in rust_flag_spans(value):
            if value[span.start] == "--":
                result.append("--")
                result.extend(self.rustflags(value[span.start + 1 :]))
            elif span.option == "--remap-path-prefix":
                remap = RustPathRemap.parse(span.value or "")
                projected = remap.project(
                    tuple((label, text) for label, _root, text in self.roots)
                )
                if isinstance(projected, RustLogicalRemapSource):
                    source = "${" + projected.label + "}" + projected.suffix
                elif isinstance(projected, RustLiteralRemapSource):
                    if remap.source_is_absolute:
                        raise ValueError(
                            f"unknown absolute host path in Rust remap: {remap.source!r}"
                        )
                    # A relative spelling such as '${source}' is literal
                    # compiler input, never an already projected root token.
                    source = "relative:" + projected.value
                else:
                    assert_never(projected)
                result.append("--remap-path-prefix=" + source + "=" + remap.destination)
            else:
                result.extend(
                    self.token(token) for token in value[span.start : span.stop]
                )
        return result

    def link_args(self, args: Sequence[str]) -> list[str]:
        return [self.token(arg) for arg in args]


def _ambient_c_build_environment(cargo_plan: RuntimeCargoPlan) -> dict[str, list[str]]:
    """Project the exact cc-rs token/search authority captured for execution."""
    return {name: list(tokens) for name, tokens in cargo_plan.c_environment.items()}


def _runtime_build_environment_identity(
    cargo_plan: RuntimeCargoPlan,
    *,
    cargo_profile: str,
) -> dict[str, str]:
    env = cargo_plan.environment
    exact_names = {
        "CARGO_BUILD_TARGET",
        "CARGO_BUILD_DEP_INFO_BASEDIR",
        "CARGO_INCREMENTAL",
        "RUSTC_BOOTSTRAP",
    }
    exact_names.update(cargo_plan.profile_environment(cargo_profile))
    # These selectors configure Cargo/rustc itself. Transitive build-script
    # inputs belong to the produced generation's observed environment record.
    return {
        name: hashlib.sha256(env[name].encode("utf-8")).hexdigest()
        for name in sorted(exact_names)
        if name in env
    }


def _capture_runtime_build_sources(
    project_root: Path, source_roots: Sequence[tuple[str, Path]]
) -> dict[str, object]:
    """Cargo-declared source inputs; planner implementation is not an input."""
    return RuntimeTreeIndex.capture(source_roots).identity(
        source_roots, require_all=False
    )


def capture_runtime_publication_executor(
    project_root: Path,
    transform: RuntimePublicationTransform,
    *,
    input_observation: RuntimeBuildInputCapture | None = None,
) -> Mapping[str, object] | None:
    """Capture only the code that produces retained publication semantics."""
    roots = tuple(
        (path, project_root / path)
        for path in runtime_publication_executor_paths(transform)
    )
    if not roots:
        return None
    if input_observation is not None:
        return input_observation.capture(roots, require_all=True)
    return RuntimeTreeIndex.capture(roots).identity(roots, require_all=True)


def _capture_plan_toolchain(cargo_plan: RuntimeCargoPlan) -> dict[str, object]:
    """Capture the validated Cargo plan's actual tools and resources."""
    cargo_plan.verify()
    return cargo_plan.toolchain_identity()


def _verify_plan_toolchain_content(
    plan: RuntimeCargoPlan, content: Mapping[str, object]
) -> None:
    """Reconcile newly captured tools/resources with their live execution plan."""
    expected = plan.toolchain_identity()
    observed_tools = {
        key: value
        for key, value in cast(Mapping[str, object], content["tools"]).items()
        if key != "wasm_linker"
    }
    if (
        observed_tools != expected["tools"]
        or content["wrappers"] != expected["wrappers"]
        or content["effective_target"] != expected["effective_target"]
        or _freeze_json(content["cargo_configuration"])
        != _freeze_json(expected["cargo_configuration"])
        or _freeze_json(content["rust_resources"])
        != _freeze_json(expected["rust_resources"])
        or _freeze_json(content["sysroots"]) != _freeze_json(expected["sysroots"])
    ):
        raise ValueError("runtime toolchain manifest differs from captured Cargo plan")


def _verify_plan_toolchain_manifest(
    plan: RuntimeCargoPlan, manifest: RuntimeToolchainContentManifest
) -> None:
    _verify_plan_toolchain_content(
        plan, cast(Mapping[str, object], manifest.payload["toolchain"])
    )


def _plan_for_capture(
    project_root: Path,
    *,
    env: Mapping[str, str],
    cargo_command: Sequence[str],
    target_triple: str | None,
    cargo_plan: RuntimeCargoPlan | None,
) -> RuntimeCargoPlan:
    if cargo_plan is None:
        return resolve_runtime_cargo_plan(
            project_root,
            env=env,
            cargo_command=cargo_command,
            requested_target=target_triple,
        )
    if cargo_plan.project_root != project_root.resolve(strict=False):
        raise ValueError("runtime Cargo plan belongs to another source root")
    if cargo_plan.target != (target_triple or cargo_plan.host_target):
        raise ValueError("runtime Cargo plan target differs from identity target")
    if tuple(cargo_command[1:]) != cargo_plan.command[1:]:
        raise ValueError(
            "runtime Cargo command differs from the resolved execution plan"
        )
    if dict(env) != dict(cargo_plan.environment):
        raise ValueError(
            "runtime Cargo environment differs from the resolved execution plan"
        )
    return cargo_plan


def _wasm_compile_toolchain_content(
    *,
    project_root: Path,
    env: Mapping[str, str],
    target_triple: str,
    wasi_sysroot: Path,
    include_cxx: bool = True,
    cargo_plan: RuntimeCargoPlan | None = None,
) -> dict[str, object]:
    plan = cargo_plan or resolve_runtime_cargo_plan(
        project_root,
        env=env,
        cargo_command=(env.get("CARGO", "cargo"), "rustc", "--target", target_triple),
        requested_target=target_triple,
    )
    if plan.target != target_triple:
        raise ValueError("runtime WASM toolchain plan target is invalid")
    c_abi = plan.wasi_c_abi
    if c_abi is None or wasi_c_abi_projection(env) != c_abi:
        raise ValueError("runtime WASI projection differs from captured Cargo plan")
    if wasi_sysroot != c_abi.sysroot:
        raise ValueError("runtime WASI sysroot differs from selected C ABI")
    content = _capture_plan_toolchain(plan)
    tools = cast(Mapping[str, object], content["tools"])
    required = {"cc", "ar", "ranlib"} | ({"cxx"} if include_cxx else set())
    if not required.issubset(tools):
        raise ValueError("runtime WASM C/C++ archive toolchain is incomplete")
    return content


def _wasm_runtime_toolchain_content(
    *,
    project_root: Path,
    env: Mapping[str, str],
    target_triple: str,
    cargo_plan: RuntimeCargoPlan,
) -> dict[str, object]:
    c_abi = cargo_plan.wasi_c_abi
    if c_abi is None:
        raise ValueError("runtime WASM requires the admitted C ABI")
    content = _wasm_compile_toolchain_content(
        project_root=project_root,
        env=env,
        target_triple=target_triple,
        wasi_sysroot=c_abi.sysroot,
        cargo_plan=cargo_plan,
    )
    tools = cast(dict[str, object], content["tools"])
    tools["wasm_linker"] = {
        **cast(Mapping[str, object], tools["linker"]),
        "logical_name": "wasm_linker",
    }
    members = {role: (size, digest) for role, _path, size, digest in c_abi.files}
    content["archives"] = [
        {"logical_name": name, "size": members[role][0], "sha256": members[role][1]}
        for name, role in (
            ("wasi-libc", "libc"),
            ("wasi-long-double", "long_double"),
            ("clang-rt-builtins", "compiler_rt"),
        )
    ]
    return content


def provision_wasm_runtime_toolchain_content_manifest(
    *,
    project_root: Path,
    env: Mapping[str, str],
    target_triple: str,
    cargo_plan: RuntimeCargoPlan,
) -> RuntimeToolchainContentManifest:
    """Project the already-admitted operation's finite runtime toolchain."""
    return RuntimeToolchainContentManifest.from_payload(
        {
            "target_triple": target_triple,
            "toolchain": _wasm_runtime_toolchain_content(
                project_root=project_root,
                env=env,
                target_triple=target_triple,
                cargo_plan=cargo_plan,
            ),
        }
    )


def provision_wasm_cpython_abi_toolchain_content_manifest(
    *,
    project_root: Path,
    env: Mapping[str, str],
    target_triple: str,
    wasi_sysroot: Path,
    cargo_plan: RuntimeCargoPlan | None = None,
) -> RuntimeToolchainContentManifest:
    """Capture the complete compiler inputs for the standalone ABI staticlib."""

    payload = {
        "target_triple": target_triple,
        "toolchain": _wasm_compile_toolchain_content(
            project_root=project_root,
            env=env,
            target_triple=target_triple,
            wasi_sysroot=wasi_sysroot,
            cargo_plan=cargo_plan,
            include_cxx=False,
        ),
    }
    return RuntimeToolchainContentManifest.from_payload(payload)


def provision_native_runtime_toolchain_content_manifest(
    *,
    project_root: Path,
    env: Mapping[str, str],
    target_triple: str | None,
    cargo_command: Sequence[str],
    cargo_plan: RuntimeCargoPlan | None = None,
) -> RuntimeToolchainContentManifest:
    plan = _plan_for_capture(
        project_root,
        env=env,
        cargo_command=cargo_command,
        target_triple=target_triple,
        cargo_plan=cargo_plan,
    )
    payload = {
        "target_triple": target_triple or "native",
        "toolchain": _capture_plan_toolchain(plan),
    }
    return RuntimeToolchainContentManifest.from_payload(payload)


def resolve_native_runtime_build_identity(
    project_root: Path,
    *,
    env: Mapping[str, str],
    cargo_profile: str,
    target_triple: str | None,
    runtime_features: tuple[str, ...],
    cargo_command: Sequence[str],
    artifact_selection: RuntimeArtifactSelection,
    cargo_plan: RuntimeCargoPlan | None = None,
    input_observation: RuntimeBuildInputCapture | None = None,
) -> RuntimeBuildIdentity:
    """Resolve one exact native staticlib identity through the shared family model."""

    root = project_root.resolve(strict=False)
    plan = _plan_for_capture(
        root,
        env=env,
        cargo_command=cargo_command,
        target_triple=target_triple,
        cargo_plan=cargo_plan,
    )
    env = plan.environment
    cargo_command = plan.command
    logical_target = target_triple or "native"
    flag_projection = _RuntimeFlagProjection.capture(
        (*plan.logical_paths, ("source", root)), cargo_plan=plan
    )
    source_roots = runtime_source_roots(root, runtime_features)
    if input_observation is None:
        sources = _capture_runtime_build_sources(root, source_roots)
    else:
        input_observation.source_roots = tuple(source_roots)
        sources = input_observation.capture(source_roots, require_all=False)
    toolchain_manifest = provision_native_runtime_toolchain_content_manifest(
        project_root=root,
        env=env,
        cargo_plan=plan,
        target_triple=target_triple,
        cargo_command=cargo_command,
    )
    if not cargo_command:
        raise ValueError("native runtime Cargo command is empty")
    compile_command, final_link_arguments = plan.partition_command()
    command = flag_projection.rustflags(compile_command)
    rustflags = plan.rustflags
    member = RuntimeBuildMemberPlan(
        kind="staticlib",
        resolved_rustflags=tuple(flag_projection.rustflags(rustflags)),
        link_args=(
            "--print",
            "native-static-libs",
            *flag_projection.link_args(final_link_arguments),
        ),
        publication=RuntimePublicationAction(
            RuntimePublicationTransform.NATIVE_STATICLIB,
            plan.preserve_debug_for_profile(cargo_profile),
            capture_runtime_publication_executor(
                root,
                RuntimePublicationTransform.NATIVE_STATICLIB,
                input_observation=input_observation,
            ),
        ),
    )
    identities = _resolve_runtime_build_family_identities(
        sources=sources,
        toolchain_manifest=toolchain_manifest,
        target_triple=logical_target,
        common_config={
            "cargo_profile": cargo_profile,
            "target_triple": logical_target,
            "runtime_features": sorted(set(runtime_features)),
            "producer_artifact_selection": artifact_selection.source_identity,
            "cargo_command": command,
            "base_rustflags": flag_projection.rustflags(plan.rustflags),
            "ambient_c_build_environment": _ambient_c_build_environment(plan),
            "environment": _runtime_build_environment_identity(
                plan,
                cargo_profile=cargo_profile,
            ),
            "build_script_environment": _runtime_build_script_environment_identity(
                env,
                target_triple=logical_target,
            ),
        },
        members=(member,),
    )
    return identities[0]


def _resolve_runtime_build_family_identities(
    *,
    sources: Mapping[str, object],
    toolchain_manifest: RuntimeToolchainContentManifest,
    target_triple: str,
    common_config: Mapping[str, object],
    members: Sequence[RuntimeBuildMemberPlan],
) -> tuple[RuntimeBuildIdentity, ...]:
    manifest = RuntimeToolchainContentManifest.from_dict(toolchain_manifest)
    if manifest.payload.get("target_triple") != target_triple:
        raise ValueError("runtime toolchain manifest target is invalid")
    toolchain = manifest.payload.get("toolchain")
    if not isinstance(toolchain, Mapping):
        raise ValueError("runtime toolchain manifest content is invalid")
    if not members:
        raise ValueError("runtime build family has no members")
    member_payloads: dict[str, dict[str, object]] = {}
    for plan in members:
        if not plan.kind or plan.kind in member_payloads:
            raise ValueError("runtime build family member kinds are invalid")
        member_payloads[plan.kind] = {
            "kind": plan.kind,
            "resolved_rustflags": list(plan.resolved_rustflags),
            "link_args": list(plan.link_args),
            "publication": plan.publication.to_dict(),
        }
    compile_payload = _freeze_json(
        {
            "sources": sources,
            "toolchain": toolchain,
            "common_config": common_config,
        }
    )
    compile_digest = _digest(compile_payload)
    family = _freeze_json(
        {
            "schema": _FAMILY_SCHEMA,
            "compile_digest": compile_digest,
            "compile": compile_payload,
            "members": member_payloads,
        }
    )
    family_digest = _digest(family)

    def identity(kind: str) -> RuntimeBuildIdentity:
        payload = _freeze_json({"family": family, "member_kind": kind})
        return RuntimeBuildIdentity(
            _digest(payload),
            compile_digest,
            family_digest,
            payload,
        )

    return tuple(identity(plan.kind) for plan in members)


def _capture_declared_sources(
    root: Path, source_paths: Sequence[Path]
) -> Mapping[str, object]:
    """Hash one crate's declared file closure under its names in the checkout."""
    source_roots: list[tuple[str, Path]] = []
    for path in source_paths:
        resolved = path.resolve(strict=False)
        try:
            label = "source/" + resolved.relative_to(root).as_posix()
        except ValueError as exc:
            raise ValueError(f"build source escaped project root: {resolved}") from exc
        source_roots.append((label, resolved))
    return _capture_runtime_build_sources(root, source_roots)


def resolve_stdlib_c_build_identity(
    project_root: Path,
    *,
    cargo_plan: RuntimeCargoPlan,
    cargo_profile: str,
    target_triple: str | None,
    source_paths: Sequence[Path],
    inputs: Mapping[str, str],
) -> RuntimeBuildIdentity:
    """Resolve the identity of the standard library's own C archive.

    `inputs` gives each name of `STDLIB_C_BUILD_INPUTS`.
    """
    root = project_root.resolve(strict=False)
    logical_target = target_triple or "native"
    target_is_wasm = logical_target.startswith("wasm32-")
    projection = _RuntimeFlagProjection.capture(
        (*cargo_plan.logical_paths, ("source", root)), cargo_plan=cargo_plan
    )
    if target_is_wasm:
        manifest = provision_wasm_cpython_abi_toolchain_content_manifest(
            project_root=root,
            env=cargo_plan.environment,
            cargo_plan=cargo_plan,
            target_triple=logical_target,
            wasi_sysroot=wasi_c_abi_projection(cargo_plan.environment).sysroot,
        )
        _verify_plan_toolchain_manifest(cargo_plan, manifest)
    else:
        manifest = provision_native_runtime_toolchain_content_manifest(
            project_root=root,
            env=cargo_plan.environment,
            target_triple=target_triple,
            cargo_command=cargo_plan.command,
            cargo_plan=cargo_plan,
        )
    transform = (
        RuntimePublicationTransform.WASM_STATICLIB
        if target_is_wasm
        else RuntimePublicationTransform.NATIVE_STATICLIB
    )
    member = RuntimeBuildMemberPlan(
        kind="staticlib",
        resolved_rustflags=tuple(projection.rustflags(cargo_plan.rustflags)),
        link_args=(),
        publication=RuntimePublicationAction(
            transform,
            cargo_plan.preserve_debug_for_profile(cargo_profile),
            None
            if target_is_wasm
            else capture_runtime_publication_executor(root, transform),
        ),
    )
    return _resolve_runtime_build_family_identities(
        sources=_capture_declared_sources(root, source_paths),
        toolchain_manifest=manifest,
        target_triple=logical_target,
        common_config={
            "cargo_profile": cargo_profile,
            "target_triple": logical_target,
            "runtime_features": ["molt-stdlib-c"],
            "producer_artifact_selection": "molt.stdlib-c-archive.v1",
            "cargo_command": projection.rustflags(cargo_plan.partition_command()[0]),
            "ambient_c_build_environment": _ambient_c_build_environment(cargo_plan),
            "environment": _runtime_build_environment_identity(
                cargo_plan, cargo_profile=cargo_profile
            ),
            "build_script_environment": {
                "schema": STDLIB_C_BUILD_SCRIPT_SCHEMA,
                WASI_C_ABI_PLAN_ENV: _wasi_c_abi_environment_identity(
                    cargo_plan.environment, logical_target
                ),
                **inputs,
            },
        },
        members=(member,),
    )[0]


def resolve_wasm_cpython_abi_build_identity(
    project_root: Path,
    *,
    env: Mapping[str, str],
    cargo_profile: str,
    target_triple: str,
    cargo_command: Sequence[str],
    artifact_selection: RuntimeArtifactSelection,
    wasi_sysroot: Path,
    cargo_plan: RuntimeCargoPlan | None = None,
) -> RuntimeBuildIdentity:
    """Resolve the exact standalone CPython-ABI WASM staticlib identity."""

    root = project_root.resolve(strict=False)
    plan = _plan_for_capture(
        root,
        env=env,
        cargo_command=cargo_command,
        target_triple=target_triple,
        cargo_plan=cargo_plan,
    )
    env = plan.environment
    cargo_command = plan.command
    sources = _capture_declared_sources(root, wasm_cpython_abi_source_paths(root))
    toolchain_manifest = provision_wasm_cpython_abi_toolchain_content_manifest(
        project_root=root,
        env=env,
        cargo_plan=plan,
        target_triple=target_triple,
        wasi_sysroot=wasi_sysroot,
    )
    _verify_plan_toolchain_manifest(plan, toolchain_manifest)
    if not cargo_command:
        raise ValueError("CPython ABI Cargo command is empty")
    flag_projection = _RuntimeFlagProjection.capture(
        (
            *plan.logical_paths,
            ("source", root),
            ("wasi-sysroot", wasi_sysroot),
        ),
        cargo_plan=plan,
    )
    member = RuntimeBuildMemberPlan(
        kind="staticlib",
        resolved_rustflags=tuple(flag_projection.rustflags(plan.rustflags)),
        link_args=(),
        publication=RuntimePublicationAction(
            RuntimePublicationTransform.WASM_STATICLIB,
            plan.preserve_debug_for_profile(cargo_profile),
            None,
        ),
    )
    identity = _resolve_runtime_build_family_identities(
        sources=sources,
        toolchain_manifest=toolchain_manifest,
        target_triple=target_triple,
        common_config={
            "cargo_profile": cargo_profile,
            "target_triple": target_triple,
            "runtime_features": ["molt-cpython-abi-static-link"],
            "producer_artifact_selection": artifact_selection.source_identity,
            "cargo_command": flag_projection.rustflags(plan.partition_command()[0]),
            "ambient_c_build_environment": _ambient_c_build_environment(plan),
            "environment": _runtime_build_environment_identity(
                plan,
                cargo_profile=cargo_profile,
            ),
            "build_script_environment": {
                "schema": "molt.cpython-abi-build-script-environment.v4",
                WASI_C_ABI_PLAN_ENV: _wasi_c_abi_environment_identity(
                    env, target_triple
                ),
            },
        },
        members=(member,),
    )
    return identity[0]


def resolve_wasm_runtime_build_family_identities(
    project_root: Path,
    *,
    env: Mapping[str, str],
    cargo_profile: str,
    target_triple: str,
    runtime_features: tuple[str, ...],
    cargo_command: Sequence[str],
    producer_artifact_selection: RuntimeArtifactSelection,
    members: Sequence[RuntimeBuildMemberPlan],
    cargo_plan: RuntimeCargoPlan | None = None,
    input_observation: RuntimeBuildInputCapture | None = None,
) -> tuple[RuntimeBuildIdentity, ...]:
    root = project_root.resolve(strict=False)
    plan = _plan_for_capture(
        root,
        env=env,
        cargo_command=cargo_command,
        target_triple=target_triple,
        cargo_plan=cargo_plan,
    )
    c_abi = plan.wasi_c_abi
    if c_abi is None:
        raise ValueError("runtime WASM family has no admitted SDK")
    wasi_sysroot, wasm_linker = c_abi.sysroot, c_abi.linker
    long_double_archive, builtins_archive = (
        c_abi.path("long_double"),
        c_abi.path("compiler_rt"),
    )
    wasi_libc_archive = c_abi.path("libc")
    env = plan.environment
    cargo_command = plan.command
    source_roots = runtime_source_roots(root, runtime_features)
    if input_observation is None:
        sources = _capture_runtime_build_sources(root, source_roots)
    else:
        input_observation.source_roots = tuple(source_roots)
        sources = input_observation.capture(source_roots, require_all=False)
    toolchain_manifest = provision_wasm_runtime_toolchain_content_manifest(
        project_root=root,
        env=env,
        cargo_plan=plan,
        target_triple=target_triple,
    )
    _verify_plan_toolchain_manifest(plan, toolchain_manifest)
    flag_projection = _RuntimeFlagProjection.capture(
        (
            *plan.logical_paths,
            ("wasi-sysroot", wasi_sysroot),
            ("tool/wasm-ld", wasm_linker),
            ("archive/wasi-long-double", long_double_archive),
            ("archive/clang-rt-builtins", builtins_archive),
            ("archive/wasi-libc", wasi_libc_archive),
        ),
        cargo_plan=plan,
    )
    compile_command, cargo_link_args = plan.partition_command()
    canonical_members = tuple(
        RuntimeBuildMemberPlan(
            kind=member.kind,
            resolved_rustflags=tuple(
                flag_projection.rustflags(member.resolved_rustflags)
            ),
            link_args=tuple(
                flag_projection.link_args(
                    (
                        *member.link_args,
                        *(cargo_link_args if member.kind == "shared" else ()),
                    )
                )
            ),
            publication=member.publication,
        )
        for member in members
    )
    return _resolve_runtime_build_family_identities(
        sources=sources,
        toolchain_manifest=toolchain_manifest,
        target_triple=target_triple,
        common_config={
            "cargo_profile": cargo_profile,
            "target_triple": target_triple,
            "runtime_features": sorted(set(runtime_features)),
            "producer_artifact_selection": (
                producer_artifact_selection.source_identity
            ),
            "cargo_command": flag_projection.prepend_root("source", root).rustflags(
                compile_command
            ),
            "base_rustflags": flag_projection.rustflags(plan.rustflags),
            "ambient_c_build_environment": _ambient_c_build_environment(plan),
            "environment": _runtime_build_environment_identity(
                plan,
                cargo_profile=cargo_profile,
            ),
            "build_script_environment": _runtime_build_script_environment_identity(
                env,
                target_triple=target_triple,
            ),
        },
        members=canonical_members,
    )
