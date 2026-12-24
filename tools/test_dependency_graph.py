#!/usr/bin/env python3
"""Landing test selection from the repository's dependency facts.

A changed file selects its direct test readers for presubmit and every
dependent test for postsubmit. The dependency relation is derived from the
tracked sources, never restated by hand:

* Python imports. Every ``import`` and ``from`` statement of a tracked module,
  at any scope except an ``if TYPE_CHECKING:`` body, plus literal
  ``importlib.import_module``/``__import__`` names and dotted string literals
  that name a local module (monkeypatch targets, import helpers). Importing a
  module executes its parent packages, so their ``__init__`` files count too.
  Re-exported objects retain their defining module and inherited methods.
  Type-only declarations can identify a lazy export without running the import.
* Repository paths. String literals and constant path joins (``ROOT / "a" /
  "b"``, ``os.path.join``, ``joinpath``, ``Path(...)``, f-string prefixes) that
  name a repository file (even absent) or a tracked subdirectory, read from the
  repository root or from the module's directory or one of its ancestors. A
  named ``.py`` file executes (``import_file``, ``python tools/x.py``); any
  other named file or directory is data, and a directory stands for every file
  under it.
* The pytest harness. A test depends on the ``conftest.py`` files above it: on
  their module-level code, their hooks, their autouse fixtures and the fixtures
  the test requests by name, closed over fixture parameters and the module
  functions those bodies reference. It also depends on ``pyproject.toml``,
  whose pytest configuration every run reads, and on the plugins it loads
  with ``-p``.
* Generator provenance (``tools/generator_manifest.toml``). A generator's
  ``sync_test`` executes the generator. The always gate ``tools/generators.py
  check`` re-renders every reproducible check-mode generator, so a committed
  output that its sources would change is stale and fails there; readers of a
  fresh output are selected by the output's own edit. A generator outside that
  gate (no check mode, discovery only, or host input) gives each fixed output an
  execution edge to its generator, so its sources select the output's readers.

Prior art: Pants dependency inference (imports, string "assets", conftest
files), Bazel ``rdeps(universe, set)``, Buck2's target determinator and
pytest-testmon's dependency-keyed selection. Facts are cached by Git blob id,
the content address Bazel and Buck2 use for action inputs, so a landing parses
only the blobs it has not seen.
"""

from __future__ import annotations

import argparse
import ast
import hashlib
import json
import os
import re
import sys
import threading
import time
import tomllib
import weakref
from collections.abc import Callable, Iterable, Iterator, Mapping
from contextlib import contextmanager
from dataclasses import dataclass, field
from pathlib import Path, PurePosixPath
from typing import assert_never

_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

ROOT = bind_repository_imports(__file__)

from tools.command_execution import CommandExecutor  # noqa: E402
from tools.dirty_tree_policy import is_ignored  # noqa: E402
from tools.molt_dev_policy import LandingMode  # noqa: E402

_COMMANDS = CommandExecutor.for_file(__file__, stem="MOLT_DEV")

# Bump when the extracted facts change shape or meaning; cached facts of an
# older scanner are never reused.
SCANNER_VERSION = 10
CACHE_SCHEMA = f"molt.test-dependency-facts.v{SCANNER_VERSION}"
_DYNAMIC_FIXTURE = "<dynamic-fixture>"
GENERATOR_MANIFEST = "tools/generator_manifest.toml"
PYPROJECT = "pyproject.toml"
PROOF_PLAN = "tools/proof_plan.toml"
# pyproject's pytest ``pythonpath`` order: ``src`` first, then the root.
_IMPORT_ROOTS = ("src", "")
# Programs compiled by Molt, not modules any host process imports. Tests name
# them by path, which the data edges cover.
_UNSCANNED_PREFIXES = ("tests/differential/",)
_TEST_EXCLUDED_PREFIXES = ("tests/differential/", "tests/compliance/")
_MAX_LITERAL = 300
_DOTTED = re.compile(r"[A-Za-z_][A-Za-z0-9_]*(?:\.[A-Za-z_][A-Za-z0-9_]*)+")
_IDENTIFIER = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")
_GLOB_OR_FORMAT = re.compile(r"[*?\[{]")
_PATH_CALLS = frozenset({"Path", "PurePath", "PurePosixPath", "PureWindowsPath"})
_IMPORT_CALLS = frozenset({"import_module", "__import__", "find_spec"})

OBSERVED_SCHEMA = "molt.test-observed-inputs.v1"
OBSERVED_CONTEXT_OPTION = "--molt-observed-context"
OBSERVED_PLUGIN = "tests.observed_inputs"
GUEST_INPUT_PREFIXES = ("runtime/", "src/molt/stdlib/", "tests/differential/")


def observation_context(tree: RepositoryTree, commands: Iterable[Mapping]) -> str:
    """Bind observations to host code, configuration and the launch environment.

    Guest sources remain inputs of individual tests. Any host-code change
    invalidates this refinement, including helpers, fixtures and this recorder.
    The test-environment authority owns environment and interpreter identity.
    The controller passes this key through pytest's guard re-exec and xdist.
    """
    from tools.test_environment_identity import environment_identity

    sources = {
        path: oid
        for path, oid in tree.blobs.items()
        if not path.startswith(GUEST_INPUT_PREFIXES)
        and (
            path.endswith((".py", ".toml", ".lock"))
            or path.startswith("config/")
            or path == ".python-version"
        )
    }
    return hashlib.sha256(
        json.dumps(
            {
                "schema": OBSERVED_SCHEMA,
                "sources": sources,
                "commands": list(commands),
                "environment": environment_identity(cwd=str(tree.root)),
            },
            sort_keys=True,
            separators=(",", ":"),
            allow_nan=False,
        ).encode("ascii")
    ).hexdigest()


def observation_directory(context: str) -> Path:
    if not re.fullmatch(r"[0-9a-f]{64}", context):
        raise ValueError("observed test context must be a SHA-256 request key")
    return default_cache_path().parent / OBSERVED_SCHEMA / context


def _observation_path(directory: Path, key: str) -> Path:
    return directory / (hashlib.sha256(key.encode()).hexdigest() + ".json")


def _read_observation(directory: Path, key: str) -> dict | None:
    path = _observation_path(directory, key)
    try:
        metadata = path.lstat()
        value = json.loads(path.read_bytes())
    except (OSError, ValueError):
        return None
    if not isinstance(value, dict) or value.get("schema") != OBSERVED_SCHEMA:
        return None
    if value.get("key") != key:
        return None
    from molt.cache_eviction import refresh_cache_entry_recency

    refresh_cache_entry_recency(path, cache_root=directory.parent, observed=metadata)
    return value


def _write_observation(directory: Path, key: str, value: Mapping) -> None:
    from molt.file_publication import atomic_write_bytes

    directory.mkdir(parents=True, exist_ok=True)
    atomic_write_bytes(
        _observation_path(directory, key),
        json.dumps(
            {"schema": OBSERVED_SCHEMA, "key": key, **value}, sort_keys=True
        ).encode(),
    )


def observed_test_targets(commands: Iterable[Mapping]) -> frozenset[str]:
    """Only proof cohorts whose owning command opts into this qualified reader."""
    return frozenset(
        target
        for command in commands
        if command.get("pytest_observed_inputs") is True
        for target in command.get("pytest", ())
    )


class ObservedTestInputs:
    """A complete collection inventory plus conservative per-node read records.

    Missing, failed, opaque or malformed observations retain their node. They
    are never passing verdicts. Only data edges may be refined; host imports,
    test edits and their harness are never narrowed by observations.
    """

    def __init__(
        self,
        directory: Path,
        *,
        targets: frozenset[str] | None = None,
        guest_only: bool = False,
        current_inputs: Mapping[str, str] | None = None,
    ) -> None:
        self.directory = directory
        self.targets = targets
        self.guest_only = guest_only
        self.current_inputs = current_inputs

    def refines(self, path: str) -> bool:
        return not self.guest_only or path.startswith(GUEST_INPUT_PREFIXES)

    def readers(
        self, test: str, changed: Iterable[str], *, retain_unknown: bool = True
    ) -> tuple[str, ...]:
        if self.targets is not None and test not in self.targets:
            return (test,) if retain_unknown else ()
        inventory = _read_observation(self.directory, test)
        nodes = None if inventory is None else inventory.get("nodes")
        if (
            not isinstance(nodes, list)
            or not nodes
            or any(
                not isinstance(node, str) or not node.startswith(test + "::")
                for node in nodes
            )
        ):
            return (test,) if retain_unknown else ()
        changed = frozenset(changed)
        parents = {
            str(parent) for path in changed for parent in PurePosixPath(path).parents
        }

        def paths(record):
            if not isinstance(record, dict) or any(
                not isinstance(record.get(key), list)
                or any(not isinstance(path, str) for path in record[key])
                for key in ("files", "directories")
            ):
                return None
            return frozenset(record["files"]), frozenset(record["directories"])

        def intersects(values, files, directories):
            return bool(
                files.intersection(values[0]) or directories.intersection(values[1])
            )

        # A partial postsubmit can publish a new inventory while older nodes
        # still have valid read sets. Each immutable snapshot is the sole
        # authority for that capture's guest bytes; missing facts stay unknown.
        snapshots = {}

        def changes(snapshot):
            if self.current_inputs is None:
                return frozenset(), frozenset()
            if not isinstance(snapshot, str):
                return None
            if snapshot not in snapshots:
                record = _read_observation(self.directory, "snapshot:" + snapshot)
                captured = None if record is None else record.get("guest_inputs")
                if (
                    not isinstance(captured, dict)
                    or any(
                        not isinstance(k, str) or not isinstance(v, str)
                        for k, v in captured.items()
                    )
                    or _guest_snapshot(captured) != snapshot
                ):
                    snapshots[snapshot] = None
                else:
                    stale = frozenset(
                        path
                        for path in captured.keys() | self.current_inputs.keys()
                        if path.startswith(GUEST_INPUT_PREFIXES)
                        and captured.get(path) != self.current_inputs.get(path)
                    )
                    snapshots[snapshot] = (
                        stale,
                        frozenset(
                            str(parent)
                            for path in stale
                            for parent in PurePosixPath(path).parents
                        ),
                    )
            return snapshots[snapshot]

        collection = inventory.get("collection")
        shared = paths(collection)
        if shared is not None and intersects(shared, changed, parents):
            return (test,)
        shared_changes = changes(inventory.get("snapshot"))
        shared_complete = (
            shared is not None
            and collection.get("complete") is True
            and (
                self.current_inputs is None
                or collection.get("snapshot") == inventory.get("snapshot")
            )
            and shared_changes is not None
        )
        if shared_complete and intersects(shared, *shared_changes):
            return (test,)
        if not shared_complete and retain_unknown:
            return (test,)
        result = []
        for node in nodes:
            record = _read_observation(self.directory, node)
            used = paths(record)
            # Completeness qualifies absence, never an already observed read.
            if used is not None and intersects(used, changed, parents):
                result.append(node)
                continue
            captured_changes = (
                changes(record.get("snapshot")) if record is not None else None
            )
            if (
                used is not None
                and captured_changes is not None
                and (
                    intersects(used, *captured_changes)
                    or (shared is not None and intersects(shared, *captured_changes))
                )
            ):
                # Current collection inputs are part of every node's premise,
                # including a node retained from a prior capture generation.
                result.append(node)
            elif retain_unknown and (
                not shared_complete
                or record is None
                or record.get("complete") is not True
                or used is None
                or captured_changes is None
            ):
                result.append(node)
        return tuple(result)


def _guest_snapshot(inputs: Mapping[str, str]) -> str:
    return hashlib.sha256(json.dumps(dict(inputs), sort_keys=True).encode()).hexdigest()


class TestInputRecorder:
    """Postsubmit observation of I/O and canonical cached-input use reports.

    No Python call tracing is needed. New threads receive a one-shot ownership
    callback; existing background observers are excluded. Unobserved children,
    escaping threads and network activity leave the node opaque and selected.
    """

    def __init__(self, root: Path, context: str) -> None:
        self.root = root.resolve()
        self.prefix = str(self.root) + os.sep
        self.directory = observation_directory(context)
        from molt.build_record import trim_if_due

        self.directory.parent.mkdir(parents=True, exist_ok=True)
        trim_if_due(self.directory.parent)
        guest_inputs = {
            path: blob
            for path, blob in RepositoryTree.from_worktree(self.root).blobs.items()
            if path.startswith(GUEST_INPUT_PREFIXES)
        }
        self.snapshot = _guest_snapshot(guest_inputs)
        _write_observation(
            self.directory,
            "snapshot:" + self.snapshot,
            {"guest_inputs": guest_inputs},
        )
        self.cwd = os.getcwd()
        self.node: str | None = None
        self.reads: set[str] = set()
        self.directories: set[str] = set()
        self.threads: set[int] = set()
        self.complete = True
        self._busy = threading.local()
        self._previous_thread_profile = None
        self._profile_callback = self._thread_enter
        self._started = weakref.WeakKeyDictionary()
        self._epoch = object()
        self._thread_start = None
        self._start_wrapper = None
        sys.addaudithook(self._audit)

    def inventory(self, nodeids: Iterable[str], whole_files: Iterable[str]) -> None:
        groups: dict[str, list[str]] = {}
        for node in nodeids:
            groups.setdefault(node.partition("::")[0], []).append(node)
        for test in whole_files:
            if test in groups:
                _write_observation(
                    self.directory,
                    test,
                    {
                        "nodes": sorted(set(groups[test])),
                        "snapshot": self.snapshot,
                        "collection": _read_observation(
                            self.directory, "collection:" + test
                        ),
                    },
                )

    def add_reads(self, record: Mapping) -> None:
        self.reads.update(record["files"])
        self.directories.update(record["directories"])
        self.complete = self.complete and record["complete"]

    @contextmanager
    def fixture_reads(self):
        """Attribute cached fixtures to every later consumer, including nesting."""
        prior = self.reads, self.directories, self.complete
        self.reads, self.directories, self.complete = set(), set(), True
        captured = {}
        try:
            yield captured
        finally:
            captured.update(
                files=self.reads, directories=self.directories, complete=self.complete
            )
            self.reads, self.directories, self.complete = prior
            self.add_reads(captured)

    def _relative(self, value: object) -> str | None:
        if not isinstance(value, (str, bytes, os.PathLike)):
            return None
        try:
            raw = os.fsdecode(value)
            absolute = os.path.normpath(os.path.join(self.cwd, raw))
            if absolute == str(self.root):
                return "."
            if absolute.startswith(self.prefix):
                return Path(absolute).relative_to(self.root).as_posix()
        except (OSError, ValueError, TypeError):
            pass
        return None

    def _thread_enter(self, frame, event, argument):
        # Disable profiling at the first event, before executing the thread's
        # body. The weak ownership map neither retains threads nor changes GC.
        sys.setprofile(None)
        if self._started.get(threading.current_thread()) is self._epoch:
            self.threads.add(threading.get_ident())

    def _audit(self, event: str, args: tuple) -> None:
        if (
            self.node is None
            or threading.get_ident() not in self.threads
            or getattr(self._busy, "active", False)
        ):
            return
        self._busy.active = True
        try:
            if event in {
                "subprocess.Popen",
                "os.system",
                "os.fork",
                "os.forkpty",
                "os.posix_spawn",
                "os.exec",
                "os.chdir",
            } or event.startswith("socket."):
                self.complete = False
            elif event == "molt.input_use" and len(args) == 2:
                kind, value = args
                path = self._relative(value)
                if path is not None:
                    self.reads.add(path)
                    if kind in {"directory", "probe"}:
                        self.directories.add(path)
            elif event in {"open", "os.listdir", "os.scandir"} and args:
                path = self._relative(args[0])
                if path is not None:
                    if event == "open":
                        self.reads.add(path)
                    else:
                        self.directories.add(path or ".")
        finally:
            self._busy.active = False

    def start(self, nodeid: str) -> None:
        self.node = nodeid
        self.cwd = os.getcwd()
        self.reads, self.directories = set(), set()
        self.threads = {threading.get_ident()}
        self.complete = not any(thread.is_alive() for thread in self._started)
        self._epoch = object()
        self._previous_thread_profile = threading.getprofile()
        if self._previous_thread_profile is not None:
            self.complete = False
            return
        self._thread_start = threading.Thread.start

        def start_thread(thread, *args, **kwargs):
            if threading.get_ident() in self.threads:
                self._started[thread] = self._epoch
            return self._thread_start(thread, *args, **kwargs)

        self._start_wrapper = start_thread
        threading.Thread.start = start_thread
        threading.setprofile(self._profile_callback)

    def finish(self) -> dict:
        node = self.node
        if threading.getprofile() is self._profile_callback:
            threading.setprofile(self._previous_thread_profile)
        else:
            self.complete = False
        if threading.Thread.start is self._start_wrapper:
            threading.Thread.start = self._thread_start
        elif self._start_wrapper is not None:
            self.complete = False
        if any(thread.is_alive() for thread in self._started):
            self.complete = False
        self._start_wrapper = None
        self.node = None
        record = {
            "complete": self.complete,
            "snapshot": self.snapshot,
            "files": sorted(self.reads),
            "directories": sorted(self.directories),
        }
        if node is not None:
            _write_observation(self.directory, node, record)
        return record


# --------------------------------------------------------------------------
# Repository snapshot
# --------------------------------------------------------------------------


def _git_blob_id(content: bytes) -> str:
    return hashlib.sha1(b"blob %d\0" % len(content) + content).hexdigest()


def _worktree_blob(path: Path, *, symlink: bool) -> bytes:
    if symlink:
        return os.fsencode(os.readlink(path))
    from molt.toolchain_identity import open_stable_regular_file

    with open_stable_regular_file(path, label="worktree blob") as opened:
        return opened.stream.read()


@dataclass(frozen=True)
class RepositoryTree:
    """The tracked files of one source state and their Git blob ids.

    ``commit`` names an immutable tree, read through Git objects. Without it
    the tree is the working copy: the index plus modified and untracked files,
    read from disk, so a local selection sees uncommitted edits.
    """

    root: Path
    blobs: Mapping[str, str]
    commit: str | None = None
    symlinks: frozenset[str] = frozenset()

    @staticmethod
    def from_commit(root: Path, commit: str) -> RepositoryTree:
        listing = _git(root, ["ls-tree", "-r", "-z", "--full-tree", commit])
        blobs: dict[str, str] = {}
        symlinks: set[str] = set()
        for record in listing.split("\0"):
            if not record:
                continue
            meta, _, path = record.partition("\t")
            mode, kind, oid = meta.split(" ")
            if kind == "blob":
                blobs[path] = oid
                if mode == "120000":
                    symlinks.add(path)
        return RepositoryTree(root, blobs, commit, frozenset(symlinks))

    @staticmethod
    def from_worktree(root: Path) -> RepositoryTree:
        blobs: dict[str, str] = {}
        symlinks: set[str] = set()
        for record in _git(root, ["ls-files", "-s", "-z"]).split("\0"):
            if record:
                meta, _, path = record.partition("\t")
                mode, oid, _stage = meta.split(" ")
                blobs[path] = oid
                if mode == "120000":
                    symlinks.add(path)
        for path in _git(root, ["ls-files", "-d", "-z"]).split("\0"):
            blobs.pop(path, None)
            symlinks.discard(path)
        changed = [
            path
            for path in (
                *_git(root, ["ls-files", "-m", "-z"]).split("\0"),
                *_git(root, ["ls-files", "-o", "--exclude-standard", "-z"]).split("\0"),
            )
            if path and ((root / path).is_symlink() or (root / path).is_file())
        ]
        for path in changed:
            link = (root / path).is_symlink()
            if link:
                symlinks.add(path)
            else:
                symlinks.discard(path)
            blobs[path] = _git_blob_id(_worktree_blob(root / path, symlink=link))
        return RepositoryTree(root, blobs, symlinks=frozenset(symlinks))

    def read(self, paths: Iterable[str]) -> dict[str, bytes]:
        paths = list(paths)
        if not paths:
            return {}
        if self.commit is None:
            return {
                path: _worktree_blob(self.root / path, symlink=path in self.symlinks)
                for path in paths
            }
        request = "".join(f"{self.blobs[path]}\n" for path in paths).encode()
        result = _COMMANDS.run(
            ["git", "-C", str(self.root), "cat-file", "--batch"],
            input=request,
            capture_output=True,
            check=True,
        )
        data: bytes = result.stdout
        contents: dict[str, bytes] = {}
        offset = 0
        for path in paths:
            header_end = data.index(b"\n", offset)
            oid, kind, size = data[offset:header_end].split(b" ")
            if kind != b"blob" or oid.decode() != self.blobs[path]:
                raise RuntimeError(f"git cat-file returned {oid!r} for {path}")
            start = header_end + 1
            end = start + int(size)
            contents[path] = data[start:end]
            offset = end + 1
        return contents


def _git(root: Path, arguments: list[str]) -> str:
    result = _COMMANDS.run(
        ["git", "-C", str(root), *arguments],
        capture_output=True,
        check=True,
        text=True,
        encoding="utf-8",
    )
    return result.stdout


# --------------------------------------------------------------------------
# Source facts: what one blob says, independent of where it sits
# --------------------------------------------------------------------------

# Facts of one scope: imports (level, module, names, bound names), path-like
# literals and dotted names, requested fixture names, referenced module
# functions, ``name.attr`` reads (``attrs``) and every other use of a name
# (``opaque``: a value, a store, ``global``), for module-attribute precision.
_Scope = dict[str, list]


def _empty_scope() -> _Scope:
    return {
        "imports": [],
        "literals": [],
        "names": [],
        "labels": [],
        "refs": [],
        "attrs": [],
        "opaque": [],
    }


# A folded path is (anchor, suffix). The anchor is ``FILE`` for the module's
# own file, ``k >= 0`` for its k-th ancestor directory (0: its directory), or
# ``UNKNOWN`` for a root the source does not show (a parameter, ``tmp_path``,
# an imported constant). Resolution tries an unknown root at the repository
# root and at each of the module's ancestors.
FILE = "file"
UNKNOWN = "?"
# A join onto an unknown root (``tmp_path / "src/molt"``). Tests build fake
# trees that mirror the repository's layout, so such a join names a tracked
# file only; it never stands for a whole tracked directory.
JOINED = "~"
_Folded = tuple[str | int, str]
_PASSTHROUGH = frozenset({"resolve", "absolute", "expanduser", "abspath", "realpath"})


def _join(left: _Folded, right: str) -> _Folded:
    anchor, suffix = left
    if anchor == FILE:
        # ``Path(__file__) / "x"`` is not a path; treat the root as unknown.
        anchor, suffix = UNKNOWN, ""
    return anchor, f"{suffix}/{right}" if suffix else right


def _up(folded: _Folded, levels: int) -> _Folded | None:
    anchor, suffix = folded
    if anchor == FILE and not suffix:
        return 0 + levels - 1, ""
    if isinstance(anchor, int) and not suffix:
        return anchor + levels, ""
    return None


def _fold_path(
    node: ast.AST, env: Mapping[str, ast.expr], seen: frozenset[str] = frozenset()
) -> _Folded | None:
    """Fold a path expression to its anchor and constant suffix, if it has one."""
    if isinstance(node, ast.Constant):
        return (UNKNOWN, node.value) if isinstance(node.value, str) else None
    if isinstance(node, ast.Name):
        if node.id == "__file__":
            return FILE, ""
        if node.id in env and node.id not in seen:
            return _fold_path(env[node.id], env, seen | {node.id})
        return UNKNOWN, ""
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Div):
        # Any root the source does not show (``self.root``, ``root()``) is
        # an unknown root, not a reason to drop the constant suffix.
        left = _fold_path(node.left, env, seen) or (UNKNOWN, "")
        right = _fold_path(node.right, env, seen)
        if right is None or right[0] != UNKNOWN or not right[1]:
            return None
        return _join(left, right[1])
    if isinstance(node, ast.Attribute):
        base = _fold_path(node.value, env, seen)
        if base is not None and node.attr == "parent":
            return _up(base, 1)
        return None
    if (
        isinstance(node, ast.Subscript)
        and isinstance(node.value, ast.Attribute)
        and node.value.attr == "parents"
        and isinstance(node.slice, ast.Constant)
        and isinstance(node.slice.value, int)
    ):
        base = _fold_path(node.value.value, env, seen)
        return _up(base, node.slice.value + 1) if base is not None else None
    if isinstance(node, ast.JoinedStr):
        prefix = ""
        for value in node.values:
            if isinstance(value, ast.Constant) and isinstance(value.value, str):
                prefix += value.value
            else:
                break
        # Only the directory part before the first formatted value is known.
        directory = prefix.rpartition("/")[0]
        return (UNKNOWN, directory) if directory else None
    if isinstance(node, ast.Call):
        func = node.func
        name = (
            func.id
            if isinstance(func, ast.Name)
            else func.attr
            if isinstance(func, ast.Attribute)
            else ""
        )
        if name in _PASSTHROUGH:
            target = (
                node.args[0]
                if node.args
                else func.value
                if isinstance(func, ast.Attribute)
                else None
            )
            return _fold_path(target, env, seen) if target is not None else None
        if name == "dirname" and len(node.args) == 1:
            base = _fold_path(node.args[0], env, seen)
            return _up(base, 1) if base is not None else None
        if name in _PATH_CALLS or name in {"join", "joinpath"}:
            folded: _Folded | None = None
            if name == "joinpath" and isinstance(func, ast.Attribute):
                folded = _fold_path(func.value, env, seen)
            for argument in node.args:
                part = _fold_path(argument, env, seen)
                if part is None:
                    if folded is not None:
                        return None
                    part = (UNKNOWN, "")
                if folded is None:
                    folded = part
                elif part[0] == UNKNOWN and part[1]:
                    folded = _join(folded, part[1])
                elif part[1] or part[0] != UNKNOWN:
                    return None
            return folded
    return None


def _is_type_checking(test: ast.expr) -> bool:
    return (isinstance(test, ast.Name) and test.id == "TYPE_CHECKING") or (
        isinstance(test, ast.Attribute) and test.attr == "TYPE_CHECKING"
    )


def _fixture_decorator(decorator: ast.expr) -> tuple[bool, str | None] | None:
    """``(autouse, name)`` when ``decorator`` declares a pytest fixture."""
    call = decorator if isinstance(decorator, ast.Call) else None
    target = call.func if call is not None else decorator
    name = (
        target.attr
        if isinstance(target, ast.Attribute)
        else target.id
        if isinstance(target, ast.Name)
        else ""
    )
    if name != "fixture":
        return None
    autouse = False
    alias = None
    for keyword in call.keywords if call is not None else ():
        if keyword.arg == "autouse" and isinstance(keyword.value, ast.Constant):
            autouse = bool(keyword.value.value)
        if keyword.arg == "name" and isinstance(keyword.value, ast.Constant):
            alias = str(keyword.value.value)
    return autouse, alias


class _FactCollector(ast.NodeVisitor):
    def __init__(self) -> None:
        self.scopes: dict[str, _Scope] = {"": _empty_scope()}
        self.fixtures: dict[str, dict] = {}
        self.functions: set[str] = set()
        # Module-level single-name assignments, for ``ROOT / "x"`` folding.
        self.env: dict[str, ast.expr] = {}
        # Path constants a module defines; each use site records the read.
        self._definitions: set[int] = set()
        self._scope = ""

    def _current(self) -> _Scope:
        return self.scopes.setdefault(self._scope, _empty_scope())

    def visit_Module(self, node: ast.Module) -> None:
        for statement in node.body:
            if isinstance(statement, (ast.FunctionDef, ast.AsyncFunctionDef)):
                self.functions.add(statement.name)
            elif (
                isinstance(statement, ast.Assign)
                and len(statement.targets) == 1
                and isinstance(statement.targets[0], ast.Name)
            ):
                self._define(statement.targets[0].id, statement.value)
            elif (
                isinstance(statement, ast.AnnAssign)
                and isinstance(statement.target, ast.Name)
                and statement.value is not None
            ):
                self._define(statement.target.id, statement.value)
        for statement in node.body:
            if isinstance(statement, (ast.FunctionDef, ast.AsyncFunctionDef)):
                self._scope = statement.name
                for decorator in statement.decorator_list:
                    declared = _fixture_decorator(decorator)
                    if declared is not None:
                        autouse, alias = declared
                        self.fixtures[alias or statement.name] = {
                            "autouse": autouse,
                            "scope": statement.name,
                        }
                self.visit(statement)
                self._scope = ""
            else:
                self.visit(statement)

    def _define(self, name: str, value: ast.expr) -> None:
        if name in self.env:
            return
        self.env[name] = value
        if (
            isinstance(value, (ast.BinOp, ast.Call))
            and _fold_path(value, {}) is not None
        ):
            # ``ROOT = Path(__file__).parents[1]`` or ``DATA = ROOT / "x"``:
            # a root to join onto, read where the module uses it.
            self._definitions.add(id(value))

    def _is_path_name(self, node: ast.expr) -> bool:
        return isinstance(node, ast.Name) and node.id in self.env

    def visit_Attribute(self, node: ast.Attribute) -> None:
        # A fixture lookup taken as a value may be called under an alias.
        if node.attr in {"getfixturevalue", "usefixtures"}:
            self._current()["names"].append(_DYNAMIC_FIXTURE)
        if isinstance(node.value, ast.Name) and isinstance(node.ctx, ast.Load):
            # A plain read or call of one attribute: the only use that lets an
            # imported module bind just that attribute's node.
            self._current()["attrs"].append(f"{node.value.id}.{node.attr}")
            self._name_effects(node.value)
            return
        self.visit(node.value)

    def visit_Name(self, node: ast.Name) -> None:
        self._current()["opaque"].append(node.id)
        self._name_effects(node)

    def visit_Global(self, node: ast.Global) -> None:
        self._current()["opaque"].extend(node.names)

    def visit_Nonlocal(self, node: ast.Nonlocal) -> None:
        self._current()["opaque"].extend(node.names)

    def _name_effects(self, node: ast.Name) -> None:
        if node.id in {"getfixturevalue", "usefixtures"}:
            self._current()["names"].append(_DYNAMIC_FIXTURE)
        if node.id in self.functions:
            self._current()["refs"].append(node.id)
        if isinstance(node.ctx, ast.Load) and node.id in self.env:
            value = self.env[node.id]
            if id(value) in self._definitions:
                self._record(_fold_path(value, self.env))

    def visit_If(self, node: ast.If) -> None:
        if _is_type_checking(node.test):
            for statement in node.orelse:
                self.visit(statement)
            return
        self.generic_visit(node)

    def visit_Import(self, node: ast.Import) -> None:
        for alias in node.names:
            # ``import a.b`` binds ``a``, not the module it imports: no alias.
            bound = alias.asname or ("" if "." in alias.name else alias.name)
            self._current()["imports"].append([0, alias.name, [], [bound]])

    def visit_ImportFrom(self, node: ast.ImportFrom) -> None:
        self._current()["imports"].append(
            [
                node.level,
                node.module or "",
                [alias.name for alias in node.names],
                [alias.asname or alias.name for alias in node.names],
            ]
        )

    def _arguments(self, node: ast.arguments) -> None:
        names = self._current()["names"]
        for argument in (*node.posonlyargs, *node.args, *node.kwonlyargs):
            names.append(argument.arg)

    def visit_FunctionDef(self, node: ast.FunctionDef) -> None:
        self._arguments(node.args)
        self.generic_visit(node)

    def visit_AsyncFunctionDef(self, node: ast.AsyncFunctionDef) -> None:
        self._arguments(node.args)
        self.generic_visit(node)

    def visit_Lambda(self, node: ast.Lambda) -> None:
        self._arguments(node.args)
        self.generic_visit(node)

    def visit_Constant(self, node: ast.Constant) -> None:
        value = node.value
        if not isinstance(value, str) or not value or len(value) > _MAX_LITERAL:
            return
        if any(character.isspace() for character in value):
            return
        scope = self._current()
        if _IDENTIFIER.fullmatch(value):
            # A conftest constant naming an opt-in fixture is not a request
            # by every test. Retain possible indirect labels on the test side.
            scope["labels"].append(value)
        elif "/" in value or "." in value:
            scope["literals"].append(f"{UNKNOWN}:{value}")

    def _fold(self, node: ast.AST) -> None:
        if id(node) in self._definitions:
            return
        self._record(
            _fold_path(node, self.env), joined=not isinstance(node, ast.JoinedStr)
        )

    def _record(self, folded: _Folded | None, *, joined: bool = True) -> None:
        if folded is None:
            return
        anchor, suffix = folded
        # A bare constant is recorded by visit_Constant. An anchor alone (a
        # module's directory or an ancestor) is a root to join, not a read.
        if (
            not suffix
            or anchor == FILE
            or (anchor == UNKNOWN and "/" not in suffix)
            or len(suffix) > _MAX_LITERAL
        ):
            return
        if anchor == UNKNOWN and joined:
            anchor = JOINED
        self._current()["literals"].append(f"{anchor}:{suffix}")

    def visit_BinOp(self, node: ast.BinOp) -> None:
        if isinstance(node.op, ast.Div):
            self._fold(node)
            # The chain's inner joins, its constant parts and its root name
            # are parts of the one path the fold recorded, not reads.
            parts: list[ast.expr] = [node.right]
            left: ast.expr = node.left
            while isinstance(left, ast.BinOp) and isinstance(left.op, ast.Div):
                parts.append(left.right)
                left = left.left
            parts.append(left)
            folded = _fold_path(node, self.env) is not None
            for part in parts:
                if not folded or (
                    not isinstance(part, ast.Constant) and not self._is_path_name(part)
                ):
                    self.visit(part)
            return
        self.generic_visit(node)

    def visit_Call(self, node: ast.Call) -> None:
        func = node.func
        name = (
            func.id
            if isinstance(func, ast.Name)
            else func.attr
            if isinstance(func, ast.Attribute)
            else ""
        )
        if (
            name in _IMPORT_CALLS
            and node.args
            and isinstance(node.args[0], ast.Constant)
            and isinstance(node.args[0].value, str)
        ):
            self._current()["imports"].append([0, node.args[0].value, [], [""]])
        if name in {"getfixturevalue", "usefixtures"}:
            names = self._current()["names"]
            if node.keywords or not node.args:
                names.append(_DYNAMIC_FIXTURE)
            for argument in node.args:
                names.append(
                    argument.value
                    if isinstance(argument, ast.Constant)
                    and isinstance(argument.value, str)
                    else _DYNAMIC_FIXTURE
                )
            if isinstance(func, ast.Attribute):
                self.visit(func.value)
            for child in (*node.args, *node.keywords):
                self.visit(child)
            return
        self._fold(node)
        if (name in _PATH_CALLS or name in {"join", "joinpath"}) and _fold_path(
            node, self.env
        ) is not None:
            # As for a ``/`` chain: the parts form the one recorded path.
            if isinstance(func, ast.Attribute) and not self._is_path_name(func.value):
                self.visit(func.value)
            for argument in (*node.args, *(keyword.value for keyword in node.keywords)):
                if not isinstance(argument, ast.Constant) and not self._is_path_name(
                    argument
                ):
                    self.visit(argument)
            return
        self.generic_visit(node)

    def visit_JoinedStr(self, node: ast.JoinedStr) -> None:
        self._fold(node)
        self.generic_visit(node)


def scan_source(content: bytes) -> dict:
    """The dependency facts one Python blob declares, keyed by scope.

    Scope ``""`` is module-level code (classes included); a top-level function
    is its own scope, so a conftest fixture's imports bind only its users.
    A blob that does not parse yields no facts and a recorded error.
    """
    try:
        tree = ast.parse(content)
    except (SyntaxError, ValueError) as exc:
        return {"scopes": {}, "fixtures": {}, "error": f"{type(exc).__name__}: {exc}"}
    collector = _FactCollector()
    collector.visit(tree)
    scopes = {
        name: {key: sorted(set(map(_freeze, values))) for key, values in scope.items()}
        for name, scope in collector.scopes.items()
    }
    for scope in scopes.values():
        scope["imports"] = [list(item) for item in scope["imports"]]
    bindings, dynamic = _module_bindings(tree)
    # A lazy package can declare the owner of a public name under
    # TYPE_CHECKING. These edges are followed only for the requested name.
    owners: dict[str, list[tuple[int, str, str]]] = {}
    bases: dict[str, list[str]] = {}
    for statement in tree.body:
        if isinstance(statement, ast.ClassDef):
            bases[statement.name] = [
                ast.unparse(base.value if isinstance(base, ast.Subscript) else base)
                for base in statement.bases
            ]
        declarations = (
            statement.body
            if dynamic
            and isinstance(statement, ast.If)
            and _is_type_checking(statement.test)
            else [statement]
        )
        for declaration in declarations:
            if isinstance(declaration, ast.ImportFrom):
                for alias in declaration.names:
                    owners.setdefault(alias.asname or alias.name, []).append(
                        (declaration.level, declaration.module or "", alias.name)
                    )
    return {
        "scopes": scopes,
        "fixtures": collector.fixtures,
        "owners": owners,
        "bases": bases,
        "bindings": sorted(bindings),
        "dynamic": dynamic,
    }


def _module_bindings(tree: ast.Module) -> tuple[set[str], bool]:
    """The names a module binds at module level, and whether it may bind
    others at run time (``__getattr__``, ``import *``, ``globals()``,
    ``sys.modules``). An attribute outside the static set keeps the
    whole-module edge, so a name missed here costs precision, never an edge.
    """
    bound: set[str] = set()
    dynamic = False
    pending: list[ast.AST] = list(tree.body)
    while pending:
        node = pending.pop()
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
            bound.add(node.name)
            dynamic = dynamic or node.name == "__getattr__"
            continue
        if isinstance(node, ast.Import):
            bound.update(a.asname or a.name.partition(".")[0] for a in node.names)
            continue
        if isinstance(node, ast.ImportFrom):
            for alias in node.names:
                if alias.name == "*":
                    dynamic = True
                bound.add(alias.asname or alias.name)
            continue
        if isinstance(node, ast.Name) and isinstance(node.ctx, ast.Store):
            bound.add(node.id)
        pending.extend(ast.iter_child_nodes(node))
    for node in ast.walk(tree):
        if (isinstance(node, ast.Name) and node.id == "globals") or (
            isinstance(node, ast.Attribute)
            and node.attr == "modules"
            and isinstance(node.value, ast.Name)
            and node.value.id == "sys"
        ):
            dynamic = True
    return bound, dynamic


def _freeze(value: object) -> object:
    if isinstance(value, list):
        return (value[0], value[1], tuple(value[2]), tuple(value[3]))
    return value


# --------------------------------------------------------------------------
# Fact cache: content-addressed by Git blob id
# --------------------------------------------------------------------------


def default_cache_path() -> Path:
    from molt.default_paths import _default_molt_cache

    return _default_molt_cache() / "test_dependency_graph" / f"{CACHE_SCHEMA}.json"


def _load_cache(path: Path | None) -> dict[str, dict]:
    if path is None:
        return {}
    try:
        payload = json.loads(path.read_bytes())
    except (OSError, ValueError):
        return {}
    if not isinstance(payload, dict) or payload.get("schema") != CACHE_SCHEMA:
        return {}
    facts = payload.get("facts")
    return facts if isinstance(facts, dict) else {}


def _store_cache(path: Path | None, facts: Mapping[str, dict]) -> None:
    if path is None:
        return
    from molt.file_publication import atomic_write_bytes

    path.parent.mkdir(parents=True, exist_ok=True)
    payload = json.dumps(
        {"schema": CACHE_SCHEMA, "facts": facts}, separators=(",", ":")
    )
    atomic_write_bytes(path, payload.encode("utf-8"))


def source_facts(
    tree: RepositoryTree, paths: Iterable[str], *, cache: Path | None
) -> tuple[dict[str, dict], dict[str, float | int]]:
    """Facts for ``paths``, parsing only blobs the cache has not seen.

    The cache keeps exactly the blobs of the latest tree, so it stays bounded
    by one snapshot; another checkout at another commit re-parses only the
    blobs that differ.
    """
    paths = sorted(paths)
    if linked := tree.symlinks.intersection(paths):
        raise ValueError(
            "dependency graph cannot prove linked Python sources: "
            + ", ".join(sorted(linked))
        )
    started = time.perf_counter()
    cached = _load_cache(cache)
    loaded = time.perf_counter()
    misses = sorted({tree.blobs[path] for path in paths} - cached.keys())
    by_oid = {tree.blobs[path]: path for path in paths}
    contents = tree.read(by_oid[oid] for oid in misses)
    fresh = {oid: scan_source(contents[by_oid[oid]]) for oid in misses}
    parsed = time.perf_counter()
    facts = {oid: cached.get(oid) or fresh[oid] for oid in by_oid}
    if fresh or len(cached) != len(facts):
        _store_cache(cache, facts)
    stats: dict[str, float | int] = {
        "python_files": len(paths),
        "parsed_blobs": len(misses),
        "cache_load_seconds": round(loaded - started, 4),
        "parse_seconds": round(parsed - loaded, 4),
    }
    return {path: facts[tree.blobs[path]] for path in paths}, stats


# --------------------------------------------------------------------------
# The graph
# --------------------------------------------------------------------------


_INIT = "#init"


def init_node(path: str) -> str:
    """The node for a module's module-level code alone (a package's init)."""
    return f"{path}{_INIT}"


def function_node(path: str, function: str) -> str:
    """The node for one top-level function and what its body reaches."""
    return f"{path}::{function}"


def node_path(node: str) -> str:
    return node.removesuffix(_INIT).partition("::")[0]


@dataclass(frozen=True)
class ModuleChange:
    """The definitions a module change touches, and whether its import-time
    (module-level) code changed."""

    definitions: frozenset[str]
    import_time: bool
    opt_in_fixture_bodies_only: bool = False
    isolated_test_bodies: bool = False


def _opt_in_fixture(old: ast.stmt, new: ast.stmt) -> bool:
    """Recognize an unchanged, explicitly opt-in pytest fixture declaration."""
    for function in (old, new):
        if not isinstance(function, (ast.FunctionDef, ast.AsyncFunctionDef)):
            return False
        if len(function.decorator_list) != 1:
            return False
        decorator = function.decorator_list[0]
        if isinstance(decorator, ast.Call):
            if decorator.args or any(
                kw.arg != "scope" or not isinstance(kw.value, ast.Constant)
                for kw in decorator.keywords
            ):
                return False
            decorator = decorator.func
        if ast.unparse(decorator) != "pytest.fixture":
            return False
    return True


# Syntax whose value is never callable. A mark called with one positional
# argument and no keyword decorates that argument when it is callable.
_NEVER_CALLABLE = (
    ast.Constant,
    ast.JoinedStr,
    ast.List,
    ast.Tuple,
    ast.Dict,
    ast.Set,
    ast.Compare,
)


def _imports_pytest(statements: Iterable[ast.stmt]) -> bool:
    """Whether a top-level ``import pytest`` is the module's one binding of
    that name, nested scopes included, and the module stores to none of its
    attributes. A star import can bind any name, and so can an except clause
    or a match pattern. A patch of pytest that reaches it another way (an
    alias, ``setattr``, other code) changes every file of the session and is
    not a fact this function reads."""
    bound = [(statement, _bound_names(statement) or ()) for statement in statements]
    bindings = [statement for statement, names in bound if "pytest" in names]

    def rebinds(node: ast.AST) -> bool:
        if isinstance(node, (ast.ExceptHandler, ast.MatchAs, ast.MatchStar)):
            return node.name == "pytest"
        if isinstance(node, ast.MatchMapping):
            return node.rest == "pytest"
        if not isinstance(node, ast.Attribute) or isinstance(node.ctx, ast.Load):
            return False
        while isinstance(node, ast.Attribute):
            node = node.value
        return isinstance(node, ast.Name) and node.id == "pytest"

    return (
        not any("*" in names for _, names in bound)
        and not any(
            rebinds(node) for statement, _ in bound for node in ast.walk(statement)
        )
        and len(bindings) == 1
        and isinstance(bindings[0], ast.Import)
        and any(
            alias.name == "pytest" and alias.asname is None
            for alias in bindings[0].names
        )
    )


def _marks_only(
    function: ast.FunctionDef | ast.AsyncFunctionDef, pytest_imported: bool
) -> bool:
    """Whether each decorator only stores a pytest mark on the function and
    returns that function, so no other code gains its body."""
    for decorator in function.decorator_list:
        mark = decorator.func if isinstance(decorator, ast.Call) else decorator
        if not (
            pytest_imported
            and isinstance(mark, ast.Attribute)
            and isinstance(mark.value, ast.Attribute)
            and mark.value.attr == "mark"
            and isinstance(mark.value.value, ast.Name)
            and mark.value.value.id == "pytest"
        ):
            return False
        if not isinstance(decorator, ast.Call):
            continue
        # An unpacked argument hides how many arguments reach pytest.
        unpacked = any(isinstance(a, ast.Starred) for a in decorator.args) or any(
            keyword.arg is None for keyword in decorator.keywords
        )
        lone = (
            len(decorator.args) == 1
            and not decorator.keywords
            and not isinstance(decorator.args[0], _NEVER_CALLABLE)
        )
        if unpacked or lone:
            return False
    return True


def git_blob_reader(root: Path, revision: str) -> Callable[[str], bytes | None]:
    """Each path's content at ``revision``, or None where it did not exist."""

    def read(path: str) -> bytes | None:
        result = _COMMANDS.run(
            ["git", "-C", str(root), "show", f"{revision}:{path}"],
            capture_output=True,
            check=False,
        )
        return result.stdout if result.returncode == 0 else None

    return read


def _bound_names(statement: ast.stmt) -> set[str] | None:
    """The module names a top-level statement binds, or None when it does
    something else at import time (a call, an assert): an unknown effect."""
    names: set[str] = set()
    for node in ast.walk(statement):
        if isinstance(node, ast.Name) and isinstance(node.ctx, ast.Store):
            names.add(node.id)
        elif isinstance(node, (ast.Import, ast.ImportFrom)):
            names.update(
                (alias.asname or alias.name).partition(".")[0] for alias in node.names
            )
        elif isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
            names.add(node.name)
    if names:
        return names
    # A bare string (a module docstring) binds nothing and does nothing.
    if isinstance(statement, ast.Expr) and isinstance(statement.value, ast.Constant):
        return names
    return None


def changed_module_nodes(
    path: str, before: bytes, after: bytes
) -> "ModuleChange | None":
    """What one Python module's change from ``before`` to ``after`` touches.

    Each top-level definition whose syntax differs is touched, and so is each
    definition that names a module-level binding (an assignment target or an
    import) whose statement differs. ``import_time`` says whether module-level
    code differs at all. Positions, comments and formatting are not syntax.
    None means the change cannot be refined (a module that does not parse, a
    top-level name defined twice, or a changed module-level statement with an
    import-time effect beyond binding names), so the caller keeps the file.
    """

    def split(source: bytes) -> tuple[dict[str, ast.stmt], list[ast.stmt]] | None:
        try:
            tree = ast.parse(source)
        except (SyntaxError, ValueError):
            return None
        definitions: dict[str, ast.stmt] = {}
        rest: list[ast.stmt] = []
        for statement in tree.body:
            if isinstance(
                statement, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)
            ):
                if statement.name in definitions:
                    return None
                definitions[statement.name] = statement
            else:
                rest.append(statement)
        return definitions, rest

    old, new = split(before), split(after)
    if old is None or new is None:
        return None
    touched = {
        name
        for name in old[0].keys() | new[0].keys()
        if name not in old[0]
        or name not in new[0]
        or ast.dump(old[0][name]) != ast.dump(new[0][name])
    }
    old_rest = {ast.dump(statement): statement for statement in old[1]}
    new_rest = {ast.dump(statement): statement for statement in new[1]}
    changed_bindings: set[str] = set()
    for key in old_rest.keys() ^ new_rest.keys():
        bound = _bound_names(old_rest.get(key) or new_rest[key])
        if bound is None:
            return None
        changed_bindings |= bound
    if changed_bindings:
        for name, definition in new[0].items():
            used = {
                node.id for node in ast.walk(definition) if isinstance(node, ast.Name)
            }
            if used & changed_bindings:
                touched.add(name)
    fixtures = PurePosixPath(path).name == "conftest.py"
    tests = is_test_file(path)
    bodies_only = False
    if (fixtures or tests) and touched and old[0].keys() == new[0].keys():

        def skeleton(module: tuple[dict[str, ast.stmt], list[ast.stmt]]) -> list[str]:
            definitions, rest = module
            statements = sorted((*definitions.values(), *rest), key=lambda n: n.lineno)
            return [ast.dump(node) for node in statements]

        # Only erase bodies after checking references on both sides. Any
        # shared setup, signature, decorator or ordering change stays whole,
        # and so does a test under a decorator that is not a pytest mark.
        if tests:
            tests = all(name.startswith("test_") for name in touched) and not any(
                (isinstance(n, ast.Name) and n.id in touched)
                or (isinstance(n, ast.Attribute) and n.attr in touched)
                or (
                    isinstance(n, ast.Constant)
                    and isinstance(n.value, str)
                    and n.value in touched
                )
                for definitions, rest in (old, new)
                for statement in (*definitions.values(), *rest)
                for n in ast.walk(statement)
            )
        imported = tuple(
            _imports_pytest((*definitions.values(), *rest))
            for definitions, rest in (old, new)
        )
        for name in touched:
            left, right = old[0][name], new[0][name]
            if not isinstance(
                left, (ast.FunctionDef, ast.AsyncFunctionDef)
            ) or not isinstance(right, (ast.FunctionDef, ast.AsyncFunctionDef)):
                break
            if fixtures:
                if not _opt_in_fixture(left, right):
                    break
            elif not tests or not (
                _marks_only(left, imported[0]) and _marks_only(right, imported[1])
            ):
                break
            left.body = []
            right.body = []
        else:
            bodies_only = skeleton(old) == skeleton(new)
    return ModuleChange(
        frozenset(function_node(path, name) for name in touched),
        import_time=bool(old_rest.keys() ^ new_rest.keys()),
        opt_in_fixture_bodies_only=fixtures and bodies_only,
        isolated_test_bodies=tests and bodies_only,
    )


@dataclass(frozen=True)
class Dependencies:
    """What one node reads: executed sources and data files or directories."""

    execs: frozenset[str] = frozenset()
    files: frozenset[str] = frozenset()
    directories: frozenset[str] = frozenset()


_EMPTY_DEPENDENCIES = Dependencies()


@dataclass
class _Resolver:
    files: frozenset[str]
    directories: frozenset[str]
    modules: dict[str, str]
    # Each module's top-level functions, for name-level imports.
    functions: Mapping[str, frozenset[str]] = field(default_factory=dict)
    # Each module's facts: its static module-level bindings, whether it may
    # bind names at run time, and its module-level imports.
    facts: Mapping[str, Mapping] = field(default_factory=dict)

    @staticmethod
    def build(
        paths: Iterable[str],
        functions: Mapping[str, frozenset[str]],
        facts: Mapping[str, Mapping] = {},
    ) -> _Resolver:
        files = frozenset(paths)
        directories = frozenset(
            str(parent)
            for path in files
            for parent in PurePosixPath(path).parents
            if str(parent) != "."
        )
        modules: dict[str, str] = {}
        for import_root in _IMPORT_ROOTS:
            prefix = f"{import_root}/" if import_root else ""
            for path in sorted(files):
                if not path.endswith(".py") or not path.startswith(prefix):
                    continue
                parts = path[len(prefix) : -3].split("/")
                if parts[-1] == "__init__":
                    parts = parts[:-1]
                if parts and all(_IDENTIFIER.fullmatch(part) for part in parts):
                    modules.setdefault(".".join(parts), path)
        return _Resolver(files, directories, modules, functions, facts)

    def module_name(self, path: str) -> str | None:
        for import_root in _IMPORT_ROOTS:
            prefix = f"{import_root}/" if import_root else ""
            if path.startswith(prefix) and path.endswith(".py"):
                parts = path[len(prefix) : -3].split("/")
                if parts[-1] == "__init__":
                    parts = parts[:-1]
                name = ".".join(parts)
                if self.modules.get(name) == path:
                    return name
        return None

    def module_targets(self, name: str) -> set[str]:
        """The nodes importing ``name`` executes.

        The module runs whole, since its importer may call any of its
        functions; each parent package runs only its module-level code.
        """
        parts = name.split(".")
        found = set()
        for index in range(1, len(parts) + 1):
            path = self.modules.get(".".join(parts[:index]))
            if path is not None:
                found.add(path if index == len(parts) else init_node(path))
        return found

    def absolute(self, path: str, level: int, module: str) -> str:
        """The absolute name of a ``level``-relative import in ``path``."""
        if not level:
            return module
        name = self.module_name(path)
        package = (
            name
            if name is not None and path.endswith("/__init__.py")
            else name.rpartition(".")[0]
            if name is not None
            else ""
        )
        base = package.split(".") if package else []
        if level > 1:
            base = base[: len(base) - (level - 1)]
        return ".".join([*base, *([module] if module else [])])

    def module_aliases(self, source: str) -> dict[str, str]:
        """Names ``source`` binds at module level to a whole module."""
        aliases: dict[str, str] = {}
        scope = self.facts.get(source, {}).get("scopes", {}).get("", {})
        for level, module, names, bound in scope.get("imports", ()):
            module = self.absolute(source, level, module)
            if names:
                for member, name in zip(names, bound):
                    if f"{module}.{member}" in self.modules:
                        aliases[name] = f"{module}.{member}"
            elif bound and bound[0] and module in self.modules:
                aliases[bound[0]] = module
        return aliases

    def definition_targets(self, source: str, names: Iterable[str]) -> set[str]:
        """Follow the identity of the imported object through re-exports and
        inheritance. Calls made by its implementation stay in postsubmit."""
        pending = [(source, name) for name in names]
        seen: set[tuple[str, str]] = set()
        targets: set[str] = set()
        while pending:
            path, name = pending.pop()
            if (path, name) in seen:
                continue
            seen.add((path, name))
            record = self.facts.get(path, {})
            bases = record.get("bases", {})
            if name in bases or name in self.functions.get(path, ()):
                targets.add(function_node(path, name))
            for base in bases.get(name, ()):
                alias, dot, member = base.rpartition(".")
                if not dot:
                    pending.append((path, base))
                else:
                    module = self.module_aliases(path).get(alias, alias)
                    if module in self.modules:
                        pending.append((self.modules[module], member))
            for level, module, member in record.get("owners", {}).get(name, ()):
                owner = self.modules.get(self.absolute(path, level, module))
                if owner:
                    targets.add(init_node(owner))
                    pending.append((owner, member))
        return targets

    def attribute_targets(self, module: str, attrs: Iterable[str]) -> set[str] | None:
        """The nodes reading only ``attrs`` of ``module`` executes, or None
        when any of them may reach more than its own node."""
        attrs = tuple(attrs)
        source = self.modules.get(module)
        if source is None:
            return None
        record = self.facts.get(source)
        if record is None:
            return None
        bindings = set(record.get("bindings", ()))
        aliases = self.module_aliases(source)
        targets = {
            init_node(target) if target == source else target
            for target in self.module_targets(module)
        }
        for attr in attrs:
            if attr not in bindings:
                return None
            if attr in aliases:
                # A module the module re-exports: its reader may use any of it.
                targets.update(self.module_targets(aliases[attr]))
        if record.get("dynamic", True):
            targets.add(source)
        targets.update(self.definition_targets(source, attrs))
        return targets

    def imports(
        self,
        path: str,
        imports: Iterable[list],
        narrow: Callable[[str, str], set[str] | None] | None = None,
    ) -> set[str]:
        """The nodes ``imports`` execute. ``narrow(bound, module)`` may give
        the narrower targets of a whole module bound to one name."""

        def whole(module: str, name: str) -> set[str]:
            narrowed = narrow(name, module) if narrow and name else None
            return self.module_targets(module) if narrowed is None else narrowed

        resolved: set[str] = set()
        for level, module, names, bound in imports:
            module = self.absolute(path, level, module)
            if not module:
                continue
            source = self.modules.get(module)
            if source is not None and names and "*" not in names:
                # ``from module import name`` runs the module's module-level
                # code (which defines its classes and constants) and only the
                # named top-level functions the importer may call.
                aliases = self.module_aliases(source)
                resolved.update(
                    init_node(target) if target == source else target
                    for target in self.module_targets(module)
                )
                resolved.update(self.definition_targets(source, names))
                for member in names:
                    # A module the source re-exports runs whole for its reader.
                    if member in aliases and f"{module}.{member}" not in self.modules:
                        resolved.update(self.module_targets(aliases[member]))
            elif not names:
                resolved.update(whole(module, bound[0] if bound else ""))
            else:
                resolved.update(self.module_targets(module))
            for member, name in zip(names, bound):
                if f"{module}.{member}" in self.modules:
                    resolved.update(whole(f"{module}.{member}", name))
        resolved.discard(path)
        resolved.discard(init_node(path))
        return resolved

    def literal(self, path: str, record: str) -> tuple[set[str], set[str], set[str]]:
        """(executed sources, data files, data directories) a literal names."""
        execs: set[str] = set()
        files: set[str] = set()
        directories: set[str] = set()
        anchor, _, value = record.partition(":")
        # A test names the modules it launches (``-m``), patches or loads; a
        # dotted name elsewhere is a registry key or a process pattern. Import
        # calls with a literal name are imports wherever they appear.
        launches = is_test_file(path)
        if launches and anchor == UNKNOWN and _DOTTED.fullmatch(value):
            parts = value.split(".")
            for end in range(len(parts), 1, -1):
                candidate = ".".join(parts[:end])
                if candidate in self.modules:
                    execs.update(self.module_targets(candidate))
                    break
        text = value.removeprefix("./").rstrip("/")
        glob = _GLOB_OR_FORMAT.search(text)
        if glob is not None:
            text = text[: glob.start()].rpartition("/")[0]
        if not text or text.startswith("/") or ".." in text.split("/"):
            return execs, files, directories
        ancestors = [str(parent) for parent in PurePosixPath(path).parents]
        if anchor in (UNKNOWN, JOINED):
            bases = ["", *(base for base in ancestors if base != ".")]
        else:
            level = int(anchor)
            if level >= len(ancestors):
                return execs, files, directories
            bases = ["" if ancestors[level] == "." else ancestors[level]]
        # A test launches a named Python source (``import_file``, a tool's
        # argv); a tool, library or helper names one as data (a file list).
        for base in bases:
            candidate = f"{base}/{text}" if base else text
            if is_test_file(candidate):
                # A test file is code pytest runs, never another test's data:
                # naming one (a selection oracle, an ownership list) reads the
                # plan, not the file. Tests that import it still depend on it.
                continue
            if candidate in self.files:
                if launches and candidate.endswith(".py"):
                    execs.add(candidate)
                else:
                    files.add(candidate)
            elif candidate in self.directories:
                # A top-level directory names a whole subsystem, not an input.
                if "/" in candidate and anchor != JOINED:
                    directories.add(candidate)
            elif glob is None and (
                anchor not in (UNKNOWN, JOINED)
                or (
                    not base
                    and "/" in text
                    and text.partition("/")[0] in self.directories
                )
            ):
                # A missing repository path is an input to an existence check.
                files.add(candidate)
        return execs, files, directories


def _scope_dependencies(
    resolver: _Resolver,
    path: str,
    scope: _Scope,
    uses: Iterable[_Scope] | None = None,
) -> Dependencies:
    """What one scope executes and reads. With ``uses`` (the scopes where its
    imported names are used), a module bound to a name that is only ever read
    as ``name.attr`` runs just those attributes' nodes; any other use of the
    name keeps the whole-module edge."""
    imports = scope.get("imports")
    narrow = None
    if uses is not None:
        uses = tuple(uses)
        opaque = {name for use in uses for name in use.get("opaque", ())}
        reads: dict[str, set[str]] = {}
        for use in uses:
            for read in use.get("attrs", ()):
                name, _, attr = read.partition(".")
                reads.setdefault(name, set()).add(attr)

        def narrow(name: str, module: str) -> set[str] | None:
            if name in opaque:
                return None
            return resolver.attribute_targets(module, reads.get(name, ()))

    execs = resolver.imports(path, imports, narrow) if imports else set()
    files: set[str] = set()
    directories: set[str] = set()
    for value in scope.get("literals", ()):
        more_execs, more_files, more_directories = resolver.literal(path, value)
        execs |= more_execs
        files |= more_files
        directories |= more_directories
    execs.discard(path)
    return Dependencies(frozenset(execs), frozenset(files), frozenset(directories))


def is_test_file(path: str) -> bool:
    return (
        path.startswith("tests/")
        and path.endswith(".py")
        and path.rpartition("/")[2].startswith("test_")
        and not path.startswith(_TEST_EXCLUDED_PREFIXES)
        and "/fixtures/" not in path
    )


def _pytest_defaults(
    pyproject: bytes | None,
) -> tuple[tuple[str, ...], tuple[str, ...]]:
    if pyproject is None:
        return (), ()
    config = (
        tomllib.loads(pyproject.decode("utf-8"))
        .get("tool", {})
        .get("pytest", {})
        .get("ini_options", {})
    )
    fixtures = config.get("usefixtures", ())
    options = config.get("addopts", [])
    if isinstance(options, str):
        options = options.split()
    return tuple(
        options[index + 1]
        for index, option in enumerate(options[:-1])
        if option == "-p" and not options[index + 1].startswith("no:")
    ), tuple(fixtures.split() if isinstance(fixtures, str) else fixtures)


def _generator_edges(
    manifest: bytes | None, files: frozenset[str]
) -> tuple[dict[str, set[str]], dict[str, set[str]]]:
    """(sync-test edges, unchecked-output edges) of generator provenance."""
    sync_edges: dict[str, set[str]] = {}
    output_edges: dict[str, set[str]] = {}
    if manifest is None:
        return sync_edges, output_edges
    for row in tomllib.loads(manifest.decode("utf-8")).get("generator", ()):
        tool = row.get("tool")
        if not isinstance(tool, str) or tool not in files:
            continue
        sync_test = row.get("sync_test")
        if isinstance(sync_test, str) and sync_test in files:
            sync_edges.setdefault(sync_test, set()).add(tool)
        # tools/generators.py check re-renders exactly these (manifest_generators).
        gated = (
            row.get("check_mode")
            and not row.get("discovery_only")
            and row.get("ci_checkable", True)
        )
        if not gated:
            for output in row.get("outputs", ()):
                if output in files:
                    output_edges.setdefault(output, set()).add(tool)
    return sync_edges, output_edges


@dataclass(frozen=True)
class TestInputs:
    """One test's direct and harness-only execution roots, plus data reads.

    ``roots`` includes the test, its direct imports, its package inits and
    the conftest scopes it uses. Direct imports take precedence over shared
    setup. Both sets participate in the full execution closure. ``files`` and
    ``directories`` are data it reads: the paths its own module, its
    ``tests/`` helpers, the modules those import directly and the fixtures it
    requests name. A module deeper in the import graph that names a path is
    an implementation detail of a call; binding its reads to every importer
    would make a broad path constant select the whole suite.
    """

    roots: frozenset[str]
    files: frozenset[str]
    directories: frozenset[str]
    # Roots only harness setup reaches (pytest plugins, autouse conftest
    # fixtures): they run for every test, so a change to them selects their
    # own importers in presubmit and the rest in postsubmit.
    harness_roots: frozenset[str] = frozenset()


@dataclass
class DependencyGraph:
    """The repository's file-level dependency graph over one tree."""

    tree: RepositoryTree
    nodes: dict[str, Dependencies]
    tests: tuple[str, ...]
    inputs: dict[str, TestInputs]
    conftests: dict[str, tuple[str, ...]]
    # Generated outputs whose generator no freshness gate re-renders.
    unchecked_outputs: frozenset[str] = frozenset()
    stats: dict[str, float | int] = field(default_factory=dict)
    _reverse: dict[str, frozenset[str]] | None = None
    _by_path: dict[str, list[str]] | None = None
    _apparatus: dict[str, tuple[str, ...]] | None = None

    def apparatus_suites(self) -> dict[str, tuple[str, ...]]:
        """Each apparatus suite and the globs of the paths it owns
        (`[[apparatus_suite]]` in tools/proof_plan.toml; presubmit strategy,
        mechanism C)."""
        if self._apparatus is None:
            present = [PROOF_PLAN] if PROOF_PLAN in self.tree.blobs else []
            text = self.tree.read(present).get(PROOF_PLAN, b"")
            rows = tomllib.loads(text.decode("utf-8")).get("apparatus_suite", ())
            self._apparatus = {row["test"]: tuple(row["owns"]) for row in rows}
        return self._apparatus

    def _reverse_execs(self) -> dict[str, frozenset[str]]:
        if self._reverse is None:
            reverse: dict[str, set[str]] = {}
            for node, dependencies in self.nodes.items():
                for target in dependencies.execs:
                    reverse.setdefault(target, set()).add(node)
            self._reverse = {key: frozenset(value) for key, value in reverse.items()}
        return self._reverse

    def _nodes_of(self, path: str) -> list[str]:
        if self._by_path is None:
            by_path: dict[str, list[str]] = {}
            for node in self.nodes:
                by_path.setdefault(node_path(node), []).append(node)
            # Conftest scopes and package init nodes can be roots without
            # their own outgoing edges (including unparsed modules).
            extra = set()
            for inputs in self.inputs.values():
                extra.update(inputs.roots)
                extra.update(inputs.harness_roots)
            for node in extra.difference(self.nodes):
                by_path.setdefault(node_path(node), []).append(node)
            self._by_path = by_path
        return self._by_path.get(path, [path])

    def affected(self, changed: Iterable[str]) -> frozenset[str]:
        """Every source whose execution a change to ``changed`` reaches."""
        reverse = self._reverse_execs()
        affected: set[str] = set()
        pending = [node for path in changed for node in self._nodes_of(path)]
        while pending:
            node = pending.pop()
            if node in affected:
                continue
            affected.add(node)
            pending.extend(reverse.get(node, ()))
        return frozenset(affected)

    def select(self, changed: Iterable[str]) -> tuple[str, ...]:
        """The test files that depend on any changed path, sorted."""
        changed = frozenset(changed)
        affected = self.affected(changed)
        # A stale unchecked output changes what its readers read. A test file
        # is no other test's data (see _Resolver.literal).
        read = {path for path in changed if not is_test_file(path)} | (
            {node_path(node) for node in affected} & self.unchecked_outputs
        )
        read_directories = {
            str(parent) for path in read for parent in PurePosixPath(path).parents
        }
        selected = []
        for test in self.tests:
            inputs = self.inputs[test]
            if (
                not inputs.roots.isdisjoint(affected)
                or not inputs.harness_roots.isdisjoint(affected)
                or any(conftest in changed for conftest in self.conftests[test])
                or inputs.files & read
                or inputs.directories & read_directories
            ):
                selected.append(test)
        return tuple(selected)

    def changed_nodes(
        self, changed: Iterable[str], before: Callable[[str], bytes | None]
    ) -> tuple[frozenset[str], frozenset[str], frozenset[str]]:
        """Split a change into the definitions it touches, the paths kept
        whole, and the modules whose import-time code changed.

        A changed Python module that existed before and parses on both sides is
        refined (``changed_module_nodes``) to the definitions the change
        touches, closed over the module's own callers, plus the module node a
        whole-module dependent holds. Every other path stays whole: a new or
        deleted module, a test, a stdlib source, data.
        """
        nodes: set[str] = set()
        whole: set[str] = set()
        import_time: set[str] = set()
        candidates = [
            path
            for path in changed
            if path.endswith(".py")
            and path in self.tree.blobs
            and not is_test_file(path)
            and not path.startswith("src/molt/stdlib/")
        ]
        current = self.tree.read(candidates)
        for path in changed:
            prior = before(path) if path in current else None
            change = (
                changed_module_nodes(path, prior, current[path])
                if prior is not None
                else None
            )
            if change is None or (
                PurePosixPath(path).name == "conftest.py"
                and not change.opt_in_fixture_bodies_only
            ):
                whole.add(path)
                continue
            if change.import_time:
                import_time.add(path)
            if change.definitions or change.import_time:
                nodes.add(path)
            if change.definitions:
                nodes.update(
                    node
                    for node in self.affected(change.definitions)
                    if node_path(node) == path
                )
        return frozenset(nodes), frozenset(whole), frozenset(import_time)

    def direct_readers(
        self,
        changed: Iterable[str],
        *,
        observations: ObservedTestInputs | None = None,
        before: Callable[[str], bytes | None] | None = None,
    ) -> "DirectReaders":
        """Tests at the first hop, without walking their import closure.

        The existing scanner already records each test's direct data reads,
        harness inputs and executed sources. Only the test's own outgoing
        edges are added here; an importer's importer belongs to postsubmit.
        Importers (a changed test, a changed conftest above it, or an imported
        or executed non-stdlib source) are separate from data readers (a test
        that reads a changed path as data, through a directory, or compiles a
        changed stdlib source): presubmit runs importers only (owner decision
        2026-11-06, docs/design/landing_queue.md section 9.10).

        With ``before``, the prior content of each changed path, a changed
        module selects only the tests whose first hop reaches a definition the
        change touches (``changed_nodes``): a module that a conftest uses for
        one fixture no longer selects every test below that conftest when an
        unrelated function in it changes (HF-623). A body-only edit to a
        plain opt-in fixture likewise selects its users. Other conftest edits
        keep the whole harness in presubmit. Only an isolated test body
        with no other reader obligation selects its own pytest node.
        Without ``before``, every changed path is whole.
        """
        changed = frozenset(changed)
        touched_nodes, whole, import_time = (
            self.changed_nodes(changed, before)
            if before is not None
            else (frozenset(), changed, frozenset())
        )
        read = {path for path in changed if not is_test_file(path)}
        directories = {
            str(parent) for path in read for parent in PurePosixPath(path).parents
        }
        coarse = frozenset(
            path
            for path in read
            if observations is not None and not observations.refines(path)
        )
        coarse_directories = {
            str(parent) for path in coarse for parent in PurePosixPath(path).parents
        }
        importers: list[str] = []
        data_readers: list[str] = []
        apparatus = self.apparatus_suites()
        changed_conftests = {
            path for path in changed if PurePosixPath(path).name == "conftest.py"
        }
        # Expand each changed module once, instead of splitting the same
        # thousands of node identities for every test on every selection.
        code = set(touched_nodes)
        data: set[str] = set()
        imports: set[str] = set()
        for path in changed:
            nodes = self._nodes_of(path)
            data.update(nodes)
            if path in import_time:
                imports.update(nodes)
            if path in whole and not path.startswith("src/molt/stdlib/"):
                code.update(nodes)
        edited = (
            self.tree.read(changed.intersection(self.tests))
            if before is not None
            else {}
        )
        for test in self.tests:
            inputs = self.inputs[test]
            conftest_reader = any(
                conftest in whole for conftest in self.conftests[test]
            )
            if test in edited and before is not None and not conftest_reader:
                # A second reason to select this file wins over its own edit.
                prior = before(test)
                edit = (
                    changed_module_nodes(test, prior, edited[test])
                    if prior is not None
                    else None
                )
                if (
                    edit is not None
                    and edit.isolated_test_bodies
                    and not any(self._reverse_execs().get(n) for n in edit.definitions)
                    and not any(
                        node_path(n) != test
                        for n in (
                            inputs.roots | inputs.harness_roots | self.nodes[test].execs
                        )
                        & (code | data | imports)
                    )
                    and not inputs.files & read
                    and not inputs.directories & directories
                    and not (
                        observations
                        and read
                        and observations.readers(test, read, retain_unknown=False)
                    )
                ):
                    importers.extend(sorted(edit.definitions))
                    continue
            if (
                test in changed
                or not inputs.roots.isdisjoint(code)
                # Module-level code runs when a module is imported: the tests
                # that import it themselves cover that; tests reaching it only
                # through a conftest run it the same way, in postsubmit.
                or not self.nodes[test].execs.isdisjoint(imports)
                or conftest_reader
            ):
                owns = apparatus.get(test)
                if (
                    owns is None
                    or test in changed
                    or conftest_reader
                    or any(
                        node_path(node) in changed_conftests
                        for node in inputs.roots & touched_nodes
                    )
                    or any(is_ignored(path, owns) for path in changed)
                ):
                    importers.append(test)
                else:
                    # An apparatus suite runs in presubmit only when a path it
                    # owns changes; otherwise it is a reader postsubmit runs
                    # (presubmit_test_strategy.md, mechanism C).
                    data_readers.append(test)
            elif not inputs.harness_roots.isdisjoint(code):
                # Only harness setup reaches the change: postsubmit runs it.
                data_readers.append(test)
            elif inputs.files & coarse or inputs.directories & coarse_directories:
                # A data read the observations cannot refine keeps the whole file.
                data_readers.append(test)
            else:
                static_reader = bool(
                    not inputs.roots.isdisjoint(data)
                    or inputs.files & read
                    or inputs.directories & directories
                )
                data_readers.extend(
                    observations.readers(test, read, retain_unknown=static_reader)
                    if observations is not None
                    else (test,)
                    if static_reader
                    else ()
                )
        return DirectReaders(tuple(importers), tuple(data_readers))

    def programs_reached(
        self, changed: Iterable[str], programs: Iterable[str]
    ) -> tuple[str, ...]:
        """The ``programs`` a change to ``changed`` can make produce other output.

        A program is a tracked source run as a whole (a generator, a tool).
        Unlike a test's first-hop inputs, every data path any source in its
        execution closure names counts: a missed input leaves a stale output,
        while an extra one costs one more render. A directory read stands for
        every file under it.
        """
        changed = frozenset(changed)
        directories = {
            str(parent) for path in changed for parent in PurePosixPath(path).parents
        }
        return tuple(
            program
            for program in programs
            if any(
                node_path(node) in changed
                or not reads.files.isdisjoint(changed)
                or not reads.directories.isdisjoint(directories)
                for node, reads in self._execution(self._nodes_of(program).copy())
            )
        )

    def _execution(self, pending: list[str]) -> Iterator[tuple[str, Dependencies]]:
        """Consume a worklist, visiting each reachable node once, including cycles."""
        reached: set[str] = set()
        while pending:
            node = pending.pop()
            if node not in reached:
                reached.add(node)
                reads = self.nodes.get(node, _EMPTY_DEPENDENCIES)
                yield node, reads
                pending.extend(reads.execs)

    def dependencies(self, *tests: str) -> frozenset[str]:
        """Union the roots before traversal. Each shared dependency runs once."""
        pending: list[str] = []
        files: set[str] = set()
        directories: set[str] = set()
        for test in tests:
            inputs = self.inputs[test]
            pending.extend(inputs.roots)
            pending.extend(inputs.harness_roots)
            pending.extend(self.conftests[test])
            files.update(inputs.files)
            directories.update(inputs.directories)
        for node, reads in self._execution(pending):
            files.add(node_path(node))
            files.update(reads.files)
            directories.update(reads.directories)
        if directories:
            # Git paths are canonical POSIX names. The slash excludes siblings
            # whose names merely share the directory's prefix.
            prefixes = tuple(d + "/" for d in directories)
            files.update(path for path in self.tree.blobs if path.startswith(prefixes))
        return frozenset(files)


def _conftest_scopes(
    requested: set[str], chain: tuple[str, ...], facts: Mapping[str, Mapping]
) -> tuple[dict[str, set[str]], dict[str, set[str]]]:
    """(setup scopes, requested-fixture scopes) of each conftest in ``chain``.

    Setup scopes run for every test below the conftest: module-level code,
    hooks and autouse fixtures. A fixture the test names, a fixture those
    request and the module functions their bodies reference run only for it.
    """
    setup: dict[str, set[str]] = {}
    used: dict[str, set[str]] = {conftest: set() for conftest in chain}
    for conftest in chain:
        record = facts[conftest]
        chosen = {""} | {
            name for name in record.get("scopes", {}) if name.startswith("pytest_")
        }
        chosen |= {
            fixture["scope"]
            for fixture in record.get("fixtures", {}).values()
            if fixture["autouse"]
        }
        setup[conftest] = chosen
    requested = set(requested)
    dynamic_expanded = False
    while True:
        grown = False
        if _DYNAMIC_FIXTURE in requested:
            requested.discard(_DYNAMIC_FIXTURE)
            requested.update(
                name
                for conftest in chain
                for name in facts[conftest].get("fixtures", {})
            )
            dynamic_expanded = True
            grown = True
        for conftest in chain:
            record = facts[conftest]
            scopes = record.get("scopes", {})
            for name in requested:
                fixture = record.get("fixtures", {}).get(name)
                if fixture is not None and fixture["scope"] not in (
                    setup[conftest] | used[conftest]
                ):
                    used[conftest].add(fixture["scope"])
                    grown = True
            for bucket in (setup[conftest], used[conftest]):
                for scope_name in list(bucket):
                    scope = scopes.get(scope_name, {})
                    for reference in scope.get("refs", ()):
                        if reference in scopes and reference not in bucket:
                            bucket.add(reference)
                            grown = True
                    new_names = set(scope.get("names", ())) - requested
                    if dynamic_expanded:
                        new_names.discard(_DYNAMIC_FIXTURE)
                    if new_names:
                        requested |= new_names
                        grown = True
        if not grown:
            return setup, used


def _test_inputs(
    resolver: _Resolver,
    test: str,
    nodes: Mapping[str, Dependencies],
    chain: tuple[str, ...],
    facts: Mapping[str, Mapping],
    fixtures: Mapping[str, Mapping[str, Dependencies]],
    plugins: tuple[str, ...],
    defaults: tuple[str, ...],
    configuration: frozenset[str],
) -> TestInputs:
    # The test module and the tests/ helpers it executes form its own side.
    side: set[str] = set()
    pending = [test]
    while pending:
        node = pending.pop()
        if node in side:
            continue
        side.add(node)
        pending.extend(
            target
            for target in nodes.get(node, _EMPTY_DEPENDENCIES).execs
            if target.startswith("tests/")
            and PurePosixPath(target).name != "conftest.py"
        )
    # A directly imported module's reads are the test's inputs: close each
    # imported node over its own module's init and the functions it calls.
    readers: set[str] = set()
    files: set[str] = set()
    directories: set[str] = set()
    pending = list(side) + [
        target for node in side for target in nodes.get(node, _EMPTY_DEPENDENCIES).execs
    ]
    while pending:
        node = pending.pop()
        if node in readers:
            continue
        readers.add(node)
        source = node_path(node)
        reads = nodes.get(node, _EMPTY_DEPENDENCIES)
        pending.extend(target for target in reads.execs if node_path(target) == source)
        files.update(reads.files)
        directories.update(reads.directories)
    fixture_sources = {node_path(path) for path in side}
    fixture_sources.update(
        node_path(path)
        for plugin in plugins
        for path in resolver.module_targets(plugin)
    )
    requested = {
        name
        for path in fixture_sources
        for scope in facts.get(path, {}).get("scopes", {}).values()
        for key in ("names", "labels")
        for name in scope.get(key, ())
    }
    requested.update(defaults)
    if any(facts.get(source, {}).get("error") for source in fixture_sources):
        requested.add(_DYNAMIC_FIXTURE)
    setup, used = _conftest_scopes(requested, chain, facts)
    roots = {test}
    setup_roots: set[str] = set()
    for conftest in chain:
        scopes = fixtures[conftest]
        roots.update(
            function_node(conftest, name)
            for name in setup[conftest] | used[conftest]
            if name
        )
        # Setup paths name isolation roots. Only executed sources bind every test.
        for name in setup[conftest]:
            setup_roots |= scopes.get(name, _EMPTY_DEPENDENCIES).execs
        for name in used[conftest]:
            inputs = scopes.get(name, _EMPTY_DEPENDENCIES)
            roots |= inputs.execs
            files |= inputs.files
            directories |= inputs.directories
    # pytest reads its configuration (addopts, plugins, markers, import
    # mode) for every test it runs.
    files |= configuration
    for plugin in plugins:
        setup_roots.update(resolver.module_targets(plugin))
    # The test module itself runs as a member of its packages.
    name = resolver.module_name(test)
    if name is not None:
        roots.update(resolver.module_targets(name))
    roots.update(nodes[test].execs)
    return TestInputs(
        frozenset(roots),
        frozenset(files),
        frozenset(directories),
        frozenset(setup_roots - roots),
    )


def build_graph(tree: RepositoryTree, *, cache: Path | None) -> DependencyGraph:
    started = time.perf_counter()
    python = [
        path
        for path in tree.blobs
        if path.endswith(".py") and not path.startswith(_UNSCANNED_PREFIXES)
    ]
    facts, stats = source_facts(tree, python, cache=cache)
    functions = {
        path: frozenset(name for name in facts[path].get("scopes", {}) if name)
        for path in python
    }
    resolver = _Resolver.build(tree.blobs, functions, facts)
    nodes: dict[str, Dependencies] = {}
    fixtures: dict[str, dict[str, Dependencies]] = {}
    for path in python:
        scopes = facts[path].get("scopes", {})
        if PurePosixPath(path).name == "conftest.py":
            # Resolve each fixture once. Each test selects its own scopes.
            fixtures[path] = {
                name: _scope_dependencies(
                    resolver,
                    path,
                    scope,
                    scopes.values() if not name else (scope,),
                )
                for name, scope in scopes.items()
            }
            nodes[path] = _EMPTY_DEPENDENCIES
            continue
        execs, files, directories = {init_node(path)}, set(), set()
        for name, scope in scopes.items():
            # Module-level names are used in every scope of the file. The
            # whole-file node keeps them whole: its importer may hand the
            # module on as a value and reach any module it binds.
            reached = _scope_dependencies(
                resolver, path, scope, scopes.values() if not name else (scope,)
            )
            whole = _scope_dependencies(resolver, path, scope) if not name else reached
            execs.update(whole.execs)
            files.update(whole.files)
            directories.update(whole.directories)
            calls = {
                function_node(path, reference)
                for reference in scope.get("refs", ())
                if reference in scopes and reference != name
            }
            node = function_node(path, name) if name else init_node(path)
            if name:
                calls.add(init_node(path))
            nodes[node] = Dependencies(
                reached.execs | calls, reached.files, reached.directories
            )
        nodes[path] = Dependencies(
            frozenset(execs), frozenset(files), frozenset(directories)
        )
    configuration = tree.read(
        path
        for path in (PYPROJECT, GENERATOR_MANIFEST, PROOF_PLAN)
        if path in tree.blobs
    )
    sync_edges, output_edges = _generator_edges(
        configuration.get(GENERATOR_MANIFEST), resolver.files
    )
    for node, tools in (*sync_edges.items(), *output_edges.items()):
        current = nodes.get(node, _EMPTY_DEPENDENCIES)
        nodes[node] = Dependencies(
            current.execs | frozenset(tools), current.files, current.directories
        )
    plugins, defaults = _pytest_defaults(configuration.get(PYPROJECT))
    observed_targets = observed_test_targets(
        tomllib.loads(configuration.get(PROOF_PLAN, b"").decode()).get("command", ())
    )
    pytest_configuration = frozenset(
        path for path in (PYPROJECT,) if path in configuration
    )
    tests = tuple(sorted(path for path in python if is_test_file(path)))
    conftests: dict[str, tuple[str, ...]] = {}
    inputs: dict[str, TestInputs] = {}
    for test in tests:
        chain = tuple(
            candidate
            for parent in reversed(PurePosixPath(test).parents)
            if (candidate := f"{parent}/conftest.py".removeprefix("./")) in facts
        )
        conftests[test] = chain
        inputs[test] = _test_inputs(
            resolver,
            test,
            nodes,
            chain,
            facts,
            fixtures,
            (*plugins, OBSERVED_PLUGIN) if test in observed_targets else plugins,
            defaults,
            pytest_configuration,
        )
    stats["graph_seconds"] = round(time.perf_counter() - started, 4)
    stats["tests"] = len(tests)
    return DependencyGraph(
        tree, nodes, tests, inputs, conftests, frozenset(output_edges), stats
    )


# --------------------------------------------------------------------------
# Landing envelopes: how the landing runs a selected test
# --------------------------------------------------------------------------

# Presubmit and postsubmit also admit main-owned direct consumers.
LANDING_TIER = "pre-push"
# Commands of this class need compiler builds that a landing's pytest
# consumers do not provision; their own proof cells run their tests.
BUILD_RESOURCE_CLASS = "compiler-build-resource"


def build_bound_commands(commands: Iterable[Mapping]) -> frozenset[str]:
    """Ids of commands whose tests need a compiler build.

    A build-resource command needs one, and so does every command whose
    dependency closure reaches one (wasm.host.runner-fixtures runs only after
    wasm.build.host). A landing's pytest consumers do not provision builds,
    so these commands' own proof cells run their tests; a landing that ran
    them would execute whatever binary an earlier build left (2026-11-07: a
    WASM host five days older than its sources). A dependency the given
    commands do not name is not provably build-free.
    """
    by_id = {str(command["id"]): command for command in commands}
    bound: dict[str, bool] = {}

    def needs_build(command_id: str) -> bool:
        if command_id in bound:
            return bound[command_id]
        command = by_id.get(command_id)
        bound[command_id] = True  # Unknown or cyclic: keep it with its cell.
        if command is not None:
            bound[command_id] = command.get(
                "resource_class"
            ) == BUILD_RESOURCE_CLASS or any(
                needs_build(str(dependency))
                for dependency in command.get("dependencies") or ()
            )
        return bound[command_id]

    return frozenset(command_id for command_id in by_id if needs_build(command_id))


@dataclass(frozen=True)
class LandingEnvelope:
    """The targets and tools under which the landing runs one test file.

    Pre-push and main plan commands supply the file's declared prerequisites.
    Presubmit runs its direct inputs unfiltered, except that ``skip_slow``
    always skips the file's ``slow`` tests (``--skip-slow``), even for a test
    file the change edits. Postsubmit runs every slow case on the farm and
    reverts on a new failure; complementary selectors run the file unfiltered.
    Cells that require a compiler build retain their separate proof owner,
    including a build cell's named cases inside a whole file: ``skip`` lists
    them, and the landing omits them (``--molt-skip-selection``).
    """

    targets: tuple[str, ...]
    toolchains: tuple[str, ...]
    owners: tuple[str, ...]
    select: tuple[str, ...] = ()
    cells: tuple[str, ...] = ()
    skip_slow: bool = False
    skip: tuple[str, ...] = ()


@dataclass(frozen=True)
class DirectReaders:
    """First-hop readers of a change, by how they depend on it."""

    # Changed tests, tests under a changed conftest, and tests that import or
    # execute a changed non-stdlib source.
    importers: tuple[str, ...]
    # Tests that read a changed path as data or through a directory, or that
    # compile a changed stdlib source.
    data_readers: tuple[str, ...]

    def __iter__(self):
        raise TypeError("choose importers or data_readers; their landings differ")


@dataclass(frozen=True)
class GraphSelection:
    """The graph's test selection and where each selected test runs."""

    selected: tuple[str, ...]
    run: Mapping[str, LandingEnvelope]
    # Selected tests whose proof cells need builds, or that no cell owns.
    deferred: Mapping[str, tuple[str, ...]]
    # Foreign portability requests remain selected commands. GateConfig.prepare
    # resolves their execution-cell prerequisite through the ordinary outcome.
    foreign: tuple[LandingEnvelope, ...] = ()
    # Presubmit only: data readers of the change. They are not selected here;
    # postsubmit selects them through the whole graph and runs them.
    postsubmit_only: tuple[str, ...] = ()


_SELECTOR_OPTIONS = frozenset({"-k", "-m"})


def cell_selector(command: Mapping) -> tuple[str, ...]:
    """The ``-k``/``-m`` options a plan command passes to pytest itself."""
    argv = [str(part) for part in command.get("argv", ())]
    if "pytest" not in argv:
        return ()
    options = argv[argv.index("pytest") + 1 :]
    selector: list[str] = []
    for index, option in enumerate(options[:-1]):
        if option in _SELECTOR_OPTIONS:
            selector.extend((option, options[index + 1]))
    return tuple(selector)


def landing_envelopes(
    commands: Iterable[Mapping],
    *,
    mode: LandingMode = LandingMode.PRESUBMIT,
    foreign_cells: frozenset[str] = frozenset(),
    build_bound: frozenset[str] | None = None,
) -> tuple[dict[str, LandingEnvelope], dict[str, tuple[str, ...]]]:
    """(landing envelopes, other owners) of every test file the plan names.

    A command of a ``foreign_cells`` cell verifies another platform (its hosted
    toolchains are absent here), so its own cell owns its tests, as does a
    command that needs a compiler build (``build_bound``, computed from
    ``commands`` unless the caller passes the whole plan's). A build command's
    named case in a file a landing runs whole stays with the build's cell: the
    file's envelope skips it (2026-12-10: the frontend unit cell's postsubmit
    run built the LLVM backend for such a case under a Python-only memory cap).
    """
    commands = tuple(commands)
    if build_bound is None:
        build_bound = build_bound_commands(commands)
    whole: dict[str, list[Mapping]] = {}
    nodes: dict[str, list[tuple[str, Mapping]]] = {}
    slow_whole: dict[str, list[Mapping]] = {}
    slow_nodes: dict[str, list[tuple[str, Mapping]]] = {}
    others: dict[str, list[str]] = {}
    build_nodes: dict[str, list[str]] = {}
    landing_nodes: set[str] = set()
    for command in commands:
        targets = command.get("pytest") or ()
        tiers = command.get("tiers") or ()
        match mode:
            case LandingMode.PRESUBMIT:
                selected_tier = LANDING_TIER in tiers or "main" in tiers
            case LandingMode.POSTSUBMIT:
                selected_tier = (
                    LANDING_TIER in tiers
                    or "main" in tiers
                    or cell_selector(command) == ("-m", "slow")
                )
            case _:
                assert_never(mode)
        landing = (
            selected_tier
            and str(command["id"]) not in build_bound
            and command.get("cell") not in foreign_cells
        )
        for target in targets:
            path, separator, _node = target.partition("::")
            if separator and str(command["id"]) in build_bound:
                build_nodes.setdefault(path, []).append(target)
            elif separator and landing:
                landing_nodes.add(target)
            if not landing:
                others.setdefault(path, []).append(str(command["id"]))
                if (
                    mode is LandingMode.PRESUBMIT
                    and cell_selector(command) == ("-m", "slow")
                    and command.get("cell") not in foreign_cells
                    and str(command["id"]) not in build_bound
                ):
                    if separator:
                        slow_nodes.setdefault(path, []).append((target, command))
                    else:
                        slow_whole.setdefault(path, []).append(command)
            elif separator:
                nodes.setdefault(path, []).append((target, command))
            else:
                whole.setdefault(path, []).append(command)
    # A direct changed input may be owned only by the scheduled slow cell.
    # Use that declared non-build envelope without enlarging ordinary owners.
    ordinary = {path: None for path in {*whole, *nodes}}
    for path in {*slow_whole, *slow_nodes}:
        if _owned_by(path, ordinary) is None:
            if path in slow_whole:
                whole[path] = slow_whole[path]
            else:
                nodes[path] = slow_nodes[path]
    # A build-only case belongs to its file and each enclosing whole
    # directory. Preserve first declaration order, even for overlapping roots.
    skipped: dict[str, dict[str, None]] = {}
    for file, file_nodes in build_nodes.items():
        cases = dict.fromkeys(node for node in file_nodes if node not in landing_nodes)
        if cases:
            for owner in _owners(file, whole):
                skipped.setdefault(owner, {}).update(cases)
    envelopes: dict[str, LandingEnvelope] = {}
    for path in {*whole, *nodes}:
        if path in whole:
            owners = whole[path]
            targets: tuple[str, ...] = (path,)
        else:
            owners = [command for _target, command in nodes[path]]
            targets = tuple(dict.fromkeys(target for target, _ in nodes[path]))
        selectors = {cell_selector(owner) for owner in owners}
        envelopes[path] = LandingEnvelope(
            targets,
            tuple(
                dict.fromkeys(tool for owner in owners for tool in owner["toolchains"])
            ),
            tuple(dict.fromkeys(str(owner["id"]) for owner in owners)),
            next(iter(selectors)) if len(selectors) == 1 else (),
            tuple(
                dict.fromkeys(
                    str(owner["cell"]) for owner in owners if owner.get("cell")
                )
            ),
            skip=tuple(skipped.get(path, ())),
        )
    return envelopes, {path: tuple(dict.fromkeys(ids)) for path, ids in others.items()}


def _owners(path: str, table: Mapping[str, object]) -> Iterator[str]:
    """Declared file and directory targets, nearest first."""
    if path in table:
        yield path
    for parent in PurePosixPath(path).parents:
        if (directory := str(parent)) in table:
            yield directory


def _owned_by(path: str, table: Mapping[str, object]) -> str | None:
    return next(_owners(path, table), None)


#: The one slow-case deselection the plan's cells use (`-m "not slow"`).
SLOW_DESELECTION = ("-m", "not slow")


def postsubmit_select(select: tuple[str, ...]) -> tuple[str, ...]:
    """An owner's selector with its slow-case deselection removed.

    Presubmit runs no slow case; postsubmit owns them all and reverts on a new
    failure (docs/design/landing_queue.md). A cell's `-m "not slow"` keeps its
    CI tier fast, so postsubmit drops exactly that pair and keeps any other
    selection.
    """
    for index in range(len(select) - 1):
        if select[index : index + 2] == SLOW_DESELECTION:
            return select[:index] + select[index + 2 :]
    return select


def graph_selection(
    graph: DependencyGraph,
    changed: Iterable[str],
    commands: Iterable[Mapping],
    *,
    mode: LandingMode = LandingMode.PRESUBMIT,
    recent_failures: Iterable[str] = (),
    foreign_cells: frozenset[str] = frozenset(),
    controller_foreign: frozenset[str] = frozenset(),
    observations: ObservedTestInputs | None = None,
    base: str | None = None,
) -> GraphSelection:
    """``base``, the revision the change applies to, lets presubmit refine a
    changed module to the definitions it touches (``direct_readers``)."""
    commands = tuple(commands)
    before = git_blob_reader(graph.tree.root, base) if base is not None else None
    build_bound = build_bound_commands(commands)
    envelopes, others = landing_envelopes(
        commands, mode=mode, foreign_cells=foreign_cells, build_bound=build_bound
    )
    run: dict[str, LandingEnvelope] = {}
    deferred: dict[str, tuple[str, ...]] = {}
    changed = tuple(changed)
    match mode:
        case LandingMode.PRESUBMIT:
            recent_nodes = frozenset(recent_failures)
            recent = {target.partition("::")[0] for target in recent_nodes}
            readers = graph.direct_readers(
                changed, observations=observations, before=before
            )
            # A file-level data edge cannot establish that a prior failing
            # case read this input. Keep that file in postsubmit. Promote
            # only a recorded failure with a matching observed case.
            promoted = (
                target
                for target in readers.data_readers
                if "::" in target and target in recent_nodes
            )
            own = frozenset(readers.importers)
            selected = tuple(
                dict.fromkeys(
                    (
                        *(path for path in changed if path in own),
                        *readers.importers,
                        *promoted,
                    )
                )
            )
            # Postsubmit runs a data reader only through a landing envelope; one
            # without (a build cell, or no cell) keeps its deferral below. A
            # foreign cell counts: postsubmit on that OS's host runs it.
            post_envelopes, _ = landing_envelopes(
                commands, mode=LandingMode.POSTSUBMIT, build_bound=build_bound
            )
            postsubmit_only = []
            for target in dict.fromkeys(readers.data_readers):
                if target in selected:
                    continue
                path = target.partition("::")[0]
                if _owned_by(path, post_envelopes) is not None:
                    postsubmit_only.append(target)
                else:
                    other = _owned_by(path, others)
                    deferred[target] = others[other] if other is not None else ()
            postsubmit_only = tuple(postsubmit_only)
            # Failure history orders actual readers; an unrelated failure
            # belongs to postsubmit triage, not every later lane's presubmit.
            selected = tuple(
                sorted(
                    selected, key=lambda target: target.partition("::")[0] not in recent
                )
            )
        case LandingMode.POSTSUBMIT:
            selected = graph.select(changed)
            postsubmit_only = ()
        case _:
            assert_never(mode)
    whole_files = {target for target in selected if "::" not in target}
    selected = tuple(
        target
        for target in selected
        if "::" not in target or target.partition("::")[0] not in whole_files
    )
    for test in selected:
        owner = _owned_by(test.partition("::")[0], envelopes)
        if owner is not None and test in envelopes[owner].skip:
            deferred[test] = others[test.partition("::")[0]]
        elif owner is not None:
            envelope = envelopes[owner]
            # Every presubmit graph target is a changed test or direct reader.
            # Presubmit runs no slow case; postsubmit runs them all and reverts
            # on a new failure (docs/design/landing_queue.md, 9.10).
            presubmit = mode is LandingMode.PRESUBMIT
            run[test] = LandingEnvelope(
                (test,) if owner != test else envelope.targets,
                envelope.toolchains,
                envelope.owners,
                () if presubmit else postsubmit_select(envelope.select),
                envelope.cells,
                skip_slow=presubmit,
                # A target is a file or one function; keep the skipped
                # cases under either.
                skip=tuple(
                    node
                    for node in envelope.skip
                    if node.partition("::")[0] == test or node.startswith(f"{test}[")
                ),
            )
        else:
            other = _owned_by(test.partition("::")[0], others)
            deferred[test] = others[other] if other is not None else ()
    # A hosted-only obligation stays with its proof cell. Only a controller
    # that can execute it may take it out of the deferred inventory.
    controller_cells = foreign_cells - controller_foreign
    foreign = []
    for command in commands:
        if command.get("cell") not in controller_cells:
            continue
        # Apply exactly the same tier/build eligibility as ordinary envelopes.
        eligible, _ = landing_envelopes((command,), mode=mode, build_bound=build_bound)
        targets = tuple(
            dict.fromkeys(
                target
                for test in selected
                if (owner := _owned_by(test.partition("::")[0], eligible)) is not None
                for target in ((test,) if owner != test else eligible[owner].targets)
            )
        )
        if not targets:
            continue
        foreign.append(
            LandingEnvelope(
                targets,
                tuple(command["toolchains"]),
                (str(command["id"]),),
                cell_selector(command),
                (str(command["cell"]),),
            )
        )
        for target in targets:
            deferred.pop(target.partition("::")[0], None)
    return GraphSelection(selected, run, deferred, tuple(foreign), postsubmit_only)


_GRAPHS: dict[tuple[Path, str | None], DependencyGraph] = {}


def cached_graph(root: Path, *, commit: str | None = None) -> DependencyGraph:
    """One graph per source state and process; a worktree graph is a snapshot."""
    key = (root.resolve(), commit)
    if key not in _GRAPHS:
        _GRAPHS[key] = load_graph(key[0], commit=commit)
    return _GRAPHS[key]


def load_graph(
    root: Path,
    *,
    commit: str | None = None,
    cache: Path | None | Callable[[], Path] = default_cache_path,
) -> DependencyGraph:
    tree = (
        RepositoryTree.from_commit(root, commit)
        if commit is not None
        else RepositoryTree.from_worktree(root)
    )
    return build_graph(tree, cache=cache() if callable(cache) else cache)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n", 1)[0])
    parser.add_argument("paths", nargs="*", help="changed repository paths")
    parser.add_argument("--root", type=Path, default=ROOT)
    parser.add_argument("--commit", help="read this commit's tree, not the worktree")
    parser.add_argument(
        "--dependencies-of", metavar="TEST", help="list what selects one test file"
    )
    parser.add_argument(
        "--direct",
        action="store_true",
        help="list the first-hop importers and data readers separately: the "
        "tests to read and run before committing a change",
    )
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args(argv)
    started = time.perf_counter()
    graph = load_graph(args.root.resolve(), commit=args.commit)
    if args.dependencies_of:
        rows = sorted(graph.dependencies(args.dependencies_of))
        print("\n".join(rows))
        return 0
    if args.direct:
        readers = graph.direct_readers(args.paths)
        elapsed = round(time.perf_counter() - started, 3)
        if args.json:
            print(
                json.dumps(
                    {
                        "importers": readers.importers,
                        "data_readers": readers.data_readers,
                        "stats": {**graph.stats, "seconds": elapsed},
                    },
                    indent=1,
                )
            )
        else:
            for label, tests in (
                ("importers", readers.importers),
                ("data readers", readers.data_readers),
            ):
                print(f"# {label} ({len(tests)})")
                print("\n".join(tests))
            print(
                f"test-dependency-graph: direct readers in {elapsed}s", file=sys.stderr
            )
        return 0
    selected = graph.select(args.paths)
    elapsed = round(time.perf_counter() - started, 3)
    if args.json:
        print(
            json.dumps(
                {"selected": selected, "stats": {**graph.stats, "seconds": elapsed}},
                indent=1,
            )
        )
    else:
        print("\n".join(selected))
        print(
            f"test-dependency-graph: {len(selected)} of {len(graph.tests)} test "
            f"files in {elapsed}s ({graph.stats})",
            file=sys.stderr,
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
