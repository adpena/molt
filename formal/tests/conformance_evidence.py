"""Durable first-divergence receipts for the executable formal checks."""

from dataclasses import dataclass
from hashlib import file_digest, sha256
import json
from math import copysign
import os
import re
from pathlib import Path
import subprocess
import sys
import tempfile


_BINARY_DIGESTS: dict[Path, tuple[tuple[int, ...], str]] = {}


def _binary_identity(stat_result):
    return (
        stat_result.st_dev,
        stat_result.st_ino,
        stat_result.st_size,
        stat_result.st_mtime_ns,
        stat_result.st_ctime_ns,
    )


@dataclass(frozen=True)
class BinaryWitness:
    """Bind a local executable across a controlled replay; not hostile attestation."""

    launch_path: Path
    path: Path
    identity: tuple[int, ...]
    digest: str

    @classmethod
    def read(cls, executable):
        launch_path = Path.cwd() / Path(executable)
        path = launch_path.resolve(strict=True)
        with path.open("rb") as handle:
            identity = _binary_identity(os.fstat(handle.fileno()))
            if (cached := _BINARY_DIGESTS.get(path)) is not None and cached[
                0
            ] == identity:
                checksum = cached[1]
            else:
                checksum = file_digest(handle, "sha256").hexdigest()
            if identity != _binary_identity(os.fstat(handle.fileno())):
                raise ValueError("candidate binary changed during digest read")
            witness = cls(launch_path, path, identity, checksum)
            witness.check_unchanged()
            _BINARY_DIGESTS[path] = (identity, checksum)
            return witness

    def check_unchanged(self):
        try:
            resolved = self.launch_path.resolve(strict=True)
            current = _binary_identity(self.launch_path.stat())
        except OSError as exc:
            raise ValueError("replay executable disappeared") from exc
        if resolved != self.path or current != self.identity:
            raise ValueError("replay executable changed")

    def run(self, args, *, check=False, **options):
        self.check_unchanged()
        try:
            return subprocess.run([self.launch_path, *args], check=check, **options)
        finally:
            self.check_unchanged()


def binary_digest(executable):
    return BinaryWitness.read(executable).digest


def _same_observation(expected, observed):
    """Compare wire types and nested values, not Python's numeric coercions."""
    kind = type(expected)
    if kind is not type(observed):
        return False
    if kind is dict:
        return expected.keys() == observed.keys() and all(
            _same_observation(value, observed[key]) for key, value in expected.items()
        )
    if kind in (list, tuple):
        return len(expected) == len(observed) and all(
            _same_observation(left, right) for left, right in zip(expected, observed)
        )
    if kind is float and expected == 0.0 and observed == 0.0:
        return copysign(1.0, expected) == copysign(1.0, observed)
    return expected == observed


def _canonical(value):
    return json.dumps(
        value, ensure_ascii=True, sort_keys=True, separators=(",", ":")
    ).encode()


def _write_receipt(directory, name, encoded):
    output = Path(directory)
    output.mkdir(parents=True, exist_ok=True)
    target = output / f"{name}-{sha256(encoded).hexdigest()}.json"
    with tempfile.NamedTemporaryFile(mode="wb", dir=output, delete=False) as handle:
        temporary = Path(handle.name)
        handle.write(encoded + b"\n")
    temporary.replace(target)


def require_equal(
    executable,
    operation,
    case,
    expected,
    observed,
    *,
    boundary="lean_spec",
    kind="behavior_mismatch",
    index=None,
):
    if _same_observation(expected, observed):
        return
    case_hash = sha256(
        json.dumps(case, sort_keys=True, separators=(",", ":")).encode()
    ).hexdigest()
    record = {
        "schema": "molt.conformance.divergence.v1",
        "boundary": boundary,
        "kind": kind,
        "operation": operation,
        "cpython": sys.version.split()[0],
        "candidate_revision": os.environ.get("MOLT_CONFORMANCE_REVISION"),
        "candidate_sha256": binary_digest(executable),
        "case_index": index,
        "case_sha256": case_hash,
        "case": case,
        "expected": expected,
        "observed": observed,
    }
    encoded = json.dumps(record, ensure_ascii=True, sort_keys=True)
    print("MOLT_CONFORMANCE_DIVERGENCE " + encoded, file=sys.stderr)
    output = os.environ.get("MOLT_CONFORMANCE_EVIDENCE_DIR")
    if output:
        _write_receipt(output, boundary, encoded.encode())
    raise AssertionError(
        f"{boundary} {operation}: {kind} at case {index} ({case_hash[:12]})"
    )


def require_unique_json_keys(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"ambiguous JSON object key {key!r}")
        result[key] = value
    return result


def read_reply(executable, operation, result, count):
    require_equal(
        executable,
        operation,
        {"batch_size": count},
        0,
        result.returncode,
        kind="execution_error",
    )
    try:
        reply = json.loads(result.stdout, object_pairs_hook=require_unique_json_keys)
    except (ValueError, TypeError):
        reply = None
    version = reply.get("version") if isinstance(reply, dict) else None
    require_equal(
        executable,
        operation,
        {"batch_size": count},
        1,
        version,
        kind="protocol_error",
    )
    outputs = reply.get("outputs")
    require_equal(
        executable,
        operation,
        {"batch_size": count},
        count,
        len(outputs) if isinstance(outputs, list) else None,
        kind="protocol_error",
    )
    return outputs


def compare_rows(executable, operation, cases, expected, observed):
    for index, (case, wanted, actual) in enumerate(
        zip(cases, expected, observed, strict=True)
    ):
        require_equal(executable, operation, case, wanted, actual, index=index)


def reference_source_root(name):
    """Admit formal sources and single-file differential witnesses only."""
    parts = Path(name).parts
    if ".." in parts or Path(name).is_absolute():
        return None
    if len(parts) > 1 and parts[0] == "formal":
        return Path("formal")
    if (
        len(parts) > 2
        and parts[:2] == ("tests", "differential")
        and Path(name).suffix == ".py"
    ):
        return Path("tests/differential")
    return None


@dataclass(frozen=True)
class CapturedWitness:
    """A reviewed, standalone source witness with an immutable execution input."""

    path: Path
    source: bytes

    @classmethod
    def read(cls, path):
        resolved = Path(path).resolve(strict=True)
        return cls(resolved, resolved.read_bytes())

    @property
    def digest(self):
        return sha256(self.source).hexdigest()

    def namespace(self, bindings=None):
        # Witnesses in this route expose functions or top-level observations;
        # work relying on runpy path/module installation uses its own adapter.
        scope = dict(bindings or {})
        scope.update(
            __name__="<run_path>",
            __file__=str(self.path),
            __package__="",
            __spec__=None,
            __loader__=None,
            __cached__=None,
        )
        exec(compile(self.source, str(self.path), "exec", dont_inherit=True), scope)
        return scope


def record_reference_pass(
    executable,
    operation,
    cases,
    expected,
    observed,
    source_paths,
    *,
    executed_fixture=None,
    executed_fixture_sha256=None,
    fixture_observation_id=None,
    validated_sources: tuple[CapturedWitness, ...] = (),
    executable_witnesses: tuple[BinaryWitness, BinaryWitness] | None = None,
):
    """Record an exact successful reference batch, never a compiled product run."""
    directory = os.environ.get("MOLT_CONFORMANCE_EVIDENCE_DIR")
    if not directory:
        return
    root = Path(__file__).resolve().parents[2]
    sources = {}
    captures = {item.path: item.digest for item in validated_sources}
    if len(captures) != len(validated_sources):
        raise ValueError("duplicate captured reference input")
    for location in source_paths:
        path = Path(location).resolve(strict=True)
        relative = path.relative_to(root).as_posix()
        if reference_source_root(relative) is None or relative in sources:
            raise ValueError(f"invalid or duplicate formal reference input: {relative}")
        current = sha256(path.read_bytes()).hexdigest()
        if path in captures and captures.pop(path) != current:
            raise ValueError(f"captured reference input changed: {relative}")
        sources[relative] = current
    if captures:
        raise ValueError("captured reference input absent from receipt")
    if not cases or len(cases) != len(expected) or len(cases) != len(observed):
        raise ValueError(
            "a positive reference batch requires nonempty, complete inputs and outputs"
        )
    expected_hash = sha256(_canonical(expected)).hexdigest()
    observed_hash = sha256(_canonical(observed)).hexdigest()
    if expected_hash != observed_hash:
        raise ValueError("a positive reference batch must have identical typed outputs")
    if executable_witnesses is None:
        model_hash, oracle_hash = (
            binary_digest(executable),
            binary_digest(sys.executable),
        )
    else:
        model, oracle = executable_witnesses
        if (model.launch_path, oracle.launch_path) != (
            Path.cwd() / Path(executable),
            Path.cwd() / Path(sys.executable),
        ):
            raise ValueError("replay executable witnesses do not match receipt")
        model_hash, oracle_hash = model.digest, oracle.digest
    record = {
        "schema": "molt.conformance.reference-pass.v1",
        "boundary": "lean_spec",
        "operation": operation,
        "version": sys.version.split()[0],
        "model_executable_sha256": model_hash,
        "oracle_executable_sha256": oracle_hash,
        "claimed_revision": os.environ.get("MOLT_CONFORMANCE_REVISION"),
        "inputs_sha256": sha256(_canonical(cases)).hexdigest(),
        "output_sha256": expected_hash,
        "case_count": len(cases),
        "sources": dict(sorted(sources.items())),
    }
    if executed_fixture is not None:
        fixture = (
            Path(executed_fixture).resolve(strict=True).relative_to(root).as_posix()
        )
        if (
            reference_source_root(fixture) != Path("tests/differential")
            or fixture not in sources
        ):
            raise ValueError("executed fixture must be a bound differential program")
        if sources[fixture] != executed_fixture_sha256:
            raise ValueError("executed fixture bytes differ from the bound source")
        record["executed_fixture"] = fixture
    elif executed_fixture_sha256 is not None:
        raise ValueError("executed fixture digest requires a fixture")
    if fixture_observation_id is not None:
        if (
            executed_fixture is None
            or type(fixture_observation_id) is not str
            or not re.fullmatch(r"[a-z0-9][a-z0-9_.-]{0,127}", fixture_observation_id)
        ):
            raise ValueError(
                "an observation projection requires a valid ID and executed fixture"
            )
        record["fixture_observation_id"] = fixture_observation_id
    if executable_witnesses is not None:
        for witness in executable_witnesses:
            witness.check_unchanged()
    _write_receipt(directory, "reference-pass", _canonical(record))


def read_sccp_reply(executable, pairs, *, timeout=60):
    request = json.dumps(pairs, separators=(",", ":")).encode("ascii")
    batch = {"batch_size": len(pairs), "request_sha256": sha256(request).hexdigest()}

    def snippet(raw):
        raw = raw or b""
        return {
            "prefix": raw[:512].decode("utf-8", errors="replace"),
            "bytes": len(raw),
        }

    def check(case, expected, observed, kind, *, index=None):
        require_equal(
            executable,
            "int.divmod",
            case,
            expected,
            observed,
            boundary="rust_sccp",
            kind=kind,
            index=index,
        )

    try:
        result = subprocess.run(
            [executable],
            input=request,
            capture_output=True,
            timeout=timeout,
            check=False,
        )
    except subprocess.TimeoutExpired as err:
        check(
            batch,
            {"returncode": 0},
            {
                "timeout": timeout,
                "stdout": snippet(err.stdout),
                "stderr": snippet(err.stderr),
            },
            "execution_error",
        )
    except OSError as err:
        check(
            batch,
            {"returncode": 0},
            {
                "error": type(err).__name__,
                "errno": err.errno,
            },
            "execution_error",
        )
    if result.returncode != 0:
        check(
            batch,
            {"returncode": 0},
            {
                "returncode": result.returncode,
                "stdout": snippet(result.stdout),
                "stderr": snippet(result.stderr),
            },
            "execution_error",
        )

    try:
        reply = json.loads(result.stdout)
    except (ValueError, RecursionError):
        check(
            batch,
            {"reply": "JSON array"},
            {
                "stdout": snippet(result.stdout),
                "stderr": snippet(result.stderr),
            },
            "protocol_error",
        )
    check(
        batch,
        len(pairs),
        len(reply) if isinstance(reply, list) else None,
        "protocol_error",
    )
    for index, (pair, row) in enumerate(zip(pairs, reply, strict=True)):
        if not (
            isinstance(row, list)
            and len(row) == 2
            and all(
                value is None
                or (type(value) is int and -(1 << 63) <= value < (1 << 63))
                for value in row
            )
        ):
            check(
                dict(batch, input=pair),
                {"row": "two signed i64 or null values"},
                {"stdout": snippet(result.stdout)},
                "protocol_error",
                index=index,
            )
    return reply
