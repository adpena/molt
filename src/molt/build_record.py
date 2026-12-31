"""Early cutoff for unchanged builds (docs/design/build_early_cutoff.md).

Each input authority reports what it reads through `molt.input_report` when it
reads it; an audit hook observes the reads no authority reports. This module
owns the ledger those facts reach and the record writer. The native launcher
owns request identity and replay. A successful
build whose ledger holds no refusal and no racy input records those facts with
the token of the binary it published. The next build of the same request
re-checks metadata inputs by stat and consumed source bytes by checksum: when
every input matches and the binary is untouched, the build is complete. A
changed metadata token with a recorded digest falls back to a digest compare,
so a `touch` costs one hash. Anything unproven means a full build.
"""

from __future__ import annotations

import json
import os
import stat
import sys
import threading
import time
from collections.abc import Callable, Generator
from contextlib import contextmanager
from dataclasses import dataclass, field
from pathlib import Path

import msgspec

from molt import build_record_schema_generated as _schema
from molt import file_publication, input_report
from molt.build_products import BuildProducts
from molt.durable_file_identity import (
    StatToken,
)
from molt.build_output_selection import BuildOutputSelection
from molt.file_hashing import DIGEST_RACY_WINDOW_NS
from molt.input_report import (
    BuildOutputRole,
    FileEvidence,
    ImportTopologyEvidence,
    ProbeOutcome,
    ReadReceiptId,
    resolved_probe,
    stat_token,
)

# One MessagePack record per request key (runtime/build_record_schema.toml).
_RECORD_NAMESPACE = "v19"
_RECORD_SUFFIX = ".rec"
_SEP = os.fsencode(os.sep)
_U64_MASK = (1 << 64) - 1
_ENCODER = msgspec.msgpack.Encoder()
# Records unused this long are trimmed; a hit refreshes its record's mtime at
# most once per interval, and trimming runs at most once per interval.
_RECORD_UNUSED_LIMIT_NS = 7 * 24 * 3600 * 1_000_000_000
_RECORD_REFRESH_INTERVAL_NS = _schema.RECORD_REFRESH_INTERVAL_NS
_TRIM_MARKER = ".trimmed"
# Each recorded build's own transient files, beside the records it writes.
_TRANSIENT_DIRNAME = ".transient"


def _file_sha256(path: Path | str) -> str | None:
    from molt.toolchain_identity import stable_file_sha256

    try:
        return stable_file_sha256(Path(path), label="build record input")
    except (OSError, ValueError):
        return None


@dataclass
class FileObservation:
    token: StatToken
    sha256: str | None
    evidence: FileEvidence


@dataclass
class InputLedger:
    """What one build read, reported by each authority when it read it."""

    # Weak inputs may not change at or after process birth minus the racy
    # window. Consumed source buffers instead retain checksum validation.
    started_ns: int
    files: dict[str, FileObservation] = field(default_factory=dict)
    # path -> token; adding, removing or renaming an entry changes it
    directories: dict[str, StatToken] = field(default_factory=dict)
    probes: dict[str, ProbeOutcome] = field(default_factory=dict)
    entry_probes: dict[str, ProbeOutcome] = field(default_factory=dict)
    refusals: list[str] = field(default_factory=list)
    # ("file" | "directory", absolute path) seen by the audit
    # hook; resolved against the excluded roots when the record is written.
    observed: set[tuple[str, str]] = field(default_factory=set)
    # Bytecode caches the import system opened, bound by content after every
    # import finished (HF-1117).
    pending_bytecode: set[str] = field(default_factory=set)
    # Caches bound by content and the time their digests took, for the
    # build's verbose report.
    bytecode_bound: int = 0
    bytecode_binding_ns: int = 0
    # Paths the path finder would have preferred to a pre-recording
    # module's file, probed by name, and the time that took (HF-1119).
    preferred_probes: int = 0
    preferred_probe_ns: int = 0
    build_stages: set[Path] = field(default_factory=set)
    output_selections: dict[BuildOutputRole, BuildOutputSelection] = field(
        default_factory=dict
    )
    products: BuildProducts | None = None
    result_json: str | None = None
    warnings: list[str] = field(default_factory=list)
    late_tir_facts: _schema.LateTirFacts | None = None
    import_topologies: dict[int, ImportTopologyEvidence] = field(default_factory=dict)
    _lock: threading.Lock = field(default_factory=threading.Lock, repr=False)
    _reads: dict[ReadReceiptId, str | None] = field(default_factory=dict, repr=False)

    def _file_locked(
        self,
        name: str,
        token: StatToken | None,
        sha256: str | None,
        evidence: FileEvidence,
    ) -> None:
        if token is None:
            self.refusals.append(f"unreportable file {name}")
            return
        prior = self.files.get(name)
        if ("file", name) in self.observed:
            evidence |= FileEvidence.UNBOUND
        if prior is None:
            self.files[name] = FileObservation(token, sha256, evidence)
            return
        if prior.token != token:
            if evidence & FileEvidence.BYTECODE:
                # Its digest, compared below, decides; keep its token.
                prior.token = token
            elif not prior.evidence & FileEvidence.BYTECODE:
                self.refusals.append(f"file changed during the build: {name}")
        if prior.sha256 is not None and sha256 is not None and prior.sha256 != sha256:
            self.refusals.append(f"file bytes changed during the build: {name}")
        prior.evidence |= evidence
        if prior.sha256 is None:
            prior.sha256 = sha256

    def file(
        self, path: Path | str, token: StatToken | None, sha256: str | None
    ) -> None:
        name = os.fspath(path)
        with self._lock:
            self._file_locked(
                name,
                token,
                sha256,
                FileEvidence.CUSTODY if sha256 is not None else FileEvidence.UNBOUND,
            )

    def consumed_file(
        self, path: Path | str, token: StatToken | None, sha256: str
    ) -> None:
        with self._lock:
            self._file_locked(os.fspath(path), token, sha256, FileEvidence.CONSUMED)

    def bytecode_pending(self, path: Path | str) -> None:
        with self._lock:
            self.pending_bytecode.add(os.fspath(path))

    def bind_pending_bytecode(self) -> None:
        """Bind each pending bytecode cache by its content as it stands now.

        Every consumer of the ledger's facts binds first: the recording
        close, `resolve_observed` and `write_record`. A second call binds
        only what was added since.

        A cache the build loaded or wrote is what the next build loads, so
        its digest, not its stat, decides reuse. An absent cache stays an
        absent lookup.
        """
        with self._lock:
            pending = sorted(self.pending_bytecode)
            self.pending_bytecode.clear()
        if not pending:
            return
        started_ns = time.monotonic_ns()
        bound = 0
        for name in pending:
            outcome = resolved_probe(name)
            token = stat_token(name) if outcome is not None and outcome[0] else None
            digest = None if token is None else _file_sha256(name)
            if token is not None and digest is not None:
                with self._lock:
                    self._file_locked(name, token, digest, FileEvidence.BYTECODE)
                bound += 1
            else:
                self.probe(name, outcome)
                if outcome is not None and outcome[0]:
                    self.file(name, token, None)
        with self._lock:
            self.bytecode_bound += bound
            self.bytecode_binding_ns += time.monotonic_ns() - started_ns

    def read_started(self, receipt: ReadReceiptId, path: Path | str) -> None:
        path = os.fspath(path)
        with self._lock:
            if receipt in self._reads:
                self.refusals.append(f"duplicate captured read receipt: {path}")
            else:
                self._reads[receipt] = path

    def read_finished(
        self,
        receipt: ReadReceiptId,
        path: Path | str,
        token: StatToken | None,
        sha256: str | None,
    ) -> None:
        path = os.fspath(path)
        with self._lock:
            if self._reads.get(receipt) != path:
                self.refusals.append(f"unmatched captured read receipt: {path}")
                return
            self._reads[receipt] = None
            if token is None or sha256 is None:
                self.observed.add(("file", path))
                if path in self.files:
                    self.files[path].evidence |= FileEvidence.UNBOUND
                return
            self._file_locked(path, token, sha256, FileEvidence.CONSUMED)

    def pending_reads(self) -> bool:
        with self._lock:
            return any(path is not None for path in self._reads.values())

    def directory(self, path: Path | str, token: StatToken | None) -> None:
        name = os.fspath(path)
        with self._lock:
            if token is None:
                self.refusals.append(f"unreportable directory {name}")
                return
            prior = self.directories.get(name)
            if prior is not None and prior != token:
                self.refusals.append(f"directory changed during the build: {name}")
            self.directories[name] = token

    def probe(
        self, path: Path | str, outcome: ProbeOutcome, *, exact: bool = False
    ) -> None:
        name = os.fspath(path)
        with self._lock:
            probes = self.entry_probes if exact else self.probes
            if name in probes and probes[name] != outcome:
                self.refusals.append(f"lookup changed during the build: {name}")
            probes[name] = outcome

    def refuse(self, reason: str) -> None:
        with self._lock:
            self.refusals.append(reason)

    def observe(self, entry: tuple[str, str]) -> None:
        with self._lock:
            self.observed.add(entry)
            if entry[0] == "file" and entry[1] in self.files:
                self.files[entry[1]].evidence |= FileEvidence.UNBOUND

    def import_topology(self, topology: ImportTopologyEvidence) -> None:
        with self._lock:
            self.import_topologies[id(topology)] = topology

    def build_output(self, role: BuildOutputRole, selection: object) -> None:
        try:
            selected = BuildOutputSelection.from_dict(selection)
        except (TypeError, ValueError) as exc:
            self.refuse(f"unreportable build output: {exc}")
            return
        with self._lock:
            previous = self.output_selections.setdefault(role, selected)
            if previous != selected:
                self.refusals.append(f"build selected conflicting {role} outputs")

    def build_stage(self, stage: Path, /) -> None:
        if not stage.is_absolute() or not file_publication.is_staged_file_path(stage):
            self.refuse(
                f"build stage does not have a reserved publication path: {stage}"
            )
            return
        with self._lock:
            self.build_stages.add(stage)

    def build_products(self, value: object) -> None:
        try:
            products = BuildProducts.from_payload(value)
        except (TypeError, ValueError) as exc:
            self.refuse(f"unreportable build products: {exc}")
            return
        with self._lock:
            if self.products is not None and self.products != products:
                self.refusals.append("build published conflicting products")
            self.products = products

    def build_result_json(self, result: str, /) -> None:
        with self._lock:
            if self.result_json is not None:
                self.refusals.append("build published more than one structured result")
            self.result_json = result

    def printed_warning(self, text: str, /) -> None:
        with self._lock:
            self.warnings.append(text)

    def late_tir(self, facts: _schema.LateTirFacts, /) -> None:
        with self._lock:
            if self.late_tir_facts not in (None, facts):
                self.refusals.append("build reported conflicting late-TIR facts")
            self.late_tir_facts = facts

    def racy_inputs(self) -> list[str]:
        """Inputs whose content changed within the racy window of the
        recording process's start: their token cannot prove what it read."""
        limit = self.started_ns - DIGEST_RACY_WINDOW_NS
        racy = [
            name
            for name, fact in self.files.items()
            if fact.token.ctime_ns >= limit
            and (
                fact.sha256 is None
                or (
                    fact.evidence != FileEvidence.CONSUMED
                    and not fact.evidence & FileEvidence.BYTECODE
                )
            )
        ]
        racy.extend(
            name for name, token in self.directories.items() if token.ctime_ns >= limit
        )
        return racy


_BUILDS_LOCK = threading.Lock()
_BUILDS_ENTERED = 0


def enter_build() -> bool:
    """Count one build in this process; True for the first.

    Only the first build of a process may record: process-global caches can
    serve a later build without a read to report, whether or not the earlier
    build was eligible for a record.
    """
    global _BUILDS_ENTERED
    with _BUILDS_LOCK:
        _BUILDS_ENTERED += 1
        return _BUILDS_ENTERED == 1


_HELD_LOCK = threading.Lock()
_HELD: list[Callable[[], None]] | None = None


def after_record(work: Callable[[], None]) -> None:
    """Run work that changes files a build may have read.

    Nothing that changes observed files runs inside a recording: the ledger
    would see its own input change and refuse the record. While a recording
    holds changes, ``work`` waits until the record's writer releases it. With
    no recording, as in a library build or the batch server, it runs now.
    """
    with _HELD_LOCK:
        if _HELD is not None:
            _HELD.append(work)
            return
    work()


@contextmanager
def holding_changes() -> Generator[None]:
    """Hold `after_record` work for one recording, and run it on exit.

    The held work belongs to this scope. The record's writer leaves the scope
    once the record is written or given up. Each item then runs once, in the
    order it arrived. An error in one item does not stop the others: the first
    error is raised after the last item. An interrupt stops at once.
    """
    global _HELD
    held: list[Callable[[], None]] = []
    with _HELD_LOCK:
        if _HELD is not None:
            raise RuntimeError("a recording already holds file changes")
        _HELD = held
    try:
        yield
    finally:
        with _HELD_LOCK:
            _HELD = None
        first: Exception | None = None
        for work in held:
            try:
                work()
            except Exception as error:
                if first is None:
                    first = error
        if first is not None:
            raise first


def report_python_startup() -> None:
    """Bind startup search inputs and require evidence for executed hooks."""
    if not input_report.active():
        return
    import locale
    import site
    from importlib.machinery import PathFinder, all_suffixes

    from molt.pytest_memory_guard_bootstrap import SiteObservation

    hook = sys.modules.get("sitecustomize")
    startup_state = getattr(hook, "startup", None)
    if not isinstance(
        startup_state, SiteObservation
    ) or startup_state.origin != getattr(hook, "__file__", None):
        startup_state = None
    roots = dict.fromkeys(sys.path)
    if startup_state is not None:
        input_report.report_file(startup_state.origin, startup_state.digest)
        roots.update(dict.fromkeys(startup_state.initial_path))
        roots.update(dict.fromkeys(startup_state.final_path))
        if tuple(sys.path) != startup_state.final_path:
            input_report.refuse("unobserved Python startup path change")

    executable = Path(sys.executable)
    for parent in (executable.parent, executable.parent.parent):
        configuration = parent / "pyvenv.cfg"
        observed = input_report.report_probe(configuration)
        if observed is not None and observed[0]:
            input_report.report_file(configuration)

    for name in roots:
        root = Path(name or os.getcwd())
        observed = input_report.report_probe(root)
        if observed is None or not observed[0]:
            continue
        if stat.S_ISDIR(observed[1]):
            input_report.report_directory(root)
            # A shadowed candidate is a lookup, never evidence of execution.
            for module in ("sitecustomize", "usercustomize"):
                for suffix in all_suffixes():
                    input_report.report_probe(root / f"{module}{suffix}")
                    input_report.report_probe(root / module / f"__init__{suffix}")
        elif stat.S_ISREG(observed[1]):
            input_report.report_file(root)
            input_report.refuse(f"Python startup import archive: {root}")

    declarations: dict[Path, bytes] = {}
    site_roots = site.getsitepackages()
    if site.ENABLE_USER_SITE:
        site_roots.append(site.getusersitepackages())
    for root in map(Path, site_roots):
        observed = input_report.report_probe(root)
        if observed is None or not observed[0] or not stat.S_ISDIR(observed[1]):
            continue
        input_report.report_directory(root)
        try:
            if sys.version_info >= (3, 15):
                for startup in root.glob("*.start"):
                    if not startup.name.startswith("."):
                        input_report.refuse(
                            f"executable Python startup file: {startup}"
                        )
            for startup in sorted(root.glob("*.pth")):
                if startup.name.startswith("."):
                    continue
                input_report.report_probe(startup)
                input_report.report_file(startup)
                content = startup.read_bytes()
                try:
                    text = content.decode("utf-8-sig")
                except UnicodeDecodeError:
                    text = content.decode(locale.getencoding())
                for line in text.splitlines():
                    if line.startswith(("import ", "import\t")):
                        declarations[startup] = content
                        break
                    if line.strip() and not line.startswith("#"):
                        input_report.report_probe(root / line.rstrip())
        except (OSError, UnicodeError) as error:
            input_report.refuse(
                f"Python startup inputs under {root} could not be read: {error}"
            )

    if declarations:
        from molt.python_external_custody import report_executable_declarations

        report_executable_declarations(declarations)

    for name in ("sitecustomize", "usercustomize"):
        loaded = sys.modules.get(name)
        if loaded is not None:
            if startup_state is None or loaded is not hook or name != "sitecustomize":
                input_report.refuse(f"unobserved Python startup customization: {name}")
        elif not sys.flags.no_site and (
            name == "sitecustomize" or site.ENABLE_USER_SITE
        ):
            # site discards a module whose import raised. A resolvable winner
            # without a completed import has no bound effects.
            spec = PathFinder.find_spec(name)
            if spec is not None and spec.origin:
                input_report.report_file(spec.origin)
                input_report.refuse(
                    f"external Python startup customization: {spec.origin}"
                )


def records_root(state_root: Path) -> Path:
    return state_root / "build_records" / _RECORD_NAMESPACE


def transient_root(state_root: Path) -> Path:
    """Where recorded builds keep their transient files: a product root."""
    return records_root(state_root) / _TRANSIENT_DIRNAME


@contextmanager
def recording(
    transient_parent: Path,
) -> Generator[InputLedger]:
    """Activate one ledger for the first build of this process.

    The racy bound is the process's start: modules, caches and worker state may
    hold bytes read before the build began.

    The build's temporary files and its workers' read logs live in one
    directory under ``transient_parent``, as Bazel gives each action a
    temporary directory in its output base. A file the build creates and
    removes in an input directory, such as the system temporary directory,
    changes that directory during the build and refuses the record. Normal
    scope exit removes only this allocation, fenced by its directory identity.
    An interrupted build can leave its allocation behind; without process-tree
    closure evidence, neither its age nor a missing parent authorizes deletion.
    """
    import tempfile

    from molt.process_birth import current_process_started_ns
    from molt.temporary_artifacts import OwnedTemporaryDirectory

    started = current_process_started_ns()
    ledger = InputLedger(started if started is not None else time.time_ns())
    if started is None:
        ledger.refuse("process start time unavailable")
    transient_parent.mkdir(parents=True, exist_ok=True)
    with OwnedTemporaryDirectory(prefix="build-", dir=transient_parent) as transient:
        log_dir = os.path.join(transient, "reads")
        temporary = os.path.join(transient, "temporary")
        os.mkdir(log_dir)
        os.mkdir(temporary)
        previous_temporary = tempfile.tempdir
        tempfile.tempdir = temporary
        input_report.install_sink(ledger, log_dir)
        try:
            yield ledger
        finally:
            input_report.remove_sink()
            tempfile.tempdir = previous_temporary
            input_report.merge_worker_logs(ledger, log_dir)
            # Every import of the recording has finished.
            ledger.bind_pending_bytecode()


def record_path(state_root: Path, key: str) -> Path:
    return records_root(state_root) / key[:2] / f"{key}{_RECORD_SUFFIX}"


def _publication_custody(paths: set[str], outputs: tuple[Path, ...]) -> set[str]:
    """The resolved observed paths the outputs' publications own: never inputs.

    An output's family (the output, its receipt, lock, journals and stages)
    is custody. A publication can also stage a stage, as the WASM backend
    output's copy does, or stage a whole directory, as the WASM deployment
    generation does beside its manifest. A path that is an owned stage of a
    custody path, or lies inside an owned stage directory, joins the custody
    until nothing changes. Only reserved staging names whose key names a
    custody path in the same directory qualify, by the staging-name
    authority; nothing is opened. Stages live beside what they stage, so only
    paths under an output's directory are examined, and each walk stops there.
    """
    from molt.artifact_publication import publication_family_members
    from molt.file_publication import (
        is_staged_file_path,
        staged_file_destination_key,
        staging_destination_key,
    )
    from molt.path_custody import resolved_host_path_key

    def owner_key(path: Path) -> tuple[str, str]:
        return resolved_host_path_key(path.parent), staging_destination_key(path)

    roots = {resolved_host_path_key(output.parent) for output in outputs}
    prefixes = tuple(root.rstrip(os.sep) + os.sep for root in roots)

    def nodes_below_root(path: str) -> list[Path]:
        nodes: list[Path] = []
        for node in (Path(path), *Path(path).parents):
            if resolved_host_path_key(node) in roots:
                return nodes
            nodes.append(node)
        return []

    candidates = {
        path: nodes
        for path in sorted(paths)
        if resolved_host_path_key(path).startswith(prefixes)
        and (nodes := nodes_below_root(path))
    }
    custody = {
        os.fspath(path)
        for path in publication_family_members(map(Path, candidates), outputs)
    }
    owners = {owner_key(path) for path in (*outputs, *map(Path, custody))}
    pending = [
        (path, nodes) for path, nodes in candidates.items() if path not in custody
    ]
    changed = True
    while changed:
        changed = False
        remaining = []
        for path, nodes in pending:
            if any(
                is_staged_file_path(node)
                and (
                    resolved_host_path_key(node.parent),
                    staged_file_destination_key(node),
                )
                in owners
                for node in nodes
            ):
                custody.add(path)
                owners.add(owner_key(Path(path)))
                changed = True
            else:
                remaining.append((path, nodes))
        pending = remaining
    return custody


def resolve_observed(
    ledger: InputLedger,
    excluded_roots: tuple[Path, ...],
    *,
    published_outputs: tuple[Path, ...] = (),
) -> None:
    """Turn the audit hook's observations into inputs.

    Only named product roots and the successfully published outputs (the
    selected output and the product family published beside it), each with
    the receipt, journals, lock and stages its publication keeps beside it,
    are products. Publication journal scans report custody at their own
    boundary. Independent listings of the same directory are still inputs.
    Pre-syscall audit events cannot prove write or
    directory-creation ownership. Explicit input reports are never excluded,
    even for a published output.
    """
    from molt.path_custody import resolved_host_path_key

    from molt.checkout_state import is_checkout_state_control_file

    ledger.bind_pending_bytecode()
    outputs = tuple(Path(os.path.realpath(path)) for path in published_outputs)
    observed = sorted(ledger.observed)
    resolved_paths = {name: os.path.realpath(name) for _kind, name in observed}
    custody = _publication_custody(set(resolved_paths.values()), outputs)
    roots = {
        resolved_host_path_key(os.path.realpath(root)).rstrip(os.sep) + os.sep
        for root in excluded_roots
    }
    for stage in ledger.build_stages:
        try:
            stage.lstat()
        except FileNotFoundError:
            # The publisher supplied this physical name. Resolving it again
            # could make a replacement symlink hide independent input reads.
            roots.add(resolved_host_path_key(stage) + os.sep)
        except OSError as error:
            ledger.refuse(f"unobservable build stage {stage}: {error}")
        else:
            ledger.refuse(f"build stage still exists: {stage}")
    excluded_prefixes = tuple(roots)
    # Only this resolution's completed chains prove that a failed lookup has
    # a generation boundary. Explicit probes may not have recorded one.
    completed_lookups: set[str] = set()

    def failed_lookup(name: str) -> None:
        chain: list[str] = []
        while name not in completed_lookups:
            outcome = resolved_probe(name)
            ledger.probe(name, outcome)
            chain.append(name)
            if outcome is not None and outcome[0]:
                # The path exists but its content-change token is unavailable.
                # A parent cannot substitute for that missing generation.
                ledger.refuse(f"unreportable lookup generation {name}")
                break
            parent = os.path.dirname(name)
            if parent == name:
                ledger.refuse(f"unreportable lookup boundary {name}")
                break
            if parent in completed_lookups:
                break
            token = stat_token(parent)
            if token is not None:
                if stat.S_ISDIR(token.mode):
                    if parent not in ledger.directories:
                        ledger.directory(parent, token)
                elif parent not in ledger.files:
                    # ENOTDIR can terminate at a file. Keep its typed token;
                    # it is not a directory listing dependency.
                    ledger.file(parent, token, None)
                chain.append(parent)
                break
            name = parent
        completed_lookups.update(chain)

    for kind, name in observed:
        resolved = resolved_paths[name]
        real = resolved_host_path_key(resolved)
        if resolved in custody:
            continue
        # A guarded child stamps the use of every checkout-state root its
        # environment selects (caches, scratch, targets, images); concurrent
        # processes rewrite those control files.
        if kind != "directory" and is_checkout_state_control_file(Path(resolved)):
            continue
        if (real + os.sep).startswith(excluded_prefixes):
            continue
        if real.startswith(("/dev/", "/proc/", "/sys/")):
            continue
        token = stat_token(name)
        if token is None:
            if name in ledger.files:
                # A reported file keeps its original generation; validation
                # already refuses its removal or an unreadable replacement.
                ledger.probe(name, resolved_probe(name))
            else:
                # Missing intermediate components are probes too. The nearest
                # stat-able ancestor supplies the racy-removal boundary.
                failed_lookup(name)
            continue
        if kind == "directory":
            if name not in ledger.directories:
                ledger.directory(name, token)
        elif stat.S_ISREG(token.mode):
            ledger.file(name, token, None)


def _wire_token(token: StatToken) -> _schema.StatToken:
    return _schema.StatToken(
        inode_hi=token.inode >> 64,
        inode_lo=token.inode & _U64_MASK,
        mode=token.mode,
        size=token.size,
        mtime_ns=token.mtime_ns,
        ctime_ns=token.ctime_ns,
    )


class _PathTable:
    """Interns paths as parent-linked components (the record's path table)."""

    def __init__(self) -> None:
        self.nodes: list[_schema.PathNode] = []
        self._index: dict[tuple[int, bytes], int] = {}

    def intern(self, path: Path | str) -> int:
        node = _schema.NO_PATH
        for name in os.fsencode(path).split(_SEP):
            key = (node, name)
            found = self._index.get(key)
            if found is None:
                found = len(self.nodes)
                self.nodes.append(_schema.PathNode(parent=node, name=name))
                self._index[key] = found
            node = found
        return node


def _probe_row(
    table: _PathTable, name: str, outcome: ProbeOutcome, *, exact: bool
) -> _schema.ProbeRow:
    path = table.intern(name)
    target, error, file_type = _schema.NO_PATH, 0, 0
    if outcome is None:
        kind = _schema.ProbeKind.ENTRY_ABSENT if exact else _schema.ProbeKind.ABSENT
    elif outcome[0]:
        kind = _schema.ProbeKind.ENTRY_RESOLVED if exact else _schema.ProbeKind.RESOLVED
        target, file_type = table.intern(outcome[0]), outcome[1]
    else:
        kind, error = _schema.ProbeKind.FAILED, outcome[1]
    return _schema.ProbeRow(
        path=path, kind=kind, errno=error, target=target, file_type=file_type
    )


# The racy inputs a refusal names before it counts the rest.
RACY_INPUTS_SHOWN = 5


def write_record(
    path: Path, key: bytes, ledger: InputLedger, *, output: BuildOutputSelection
) -> str | None:
    """Publish the record of a build that produced ``output``.

    Returns why no record was written: a ledger refusal, a racy input, a
    lookup that changed during the build, or a failed write. Python reads no
    record: the native launcher's check (runtime/molt-launcher) re-validates
    every row on every hit, so an input that changed during the build makes
    the record's first check a miss.
    """
    from molt.checkout_state import use_stamp_path

    # No record holds an unbound cache: this binds what the executed-code
    # report added after the recording closed.
    ledger.bind_pending_bytecode()
    if ledger.refusals:
        return ledger.refusals[0]
    if ledger.pending_reads():
        return "pending captured read receipt"
    racy = ledger.racy_inputs()
    if racy:
        # Name every racy input up to a bound, so one refusal shows each cause.
        shown = ", ".join(racy[:RACY_INPUTS_SHOWN])
        more = len(racy) - RACY_INPUTS_SHOWN
        suffix = f" (and {more} more)" if more > 0 else ""
        return f"input changed after the recording process started: {shown}{suffix}"
    linked_selection = ledger.output_selections.get(BuildOutputRole.LINKED_WASM)
    product_paths = () if ledger.products is None else ledger.products.paths()
    probes = dict(ledger.probes)
    listed: dict[Path, tuple[_schema.ListingEntry, ...]] = {}
    try:
        for owner in ledger.import_topologies.values():
            facts = owner.build_record_facts()
            for lookup, outcome in facts.probes.items():
                name = os.fspath(lookup)
                if probes.setdefault(name, outcome) != outcome:
                    return f"input changed during the build: lookup {name}"
            for directory, entries in facts.listings.items():
                if listed.setdefault(directory, entries) != entries:
                    return f"input changed during the build: listing {directory}"
        selections = [output]
        output.verify()
        if linked_selection is not None:
            linked_selection.verify()
            if linked_selection.publication_path(product_paths) not in product_paths:
                return "selected WASM link output is not a published product"
            selections.append(linked_selection)
        for selection in selections:
            for lookup in selection.lookups():
                name = os.fspath(lookup)
                outcome = resolved_probe(name)
                if probes.setdefault(name, outcome) != outcome:
                    return f"input changed during the build: lookup {name}"
    except (OSError, ValueError) as exc:
        return str(exc)
    output_token = stat_token(output.path)
    if output_token is None or not stat.S_ISREG(output_token.mode):
        return f"output {output.path} is not a regular file"
    table = _PathTable()
    stamp = use_stamp_path(Path(sys.prefix))
    consumer = output.path
    products: list[_schema.ProductRow] = []
    if ledger.products is not None:
        if output.publication_path(product_paths) not in product_paths:
            return "selected output is not one of the published products"
        consumer = ledger.products.consumer
        published = dict(ledger.products.publication_tokens)
        for _role, product in sorted(
            ledger.products.products, key=lambda item: os.fsencode(item[1])
        ):
            token = stat_token(product)
            if token is None or not stat.S_ISREG(token.mode):
                return f"product {product} is not a regular file"
            if published and token != published[product]:
                return f"product {product} changed after publication"
            products.append(
                _schema.ProductRow(path=table.intern(product), token=_wire_token(token))
            )
    record = _schema.BuildRecord(
        schema_digest=_schema.SCHEMA_DIGEST,
        key=key,
        paths=(),
        output=table.intern(output.path),
        output_token=_wire_token(output_token),
        consumer=table.intern(consumer),
        result_json=ledger.result_json,
        warnings=tuple(ledger.warnings),
        late_tir=ledger.late_tir_facts,
        products=tuple(products),
        files=tuple(
            _schema.FileRow(
                path=table.intern(name),
                token=_wire_token(fact.token),
                validation=_schema.FileValidation.CHECKSUM
                if fact.evidence & (FileEvidence.CONSUMED | FileEvidence.BYTECODE)
                else _schema.FileValidation.METADATA,
                sha256=None if fact.sha256 is None else bytes.fromhex(fact.sha256),
            )
            for name, fact in sorted(
                ledger.files.items(), key=lambda item: os.fsencode(item[0])
            )
        ),
        directories=tuple(
            _schema.DirectoryRow(path=table.intern(name), token=_wire_token(token))
            for name, token in sorted(
                ledger.directories.items(), key=lambda item: os.fsencode(item[0])
            )
        ),
        probes=tuple(
            _probe_row(table, name, rows[name], exact=exact)
            for name in sorted(
                probes.keys() | ledger.entry_probes.keys(), key=os.fsencode
            )
            for exact, rows in ((False, probes), (True, ledger.entry_probes))
            if name in rows
        ),
        listings=tuple(
            _schema.ListingRow(path=table.intern(directory), entries=entries)
            for directory, entries in sorted(
                listed.items(), key=lambda pair: os.fsencode(pair[0])
            )
        ),
        use_stamp=None if stamp is None else os.fsencode(stamp),
        # This process runs checkout-state and cache maintenance right after
        # the build (`build_command._in_build_scope`).
        maintained_at_ns=time.time_ns(),
    )
    record = msgspec.structs.replace(record, paths=tuple(table.nodes))
    encoded = _ENCODER.encode(record)
    if len(encoded) > _schema.MAX_BUILD_RECORD_BYTES:
        return f"build record exceeds {_schema.MAX_BUILD_RECORD_BYTES} bytes"
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        file_publication.atomic_write_bytes(
            path,
            encoded,
            durability=file_publication.PublicationDurability.RECONSTRUCTIBLE,
        )
    except OSError as error:
        return f"record write failed: {error}"
    from molt.build_record_handoff import publication_destination

    if (destination := publication_destination()) is not None:
        from hashlib import sha256

        try:
            with destination.open("x", encoding="utf-8") as publication:
                json.dump(
                    dict(
                        record_path=os.fspath(path),
                        key=list(key),
                        sha256=list(sha256(encoded).digest()),
                    ),
                    publication,
                )
        except OSError:
            pass  # The admitted build already succeeded, independently of export.
    trim_if_due(path.parent.parent)
    return None


def trim_if_due(records_root: Path) -> None:
    """Delete records unused for a week, at most once an hour.

    Concurrent trims are harmless: each deletion is idempotent, and a reader
    that loses its record to a trim sees a miss.
    """
    marker = records_root / _TRIM_MARKER
    now = time.time_ns()
    try:
        if now - os.stat(marker).st_mtime_ns < _RECORD_REFRESH_INTERVAL_NS:
            return
    except FileNotFoundError:
        pass
    except OSError:
        return
    try:
        marker.touch()
        shards = list(os.scandir(records_root))
    except OSError:
        return
    for shard in shards:
        if shard.name == _TRANSIENT_DIRNAME:
            # Execution scratch is not a cache record. Age does not prove
            # that its writers have exited, including after parent death.
            continue
        if not shard.is_dir(follow_symlinks=False):
            continue
        try:
            entries = list(os.scandir(shard.path))
        except OSError:
            continue
        for entry in entries:
            try:
                if (
                    now - entry.stat(follow_symlinks=False).st_mtime_ns
                    > _RECORD_UNUSED_LIMIT_NS
                ):
                    os.unlink(entry.path)
            except OSError:
                continue
