"""Early cutoff for unchanged builds (docs/design/build_early_cutoff.md).

Each input authority reports what it reads through `molt.input_report` when it
reads it; an audit hook observes the reads no authority reports. This module
owns the ledger those facts reach, the request key and the record. A successful
build whose ledger holds no refusal and no racy input records those facts with
the token of the binary it published. The next build of the same request
re-checks metadata inputs by stat and consumed source bytes by checksum: when
every input matches and the binary is untouched, the build is complete. A
changed metadata token with a recorded digest falls back to a digest compare,
so a `touch` costs one hash. Anything unproven means a full build.
"""

from __future__ import annotations

import hashlib
import json
import os
import stat
import threading
import time
from collections.abc import Generator, Mapping
from contextlib import contextmanager, nullcontext
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, assert_never

from molt import file_publication, input_report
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
from enum import StrEnum

_SCHEMA = "molt-build-record-v18"
_RECORD_NAMESPACE = _SCHEMA.removeprefix("molt-build-record-")
# Keys that name the terminal or login session. No build step reads them for
# its artifact (`TERM` only styles progress output); they change between
# shells and would defeat every hit. Everything else is keyed, `PWD` included:
# compilers may take the debug-info directory from it.
_SESSION_ENVIRONMENT_KEYS = frozenset(
    {
        "_",
        # The agent's execution request id changes on every shell command.
        "CODEX_TOOL_CALL_ID",
        "COLORTERM",
        "COLUMNS",
        "ITERM_PROFILE",
        "ITERM_SESSION_ID",
        "LINES",
        "OLDPWD",
        # pytest's temporary root, which the memory guard rebinds to each
        # guarded child's scratch lease; only pytest reads it.
        "PYTEST_DEBUG_TEMPROOT",
        "SECURITYSESSIONID",
        "SHLVL",
        "SSH_AGENT_PID",
        "SSH_AUTH_SOCK",
        "TERM",
        "TERM_PROGRAM",
        "TERM_PROGRAM_VERSION",
        "TERM_SESSION_ID",
        "TMUX",
        "TMUX_PANE",
        "__CFBundleIdentifier",
        "__CF_USER_TEXT_ENCODING",
    }
)
# Records unused this long are trimmed; a hit refreshes its record's mtime at
# most once per interval, and trimming runs at most once per interval.
_RECORD_UNUSED_LIMIT_NS = 7 * 24 * 3600 * 1_000_000_000
_RECORD_REFRESH_INTERVAL_NS = 3600 * 1_000_000_000
_TRIM_MARKER = ".trimmed"
# Each recorded build's own transient files, beside the records it writes.
_TRANSIENT_DIRNAME = ".transient"


def _file_sha256(path: Path | str) -> str | None:
    from molt.toolchain_identity import stable_file_sha256

    try:
        return stable_file_sha256(Path(path), label="build record input")
    except (OSError, ValueError):
        return None


class FileValidation(StrEnum):
    METADATA = "metadata"
    CHECKSUM = "checksum"


def _record_path(value: object) -> Path:
    if not isinstance(value, str) or not value or "\0" in value:
        raise ValueError("invalid recorded path")
    path = Path(value)
    if not path.is_absolute():
        raise ValueError("recorded path is not absolute")
    return path


@dataclass(frozen=True, slots=True)
class BuildProducts:
    """The files a successful build published beside its selected output.

    ``products`` maps each result artifact role to the absolute path the
    result promises; ``consumer`` names the product a user runs. A WASM build
    publishes a family (module, linked module, deployment manifest, optimizer
    attestation); its record is current only while every member keeps the
    token the build left. A native binary build publishes only its selected
    output and reports no family.
    """

    consumer: Path
    products: tuple[tuple[str, Path], ...]
    publication_tokens: tuple[tuple[Path, StatToken], ...] = ()

    @classmethod
    def from_payload(cls, value: object) -> BuildProducts:
        if not isinstance(value, dict) or set(value) not in (
            {"consumer", "products"},
            {"consumer", "products", "publication_tokens"},
        ):
            raise ValueError("invalid build products")
        raw = value["products"]
        if not isinstance(raw, dict) or not raw:
            raise ValueError("build products must name at least one file")
        products = []
        for role, path in sorted(raw.items()):
            if not isinstance(role, str) or not role:
                raise ValueError("invalid build product role")
            products.append((role, _record_path(path)))
        consumer = _record_path(value["consumer"])
        paths = {path for _role, path in products}
        if consumer not in paths:
            raise ValueError("build consumer is not one of its products")
        tokens: tuple[tuple[Path, StatToken], ...] = ()
        if "publication_tokens" in value:
            raw_tokens = value["publication_tokens"]
            if not isinstance(raw_tokens, dict):
                raise ValueError("invalid build publication tokens")
            tokens = tuple(
                sorted(
                    (_record_path(path), StatToken.from_payload(token))
                    for path, token in raw_tokens.items()
                )
            )
            if {path for path, _token in tokens} != paths:
                raise ValueError("build publication tokens do not cover its products")
        return cls(consumer, tuple(products), tokens)

    def paths(self) -> tuple[Path, ...]:
        return tuple(path for _role, path in self.products)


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
    refusals: list[str] = field(default_factory=list)
    # ("file" | "directory", absolute path) seen by the audit
    # hook; resolved against the excluded roots when the record is written.
    observed: set[tuple[str, str]] = field(default_factory=set)
    build_stages: set[Path] = field(default_factory=set)
    output_selections: dict[BuildOutputRole, BuildOutputSelection] = field(
        default_factory=dict
    )
    products: BuildProducts | None = None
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

    def probe(self, path: Path | str, outcome: ProbeOutcome) -> None:
        name = os.fspath(path)
        with self._lock:
            if name in self.probes and self.probes[name] != outcome:
                self.refusals.append(f"lookup changed during the build: {name}")
            self.probes[name] = outcome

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

    def racy_inputs(self) -> list[str]:
        """Inputs whose content changed within the racy window of the
        recording process's start: their token cannot prove what it read."""
        limit = self.started_ns - DIGEST_RACY_WINDOW_NS
        racy = [
            name
            for name, fact in self.files.items()
            if fact.token.ctime_ns >= limit
            and (fact.evidence != FileEvidence.CONSUMED or fact.sha256 is None)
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


def transient_root(state_root: Path) -> Path:
    """Where recorded builds keep their transient files: a product root."""
    return state_root / "build_records" / _RECORD_NAMESPACE / _TRANSIENT_DIRNAME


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


def request_key(
    arguments: Mapping[str, Any],
    *,
    environment: Mapping[str, str],
    cwd: str,
    interpreter: str,
    interpreter_version: str,
    host: Mapping[str, str],
) -> str | None:
    """Identity of one build request, or None when it is not plain data.

    The environment is keyed whole except terminal-session names and the
    registry's output-neutral names: a guarded build carries a fresh guard
    token, marker and scratch lease, and memory budgets measured at launch.
    """
    from molt.dx import generated_session_id
    from molt.environment_registry import load_registry

    # The registry loads only when a MOLT_* name is set, as at CLI start.
    registry = (
        load_registry() if any(key.startswith("MOLT_") for key in environment) else None
    )
    excluded = _SESSION_ENVIRONMENT_KEYS
    if generated_session_id(environment):
        # DX gives each process a routing label while selecting the same
        # unpinned Cargo target and user output layout.
        excluded = excluded | {"MOLT_SESSION_ID"}
    material = {
        "schema": "molt-build-record-v10",
        "arguments": dict(arguments),
        "cwd": cwd,
        "interpreter": interpreter,
        "interpreter_version": interpreter_version,
        "host": dict(host),
        "environment": {
            key: value
            for key, value in environment.items()
            if key not in excluded
            and not (
                registry is not None
                and key.startswith("MOLT_")
                and registry.is_output_neutral(key)
            )
        },
    }
    try:
        encoded = json.dumps(
            material, sort_keys=True, separators=(",", ":"), allow_nan=False
        )
    except (TypeError, ValueError):
        return None
    return hashlib.sha256(encoded.encode("utf-8")).hexdigest()


def record_path(state_root: Path, key: str) -> Path:
    return state_root / "build_records" / _RECORD_NAMESPACE / key[:2] / f"{key}.json"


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


def _first_change(
    files: list[list[Any]],
    directories: list[list[Any]],
    probes: list[list[Any]],
) -> str | None:
    """The first recorded input that no longer matches, or None."""
    for name, token in directories:
        if stat_token(name) != StatToken.from_payload(token):
            return f"directory {name}"
    for name, outcome in probes:
        expected = None if outcome is None else (outcome[0], outcome[1])
        if resolved_probe(name) != expected:
            return f"lookup {name}"
    for name, token, sha256, mode in files:
        recorded = StatToken.from_payload(token)
        validation = FileValidation(mode)
        current = stat_token(name)
        if validation is FileValidation.CHECKSUM:
            if (
                not isinstance(sha256, str)
                or len(sha256) != 64
                or any(c not in "0123456789abcdef" for c in sha256)
            ):
                raise ValueError(f"invalid checksum input {name}")
            if (
                current is None
                or current.size != recorded.size
                or _file_sha256(name) != sha256
            ):
                return f"file {name}"
            continue
        if validation is not FileValidation.METADATA:
            assert_never(validation)
        if current == recorded:
            continue
        # A rewritten file with equal bytes (a touch, a checkout) is unchanged
        # when its content digest was recorded.
        if (
            sha256 is None
            or current is None
            or current.size != recorded.size
            or _file_sha256(name) != sha256
        ):
            return f"file {name}"
    return None


def write_record(
    path: Path, key: str, ledger: InputLedger, *, output: BuildOutputSelection
) -> str | None:
    """Publish the record of a build that produced ``output``.

    Returns why no record was written: a ledger refusal, a racy input, an
    input that no longer matches what the build read, or a failed write.
    """
    if ledger.refusals:
        return ledger.refusals[0]
    if ledger.pending_reads():
        return "pending captured read receipt"
    racy = ledger.racy_inputs()
    if racy:
        return f"input changed after the recording process started: {racy[0]}"
    files = [
        [
            name,
            fact.token.payload(),
            fact.sha256,
            FileValidation.CHECKSUM
            if fact.evidence & FileEvidence.CONSUMED
            else FileValidation.METADATA,
        ]
        for name, fact in sorted(ledger.files.items())
    ]
    directories = [
        [name, token.payload()] for name, token in sorted(ledger.directories.items())
    ]
    probes = [
        [name, None if outcome is None else list(outcome)]
        for name, outcome in sorted(ledger.probes.items())
    ]
    changed = _first_change(files, directories, probes)
    if changed is not None:
        return f"input changed during the build: {changed}"
    linked_selection = ledger.output_selections.get(BuildOutputRole.LINKED_WASM)
    product_paths = () if ledger.products is None else ledger.products.paths()
    publication_path = output.publication_path(product_paths)
    try:
        import_topologies = [
            owner.record() for owner in ledger.import_topologies.values()
        ]
        output.verify()
        if linked_selection is not None:
            linked_selection.verify()
            if linked_selection.publication_path(product_paths) not in product_paths:
                return "selected WASM link output is not a published product"
    except (OSError, ValueError) as exc:
        return str(exc)
    output_token = stat_token(output.path)
    if output_token is None or not stat.S_ISREG(output_token.mode):
        return f"output {output.path} is not a regular file"
    products: list[list[object]] = []
    consumer = output.path
    if ledger.products is not None:
        if publication_path not in product_paths:
            return "selected output is not one of the published products"
        consumer = ledger.products.consumer
        published = dict(ledger.products.publication_tokens)
        for role, product in ledger.products.products:
            token = stat_token(product)
            if token is None or not stat.S_ISREG(token.mode):
                return f"product {product} is not a regular file"
            if published and token != published[product]:
                return f"product {product} changed after publication"
            products.append([role, os.fspath(product), token.payload()])
    payload = {
        "schema": _SCHEMA,
        "key": key,
        "output": {
            "selection": output.to_dict(),
            "token": output_token.payload(),
            "consumer": os.fspath(consumer),
            "products": products,
            **(
                {"linked_selection": linked_selection.to_dict()}
                if linked_selection is not None
                else {}
            ),
        },
        "files": files,
        "directories": directories,
        "probes": probes,
        "import_topologies": import_topologies,
    }
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        file_publication.atomic_write_bytes(
            path,
            json.dumps(payload, separators=(",", ":")).encode("utf-8"),
            durability=file_publication.PublicationDurability.RECONSTRUCTIBLE,
        )
    except OSError as error:
        return f"record write failed: {error}"
    trim_if_due(path.parent.parent)
    return None


@dataclass(frozen=True, slots=True)
class BuildRecordHit:
    output: Path
    # The product a user runs: the selected output, or a member of its family.
    consumer: Path | None = None
    products: tuple[tuple[str, Path], ...] = ()


def check(
    path: Path,
    key: str,
    *,
    linked_output: str | None = None,
) -> BuildRecordHit | str:
    """The verified output when current, otherwise the first difference.

    Current means every recorded input matches and ``output`` still holds the
    binary that build published. Never raises.
    """
    try:
        metadata = os.stat(path)
        with open(path, "rb") as handle:
            payload = json.loads(handle.read())
        if not isinstance(payload, dict):
            return "unreadable record: expected a JSON object"
        if payload.get("schema") != _SCHEMA or payload.get("key") != key:
            return "no record for this request"
        recorded_output = payload["output"]
        selection = BuildOutputSelection.from_dict(recorded_output["selection"])
        tokens = [
            ("output", selection.path, StatToken.from_payload(recorded_output["token"]))
        ]
        consumer = _record_path(recorded_output["consumer"])
        products = recorded_output["products"]
        if not isinstance(products, list):
            return "unreadable record: invalid products"
        product_roles: dict[str, Path] = {}
        for role, product, token in products:
            if not isinstance(role, str) or not role or role in product_roles:
                return "unreadable record: invalid product role"
            product_path = _record_path(product)
            product_roles[role] = product_path
            tokens.append(("product", product_path, StatToken.from_payload(token)))
        product_paths = set(product_roles.values())
        recorded_linked = recorded_output.get("linked_selection")
        linked_selection = None
        if linked_output is not None:
            if recorded_linked is None:
                return "no named WASM link output for this request"
            linked_selection = BuildOutputSelection.from_dict(recorded_linked)
            if linked_selection.output != linked_output:
                return "named WASM link output differs from the request"
            if linked_selection.publication_path(product_paths) not in product_paths:
                return "unreadable record: named WASM link output is not a product"
        elif recorded_linked is not None:
            return "unexpected named WASM link output"
        if consumer != selection.path and consumer not in product_paths:
            return "unreadable record: consumer is not a product"
        # Only a multi-file publication has a journal and an existing lock.
        # Creating a lock for a standalone binary would itself change the
        # directory generation an independent input probe may depend on.
        if product_roles:
            from molt.artifact_publication import publication_locks

            custody = publication_locks(member for _role, member, _token in tokens)
        else:
            custody = nullcontext()
        with custody:
            selection.verify()
            if linked_selection is not None:
                linked_selection.verify()
            for role, member, expected in tokens:
                if stat_token(member) != expected:
                    return f"{role} {member} changed"
            changed = _first_change(
                payload["files"], payload["directories"], payload["probes"]
            )
            if changed is not None:
                return changed
            topologies = payload["import_topologies"]
            if not isinstance(topologies, list):
                return "unreadable record: invalid import topologies"
            if topologies:
                from molt.cli.python_import_topology import PythonImportTopology

                for topology in topologies:
                    PythonImportTopology.from_record(topology)
            if time.time_ns() - metadata.st_mtime_ns > _RECORD_REFRESH_INTERVAL_NS:
                os.utime(path)
        return BuildRecordHit(selection.path, consumer, tuple(product_roles.items()))
    except FileNotFoundError:
        return "no record for this request"
    except (
        OSError,
        ValueError,
        TypeError,
        KeyError,
        IndexError,
        OverflowError,
        RecursionError,
    ) as error:
        return f"unreadable record: {error}"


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
