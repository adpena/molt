#!/usr/bin/env python3
"""Record the Python discovery producer's behavior as vectors for the Rust core.

HF-938's closed-world core (`runtime/molt-discovery/src/closed_world`) is
checked against what the Python producer computes while it still exists
(rsolve.core.design.md Section 9, vector custody B4). This tool runs one
`molt build` up to its module graph and records, for every fresh source scan
and every module analysis, its exact inputs and outputs:

- ``scans.jsonl``: one line per distinct scan (source digest, unit, premise
  identity, target, purpose) with its encoded payload;
- ``callback_writable.jsonl``: one line per module analysis under a closed
  premise, with the foreign write set, the name universe, the module's own
  deferred writes and the names Python then lets a callback rebind
  (``_Analyzer._configure_callback_namespace``), the recorded-premise
  adapter's oracle;
- ``bindings.jsonl``: one line per distinct binding analysis (source
  digest, flow policy) with every expression fact's identity mask, name
  lookup, binding state and encoded static result, a layer oracle that
  locates a transfer difference at the expression that first diverges;
- ``sources/<sha256>.py``: each scanned source text, so the vectors stay
  replayable after the build's checkout is gone.

Usage::

    python tools/record_discovery_vectors.py --out DIR -- build ENTRY.py [build args]
    python tools/record_discovery_vectors.py --compact DIR --fixture FILE.jsonl.gz \
        [--scan-fixture FILE.jsonl.gz] [--owner-scan-fixture FILE.jsonl.gz] \
        [--function-fixture FILE.jsonl.gz]

The second form writes the tracked fixture of module-body binding analyses
(``tests/fixtures/molt_discovery/module_bindings.jsonl.gz``): each source
text once, then each analysis's premise inputs and expression identities.
``--scan-fixture`` also writes the module-body scan fixture
(``tests/fixtures/molt_discovery/module_scans.jsonl.gz``): each source text
once, then each module-body scan's premise inputs and imports.
``--owner-scan-fixture`` also writes the owner scan fixture
(``tests/fixtures/molt_discovery/owner_scans.jsonl.gz``): each source text
once, then each ``source_owner`` scan's premise inputs, unit and the payload
fields the core ports (imports, bindings, sites, source values, demands).
``--function-fixture`` also writes the function-unit fixture
(``tests/fixtures/molt_discovery/function_bindings.jsonl.gz``): each source
text once, then each single-body activation analysis's premise inputs, its
function and the identities of the expressions inside it.

The tool is deleted with the Python producer at the core's switch.
"""

from __future__ import annotations

import argparse
import contextvars
import dataclasses
import hashlib
import enum
import json
import sys
from collections.abc import Callable, Mapping
from pathlib import Path
from typing import Literal

_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)

from molt.cli import frontend_pipeline  # noqa: E402
from molt.cli import module_graph_cache  # noqa: E402
from molt.cli import module_graph_discovery  # noqa: E402
from molt.compiler_analysis import python_binding_flow  # noqa: E402
from molt.compiler_analysis import python_import_scan  # noqa: E402
from molt.exact_json import encode_frontend_payload  # noqa: E402


_CURRENT_SOURCE: contextvars.ContextVar[Path | None] = contextvars.ContextVar(
    "record_discovery_vectors.current_source", default=None
)


# The files a recording holds, one per vector kind.
_VectorKind = Literal["scans", "callback_writable", "bindings"]

# The scans a scan fixture holds: module bodies at import, or `source_owner`
# activations.
_ScanUnit = Literal["module", "owner"]

# Per unit: the fixture schema and the payload fields each scan line keeps.
_SCAN_FIXTURES: dict[_ScanUnit, tuple[str, tuple[str, ...]]] = {
    "module": (
        "molt.discovery-vectors.module-scans.v2",
        (
            "module_name",
            "is_package",
            "imports",
            "star_modules",
            "source_bindings",
            "all_exports",
            "uses_runtime_import_protocol",
        ),
    ),
    "owner": (
        "molt.discovery-vectors.owner-scans.v2",
        (
            "module_name",
            "is_package",
            "source_owner",
            "source_arguments",
            "imports",
            "star_modules",
            "source_bindings",
            "source_sites",
            "source_values",
            "source_demands",
            "all_exports",
            "uses_runtime_import_protocol",
        ),
    ),
}


class _GraphReady(Exception):
    """Raised once the module graph exists: recording is complete."""


class _Recorder:
    def __init__(self, out: Path) -> None:
        self.out = out
        (out / "sources").mkdir(parents=True, exist_ok=True)
        self.scans = (out / "scans.jsonl").open("wb")
        self.writable = (out / "callback_writable.jsonl").open("wb")
        self.bindings = (out / "bindings.jsonl").open("wb")
        self.seen: set[bytes] = set()
        self.counts: dict[_VectorKind, int] = {
            "scans": 0,
            "callback_writable": 0,
            "bindings": 0,
        }

    def line(self, kind: _VectorKind, record: dict[str, object]) -> None:
        line = encode_frontend_payload(record)
        if line in self.seen:
            return
        self.seen.add(line)
        target = {
            "scans": self.scans,
            "callback_writable": self.writable,
            "bindings": self.bindings,
        }[kind]
        target.write(line + b"\n")
        self.counts[kind] += 1

    def source(self, sha256: str, content: bytes) -> None:
        path = self.out / "sources" / f"{sha256}.py"
        if not path.exists():
            path.write_bytes(content)

    def close(self) -> None:
        self.scans.close()
        self.writable.close()
        self.bindings.close()


def _encode(value: object) -> object:
    """A structural JSON form of an analysis value (dataclasses by field)."""
    if value is None or isinstance(value, (bool, int, float, str)):
        if isinstance(value, enum.Enum):
            return f"{type(value).__name__}.{value.name}"
        if type(value) is int and not -(2**53) < value < 2**53:
            # JSON readers without arbitrary precision would round it.
            return {"$int": hex(value)}
        return value
    if isinstance(value, enum.Enum):
        return f"{type(value).__name__}.{value.name}"
    if dataclasses.is_dataclass(value) and not isinstance(value, type):
        return {
            "$": type(value).__name__,
            **{
                item.name: _encode(getattr(value, item.name))
                for item in dataclasses.fields(value)
                if not item.name.startswith("_")
            },
        }
    if isinstance(value, Mapping):
        items = [[_encode(key), _encode(item)] for key, item in value.items()]
        return {"$map": sorted(items, key=lambda pair: json.dumps(pair[0]))}
    if isinstance(value, (frozenset, set)):
        return {"$set": sorted((_encode(item) for item in value), key=json.dumps)}
    if isinstance(value, (tuple, list)):
        return [_encode(item) for item in value]
    return repr(value)


def _install(recorder: _Recorder) -> None:
    write_scan = module_graph_cache._write_persisted_import_scan

    def record_scan(path: Path, **kwargs: object) -> object:
        snapshot = kwargs["snapshot"]
        recorder.source(snapshot.sha256, snapshot.content)  # type: ignore[attr-defined]
        payload = module_graph_cache._import_scan_payload(
            module_name=kwargs["module_name"],  # type: ignore[arg-type]
            is_package=kwargs["is_package"],  # type: ignore[arg-type]
            import_scan_mode=kwargs["import_scan_mode"],  # type: ignore[arg-type]
            source_owner=kwargs.get("source_owner"),  # type: ignore[arg-type]
            source_arguments=kwargs.get("source_arguments", ()),  # type: ignore[arg-type]
            native_support_function_roots=kwargs.get(  # type: ignore[arg-type]
                "native_support_function_roots", ()
            ),
            scan=kwargs["scan"],  # type: ignore[arg-type]
            source_sha256=snapshot.sha256,  # type: ignore[attr-defined]
            source_size=len(snapshot.content),  # type: ignore[attr-defined]
            target_sys_platform=kwargs.get("target_sys_platform"),  # type: ignore[arg-type]
            target_python=kwargs["target_python"],  # type: ignore[arg-type]
            runtime_catalog_owner=kwargs.get(  # type: ignore[arg-type]
                "runtime_catalog_owner", False
            ),
            purpose=kwargs["purpose"],  # type: ignore[arg-type]
        )
        recorder.line(
            "scans",
            {
                "path": str(path),
                "premise": module_graph_cache._namespace_premise_cache_identity(
                    kwargs.get("namespace_premise")  # type: ignore[arg-type]
                ),
                "target": kwargs["target_python"].tag,  # type: ignore[attr-defined]
                "platform": kwargs.get("target_sys_platform"),
                "purpose": kwargs["purpose"].value,  # type: ignore[attr-defined]
                "output": payload,
            },
        )
        return write_scan(path, **kwargs)  # type: ignore[arg-type]

    module_graph_cache._write_persisted_import_scan = record_scan  # type: ignore[assignment]

    configure = python_binding_flow._Analyzer._configure_callback_namespace

    def record_configure(analyzer: python_binding_flow._Analyzer) -> None:
        configure(analyzer)
        policy = analyzer.policy
        if policy.foreign_namespace_writes is None:
            return
        own = policy.own_namespace_writes
        names = analyzer._callback_module_names
        recorder.line(
            "callback_writable",
            {
                "source_digest": analyzer.source_digest,
                "foreign_writes": list(policy.foreign_namespace_writes),
                "foreign_universe": (
                    None
                    if policy.foreign_namespace_universe is None
                    else sorted(policy.foreign_namespace_universe)
                ),
                "own_names": (
                    None if own is None or own.names is None else sorted(own.names)
                ),
                "writable": None if names is None else sorted(names),
            },
        )

    python_binding_flow._Analyzer._configure_callback_namespace = record_configure  # type: ignore[method-assign]

    def wrap(
        analyze: Callable[..., python_binding_flow.PythonBindingFacts],
    ) -> Callable[..., python_binding_flow.PythonBindingFacts]:
        def record_facts(
            tree: object, **kwargs: object
        ) -> python_binding_flow.PythonBindingFacts:
            facts = analyze(tree, **kwargs)
            path = _CURRENT_SOURCE.get()
            if path is None:
                return facts
            content = path.read_bytes()
            sha256 = hashlib.sha256(content).hexdigest()
            recorder.source(sha256, content)
            recorder.line(
                "bindings",
                {
                    "source_sha256": sha256,
                    "source_digest": kwargs["source_digest"],
                    "policy": _encode(kwargs.get("policy")),
                    "expressions": [
                        [
                            list(fact.node),
                            hex(fact.identities),
                            fact.name_lookup,
                            fact.binding_invalidated,
                            fact.binding_is_bound,
                            _encode(fact.result),
                        ]
                        for fact in facts.expressions
                    ],
                },
            )
            return facts

        return record_facts

    for module in (python_binding_flow, python_import_scan):
        for name in ("analyze_python_bindings", "analyze_python_binding_facts"):
            if hasattr(module, name):
                setattr(module, name, wrap(getattr(module, name)))

    load_scan = module_graph_discovery._load_module_import_scan

    def load_with_source(path: Path, **kwargs: object) -> object:
        token = _CURRENT_SOURCE.set(path)
        try:
            return load_scan(path, **kwargs)  # type: ignore[arg-type]
        finally:
            _CURRENT_SOURCE.reset(token)

    module_graph_discovery._load_module_import_scan = load_with_source  # type: ignore[assignment]

    prepare = frontend_pipeline._prepare_entry_module_graph

    def stop_after_graph(**kwargs: object) -> object:
        prepare(**kwargs)
        raise _GraphReady

    frontend_pipeline._prepare_entry_module_graph = stop_after_graph  # type: ignore[assignment]


def _policy_inputs(policy: dict[str, object]) -> dict[str, object]:
    """The premise and target inputs of a recorded flow policy that the
    closed-world transfer reads."""

    def names(value: object) -> list[str] | None:
        if isinstance(value, dict) and "$set" in value:
            value = value["$set"]
        return None if value is None else sorted(str(item) for item in value)  # type: ignore[union-attr]

    def mask(value: object) -> str:
        if isinstance(value, dict):
            return str(value["$int"])
        return hex(int(value))  # type: ignore[call-overload]

    own = policy["own_namespace_writes"]
    return {
        "target_minor": policy["target_python"][1],  # type: ignore[index]
        "target_sys_platform": policy["target_sys_platform"],
        "standard_imports_are_canonical": policy["standard_imports_are_canonical"],
        "noncanonical_imports": list(policy["noncanonical_imports"]),  # type: ignore[call-overload]
        "foreign_namespace_writes": names(policy["foreign_namespace_writes"]),
        "foreign_namespace_universe": names(policy["foreign_namespace_universe"]),
        "own_names": None if own is None else names(own["names"]),  # type: ignore[index]
        "callback_member_writes": mask(policy["callback_member_writes"]),
        "entry_invalid_members": mask(policy["entry_invalid_members"]),
        "normal_none_intrinsics": mask(policy.get("normal_none_intrinsics", 0)),
        "class_preparation": policy["class_preparation"],
    }


def compact(recording: Path, fixture: Path) -> int:
    """Write the tracked module-body binding fixture from a recording."""
    import gzip

    lines: list[bytes] = [
        encode_frontend_payload({"schema": "molt.discovery-vectors.module-bindings.v1"})
    ]
    sources: set[str] = set()
    analyses = 0
    with (recording / "bindings.jsonl").open("rb") as records:
        for raw in records:
            record = json.loads(raw)
            policy = record["policy"]
            if (
                policy["deferred_binding_path"] != {"$set": []}
                or policy["activation_argument_values"]
            ):
                continue
            sha256 = record["source_sha256"]
            if sha256 not in sources:
                sources.add(sha256)
                text = (recording / "sources" / f"{sha256}.py").read_text("utf-8")
                lines.append(encode_frontend_payload({"source": sha256, "text": text}))
            lines.append(
                encode_frontend_payload(
                    {
                        "analysis": sha256,
                        "policy": _policy_inputs(policy),
                        "expressions": [
                            [*row[0], row[1]] for row in record["expressions"]
                        ],
                    }
                )
            )
            analyses += 1
    fixture.write_bytes(gzip.compress(b"\n".join(lines) + b"\n", mtime=0))
    print(
        f"record_discovery_vectors: {analyses} analyses over {len(sources)} sources"
        f" -> {fixture} ({fixture.stat().st_size} bytes)",
        file=sys.stderr,
    )
    return 0


def compact_functions(recording: Path, fixture: Path) -> int:
    """Write the tracked function-unit fixture from a recording: each
    single-body activation analysis's premise inputs, its function, and the
    identities of the expressions inside that function, with each source
    text once."""
    import gzip

    lines: list[bytes] = [
        encode_frontend_payload(
            {"schema": "molt.discovery-vectors.function-bindings.v1"}
        )
    ]
    sources: set[str] = set()
    analyses = 0
    with (recording / "bindings.jsonl").open("rb") as records:
        for raw in records:
            record = json.loads(raw)
            policy = record["policy"]
            path = policy["deferred_binding_path"]
            if (
                not isinstance(path, dict)
                or len(path["$set"]) != 1
                or policy["activation_argument_values"]
            ):
                continue
            owner = path["$set"][0]
            start, end = (owner[0], owner[1]), (owner[2], owner[3])
            rows = [
                [*row[0], row[1]]
                for row in record["expressions"]
                if start <= (row[0][0], row[0][1]) and (row[0][2], row[0][3]) <= end
            ]
            sha256 = record["source_sha256"]
            if sha256 not in sources:
                sources.add(sha256)
                text = (recording / "sources" / f"{sha256}.py").read_text("utf-8")
                lines.append(encode_frontend_payload({"source": sha256, "text": text}))
            lines.append(
                encode_frontend_payload(
                    {
                        "function": sha256,
                        "owner": owner,
                        "policy": _policy_inputs(policy),
                        "expressions": rows,
                    }
                )
            )
            analyses += 1
    fixture.write_bytes(gzip.compress(b"\n".join(lines) + b"\n", mtime=0))
    print(
        f"record_discovery_vectors: {analyses} function analyses over"
        f" {len(sources)} sources -> {fixture} ({fixture.stat().st_size} bytes)",
        file=sys.stderr,
    )
    return 0


def compact_scans(recording: Path, fixture: Path, unit: _ScanUnit) -> int:
    """Write a tracked scan fixture from a recording: each ``module_init``
    scan of ``unit``'s kind (module bodies, or ``source_owner`` activations)
    with its premise inputs and the payload fields ``_SCAN_FIXTURES`` names,
    with each source text once."""
    import gzip

    schema, fields = _SCAN_FIXTURES[unit]
    lines: list[bytes] = [encode_frontend_payload({"schema": schema})]
    sources: set[str] = set()
    scans = 0
    with (recording / "scans.jsonl").open("rb") as records:
        for raw in records:
            record = json.loads(raw)
            output = record["output"]
            if (output["source_owner"] is not None) != (unit == "owner") or output[
                "import_scan_mode"
            ] != "module_init":
                continue
            sha256 = output["source_sha256"]
            if sha256 not in sources:
                sources.add(sha256)
                text = (recording / "sources" / f"{sha256}.py").read_text("utf-8")
                lines.append(encode_frontend_payload({"source": sha256, "text": text}))
            premise = record["premise"]
            lines.append(
                encode_frontend_payload(
                    {
                        "scan": sha256,
                        "target": record["target"],
                        "platform": record["platform"],
                        "premise": {
                            "foreign_writes": premise["foreign_writes"],
                            "foreign_universe": premise["foreign_universe"],
                            "member_writes": hex(premise["member_writes"]),
                            "entry_member_writes": hex(premise["entry_member_writes"]),
                            "noncanonical_imports": premise["noncanonical_imports"],
                            "opaque_activation_sources": premise[
                                "opaque_activation_sources"
                            ],
                        },
                        "output": {key: output[key] for key in fields},
                    }
                )
            )
            scans += 1
    fixture.write_bytes(gzip.compress(b"\n".join(lines) + b"\n", mtime=0))
    print(
        f"record_discovery_vectors: {scans} scans over {len(sources)} sources"
        f" -> {fixture} ({fixture.stat().st_size} bytes)",
        file=sys.stderr,
    )
    return 0


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--out", type=Path)
    parser.add_argument("--compact", type=Path)
    parser.add_argument("--fixture", type=Path)
    parser.add_argument("--scan-fixture", type=Path)
    parser.add_argument("--owner-scan-fixture", type=Path)
    parser.add_argument("--function-fixture", type=Path)
    parser.add_argument("build", nargs=argparse.REMAINDER)
    args = parser.parse_args(argv)
    if args.compact is not None:
        if args.fixture is None:
            parser.error("--compact needs --fixture")
        status = compact(args.compact, args.fixture)
        if status == 0 and args.scan_fixture is not None:
            status = compact_scans(args.compact, args.scan_fixture, "module")
        if status == 0 and args.owner_scan_fixture is not None:
            status = compact_scans(args.compact, args.owner_scan_fixture, "owner")
        if status == 0 and args.function_fixture is not None:
            status = compact_functions(args.compact, args.function_fixture)
        return status
    if args.out is None:
        parser.error("--out is required to record")
    build = [item for item in args.build if item != "--"]
    recorder = _Recorder(args.out)
    _install(recorder)
    from molt.cli.entrypoint import main as molt_main

    sys.argv = ["molt", *build]
    try:
        molt_main()
    except (_GraphReady, SystemExit):
        pass
    finally:
        recorder.close()
    print(
        f"record_discovery_vectors: {recorder.counts['scans']} scans, "
        f"{recorder.counts['callback_writable']} callback-writable analyses, "
        f"{recorder.counts['bindings']} binding analyses",
        file=sys.stderr,
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
