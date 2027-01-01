#!/usr/bin/env python3
"""Generate intrinsics registry artifacts from the canonical manifest.

Usage::

    python tools/gen_intrinsics.py --write
    python tools/gen_intrinsics.py --check
"""

from __future__ import annotations

from collections import OrderedDict
from collections.abc import Collection, Iterable, Mapping, Sequence
from dataclasses import dataclass
import ast
from pathlib import Path
from typing import Literal, NamedTuple
import re
import sys
import tomllib

_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)

ROOT = Path(__file__).resolve().parents[1]


from tools.wasm_abi_gen.intrinsic_availability import (  # noqa: E402
    IntrinsicAvailability,
    load_intrinsic_availability,
)
from tools.gen_runtime_names import load_names  # noqa: E402
from tools.generator_io import (  # noqa: E402
    display_path,
    generator_main,
    rustfmt_sources,
    ruff_format_source,
)
from tools.intrinsic_manifest import (  # noqa: E402
    IntrinsicEntry,
    parse_intrinsic_manifest,
    rust_intrinsic_default,
)
from tools.public_objects import (  # noqa: E402
    PublicObjectIdentity,
    PublicObjectProducer,
    PublicObjectKind,
    load_public_objects,
    public_object_id,
)

MANIFEST = ROOT / "runtime/molt-runtime/src/intrinsics/manifest.pyi"
CATEGORIES_TOML = ROOT / "runtime/molt-runtime/src/intrinsics/categories.toml"
RUNTIME_CARGO_TOML = ROOT / "runtime/molt-runtime/Cargo.toml"
RUNTIME_ABI_TOML = ROOT / "runtime/runtime_abi.toml"


CompletionKind = Literal["load", "call", "store"]


@dataclass(frozen=True)
class CompletionStep:
    """One step after a pinned module's body: `load`, `call` or `store`."""

    kind: CompletionKind
    # The NameId variant of the called function or the bound name.
    member: str
    roots: tuple[str, ...]


@dataclass(frozen=True)
class Importer:
    """One part of a native import object that runs a pinned module."""

    symbol: str
    members: tuple[str, ...]
    # Owner and name of each read that gives the object to a program.
    reached_by: tuple[tuple[str, str], ...]


_COMPLETION_FIELDS: dict[CompletionKind, set[str]] = {
    "load": {"load"},
    "call": {"call", "arguments"},
    "store": {"store", "into"},
}


def _completion_step(module: str, row: object) -> CompletionStep:
    kinds = [
        kind for kind in _COMPLETION_FIELDS if isinstance(row, dict) and kind in row
    ]
    if len(kinds) != 1 or set(row) != _COMPLETION_FIELDS[kinds[0]]:
        raise ValueError(f"{module}: a completion step is one load, call or store")
    kind = kinds[0]
    if kind == "load":
        member, roots = "", [row["load"]]
    elif kind == "call":
        member, roots = row["call"], row["arguments"]
    else:
        member, roots = row["store"], [row["into"]]
    if (kind != "load" and not (isinstance(member, str) and member.isidentifier())) or (
        not isinstance(roots, list)
        or not all(
            isinstance(root, str)
            and all(part.isidentifier() for part in root.split("."))
            for root in roots
        )
    ):
        raise ValueError(f"{module}: invalid {kind} step {row}")
    return CompletionStep(kind, member, tuple(roots))


def _module_completions(data: Mapping) -> dict[str, tuple[CompletionStep, ...]]:
    """The steps the runtime takes when each pinned module's body completes."""
    completions = {}
    for row in data["runtime_module_completion"]:
        module = row.get("module")
        if set(row) != {"module", "steps"} or not isinstance(module, str):
            raise ValueError(f"invalid runtime module completion {row}")
        if module in completions or not row["steps"]:
            raise ValueError(f"{module}: expected one nonempty completion")
        completions[module] = tuple(
            _completion_step(module, step) for step in row["steps"]
        )
    return completions


def _importers(data: Mapping, pinned: Mapping[str, list[str]]) -> tuple[Importer, ...]:
    importers = []
    for row in data["runtime_callable"]:
        if (importer := row.get("importer")) is None:
            continue
        symbol = row["name"]
        if set(importer) - {"member", "members"} != {"reached_by"} or (
            importer.get("members", "pinned") != "pinned"
        ):
            raise ValueError(f"invalid importer row {symbol}")
        members = (
            pinned[symbol]
            if "members" in importer
            else [importer["member"]]
            if "member" in importer
            else []
        )
        sources = (item.split(".") for item in importer["reached_by"])
        reached_by = tuple((owner, name) for owner, name in sources)
        importers.append(Importer(symbol, tuple(members), reached_by))
    return tuple(importers)


class _Registry(NamedTuple):
    """One ABI snapshot for both sides of module registry admission."""

    non_callable: frozenset[str]
    # Only compiled code calls a boxed entry without a callable arity.
    compiled_only: frozenset[str]
    names: Mapping[str, str]
    declarations: Mapping[str, tuple[str, ...]]
    methods: Mapping[str, str]
    # The entry that reduces an object, by the entry that makes the object.
    reductions: Mapping[str, str]
    # The roots in registry order. Only a completion needs a root without callers.
    callers: Mapping[str, list[str]]
    completions: Mapping[str, tuple[CompletionStep, ...]]
    importers: tuple[Importer, ...]
    # The runtime entry that runs each pinned module, by module name.
    pinned_entries: Mapping[str, str]
    roots_fingerprint: int
    manifest_fingerprint: int


def _registry(entries: list[IntrinsicEntry]) -> _Registry:
    data = tomllib.loads(RUNTIME_ABI_TOML.read_text(encoding="utf-8"))
    names = load_names()
    declarations: dict[str, tuple[str, ...]] = {}
    methods: dict[str, str] = {}
    reductions: dict[str, str] = {}
    makers = {row.get("runtime_name") for row in data["import"]}
    for kind in ("import", "runtime_callable"):
        for item in data[kind]:
            symbol = item["name"]
            if kind == "import":
                symbol = item.get("runtime_name", f"molt_{symbol}")
            if "object_member" in item:
                member = item["object_member"]
                if (
                    kind != "runtime_callable"
                    or "runtime_roots" not in item
                    or not isinstance(member, str)
                    or member not in names
                    or member in methods.values()
                ):
                    raise ValueError(
                        f"invalid or duplicate rooted object method {symbol}: {member}"
                    )
                methods[symbol] = member
            if "reduction_of" in item:
                maker = item["reduction_of"]
                if (
                    kind != "runtime_callable"
                    or "runtime_roots" not in item
                    or maker not in makers
                    or maker in reductions
                ):
                    raise ValueError(
                        f"invalid or duplicate object reduction {symbol}: {maker}"
                    )
                reductions[maker] = symbol
            if "runtime_roots" not in item:
                continue
            roots = item["runtime_roots"]
            if (
                not isinstance(roots, list)
                or not roots
                or not all(
                    isinstance(root, str)
                    and all(part.isidentifier() for part in root.split("."))
                    for root in roots
                )
                or roots != sorted(set(roots))
            ):
                raise ValueError(
                    f"{symbol}: expected strictly sorted runtime module names"
                )
            if symbol in declarations:
                raise ValueError(f"{symbol}: runtime roots declared twice")
            declarations[symbol] = tuple(roots)
    declarations = dict(sorted(declarations.items()))
    callers: dict[str, list[str]] = {}
    for symbol, targets in declarations.items():
        for root in targets:
            callers.setdefault(root, []).append(symbol)
    completions = _module_completions(data)
    for module, steps in completions.items():
        for root in (module, *(root for step in steps for root in step.roots)):
            callers.setdefault(root, [])
    pinned_entries = {
        root: row["name"]
        for row in data["runtime_callable"]
        if row.get("importer", {}).get("members") == "pinned"
        for root in row["runtime_roots"]
    }
    # Bind the public selector too. Identical root sets can dispatch differently.
    roots_payload = "\n".join(
        f"{symbol}\t{','.join(targets)}\t{names[methods[symbol]] if symbol in methods else ''}"
        for symbol, targets in declarations.items()
    )
    roots_payload += "".join(
        f"\n{module}\t{step.kind}\t{step.member}\t{','.join(step.roots)}"
        for module, steps in completions.items()
        for step in steps
    )
    roots_payload += "".join(
        f"\n{maker}\treduction\t{symbol}" for maker, symbol in reductions.items()
    )
    manifest = "".join(f"{e.name}\t{e.symbol}\t{e.arity}\n" for e in entries)
    return _Registry(
        frozenset(data.get("non_runtime_callable_intrinsic", ())),
        frozenset(
            row["runtime_name"]
            for row in data["import"]
            if row.get("boxed_call")
            and "runtime_name" in row
            and "callable_arity" not in row
        ),
        names,
        declarations,
        methods,
        reductions,
        dict(sorted(callers.items())),
        completions,
        _importers(data, _pinned_function_rows(pinned_entries)),
        pinned_entries,
        _fingerprint(roots_payload),
        _fingerprint(manifest),
    )


_RUNTIME_AVAILABILITY = load_intrinsic_availability(MANIFEST)
OUT_PYI = ROOT / "src/molt/_intrinsics.pyi"
OUT_INTRINSIC_SYMBOLS_PY = ROOT / "src/molt/_intrinsic_symbols.py"
OUT_INTRINSIC_NAMES_RS = ROOT / "runtime/molt-ir/src/intrinsic_names_generated.rs"
OUT_RUNTIME_FEATURE_GATES_PY = ROOT / "src/molt/_runtime_feature_gates.py"
OUT_RS = ROOT / "runtime/molt-runtime/src/intrinsics/generated.rs"
OUT_RUNTIME_ROOTS_RS = ROOT / "runtime/molt-codegen-abi/src/runtime_roots_generated.rs"
OUT_PUBLIC_RS = ROOT / "runtime/molt-runtime/src/intrinsics/public_objects_generated.rs"
OUT_PUBLIC_PY = ROOT / "src/molt/_public_objects_generated.py"
PINNED_CLASS_RECEIPTS = ROOT / "config/pinned_class_receipts"
OUT_PINNED_CLASSES_RS = ROOT / "runtime/molt-discovery/src/pinned_classes_generated.rs"
OUT_PINNED_MEMBERS_RS = (
    ROOT / "runtime/molt-runtime/src/intrinsics/pinned_class_members_generated.rs"
)
OUT_ITERTYPES_RS = ROOT / "runtime/molt-runtime-itertools/src/public_types_generated.rs"
OUT_FUNCTOOLS_TYPES_RS = (
    ROOT / "runtime/molt-runtime/src/builtins/functools/public_types_generated.rs"
)
POSIX_INVENTORY = ROOT / "runtime/molt-runtime-path/src/posix_inventory.toml"
OUT_POSIX_INVENTORY_RS = (
    ROOT / "runtime/molt-runtime-path/src/posix_inventory_generated.rs"
)
POSIX_PROVIDER = ROOT / "src/molt/stdlib/posix.py"
OUT_RS_RESOLVERS_DIR = ROOT / "runtime/molt-runtime/src/intrinsics/generated_resolvers"
MATH_LEAF_RESOLVERS_DIR = ROOT / "runtime/molt-runtime-math/src/intrinsics_generated"
MATH_LEAF_RESOLVER_INDEX = MATH_LEAF_RESOLVERS_DIR / "mod.rs"
XML_LEAF_RESOLVERS_DIR = ROOT / "runtime/molt-runtime-xml/src/intrinsics_generated"
XML_LEAF_RESOLVER_INDEX = XML_LEAF_RESOLVERS_DIR / "mod.rs"
GRAPHLIB_LEAF_RESOLVERS_DIR = (
    ROOT / "runtime/molt-stdlib-graphlib/src/intrinsics_generated"
)
GRAPHLIB_LEAF_RESOLVER_INDEX = GRAPHLIB_LEAF_RESOLVERS_DIR / "mod.rs"
IPADDRESS_LEAF_RESOLVERS_DIR = (
    ROOT / "runtime/molt-runtime-ipaddress/src/intrinsics_generated"
)
IPADDRESS_LEAF_RESOLVER_INDEX = IPADDRESS_LEAF_RESOLVERS_DIR / "mod.rs"
TK_LEAF_RESOLVERS_DIR = ROOT / "runtime/molt-runtime-tk/src/intrinsics_generated"
TK_LEAF_RESOLVER_INDEX = TK_LEAF_RESOLVERS_DIR / "mod.rs"
SERIAL_LEAF_RESOLVERS_DIR = (
    ROOT / "runtime/molt-runtime-serial/src/intrinsics_generated"
)
SERIAL_LEAF_RESOLVER_INDEX = SERIAL_LEAF_RESOLVERS_DIR / "mod.rs"
CRYPTO_LEAF_RESOLVERS_DIR = (
    ROOT / "runtime/molt-runtime-crypto/src/intrinsics_generated"
)
CRYPTO_LEAF_RESOLVER_INDEX = CRYPTO_LEAF_RESOLVERS_DIR / "mod.rs"
LEAF_RESOLVER_REGISTRIES = {
    "stringprep": {
        "output": ROOT / "runtime/molt-runtime-stringprep/src/intrinsics_generated.rs",
        "crate_path": "molt_runtime_stringprep",
        "function_path_prefix": "crate::stringprep",
    },
    "cmath": {
        "output": MATH_LEAF_RESOLVERS_DIR / "cmath_resolver.rs",
        "module_index": MATH_LEAF_RESOLVER_INDEX,
        "crate_path": "molt_runtime_math",
        "crate_resolver_path": "molt_runtime_math::intrinsics_generated::cmath_resolver",
        "function_path_prefix": "crate::cmath_mod",
    },
    "fractions": {
        "output": MATH_LEAF_RESOLVERS_DIR / "fractions_resolver.rs",
        "module_index": MATH_LEAF_RESOLVER_INDEX,
        "crate_path": "molt_runtime_math",
        "crate_resolver_path": "molt_runtime_math::intrinsics_generated::fractions_resolver",
        "function_path_prefix": "crate::fractions",
    },
    "math": {
        "output": MATH_LEAF_RESOLVERS_DIR / "math_resolver.rs",
        "module_index": MATH_LEAF_RESOLVER_INDEX,
        "crate_path": "molt_runtime_math",
        "crate_resolver_path": "molt_runtime_math::intrinsics_generated::math_resolver",
        "function_path_prefix": "crate::math",
    },
    "random": {
        "output": MATH_LEAF_RESOLVERS_DIR / "random_resolver.rs",
        "module_index": MATH_LEAF_RESOLVER_INDEX,
        "crate_path": "molt_runtime_math",
        "crate_resolver_path": "molt_runtime_math::intrinsics_generated::random_resolver",
        "function_path_prefix": "crate::random_mod",
    },
    "statistics": {
        "output": MATH_LEAF_RESOLVERS_DIR / "statistics_resolver.rs",
        "module_index": MATH_LEAF_RESOLVER_INDEX,
        "crate_path": "molt_runtime_math",
        "crate_resolver_path": "molt_runtime_math::intrinsics_generated::statistics_resolver",
        "function_path_prefix": "crate::math",
    },
    "xml_etree": {
        "output": XML_LEAF_RESOLVERS_DIR / "xml_etree_resolver.rs",
        "module_index": XML_LEAF_RESOLVER_INDEX,
        "crate_path": "molt_runtime_xml",
        "crate_resolver_path": "molt_runtime_xml::intrinsics_generated::xml_etree_resolver",
        "function_path_prefix": "crate::xml_etree",
    },
    "xml_sax": {
        "output": XML_LEAF_RESOLVERS_DIR / "xml_sax_resolver.rs",
        "module_index": XML_LEAF_RESOLVER_INDEX,
        "crate_path": "molt_runtime_xml",
        "crate_resolver_path": "molt_runtime_xml::intrinsics_generated::xml_sax_resolver",
        "function_path_prefix": "crate::xml_sax",
    },
    "graphlib": {
        "output": GRAPHLIB_LEAF_RESOLVERS_DIR / "graphlib_resolver.rs",
        "module_index": GRAPHLIB_LEAF_RESOLVER_INDEX,
        "crate_path": "molt_stdlib_graphlib",
        "crate_resolver_path": "molt_stdlib_graphlib::intrinsics_generated::graphlib_resolver",
        "function_path_prefix": "crate::graphlib",
    },
    "ipaddress": {
        "output": IPADDRESS_LEAF_RESOLVERS_DIR / "ipaddress_resolver.rs",
        "module_index": IPADDRESS_LEAF_RESOLVER_INDEX,
        "crate_path": "molt_runtime_ipaddress",
        "crate_resolver_path": "molt_runtime_ipaddress::intrinsics_generated::ipaddress_resolver",
        "function_path_prefix": "crate::ipaddress",
    },
    "tk": {
        "output": TK_LEAF_RESOLVERS_DIR / "tk_resolver.rs",
        "module_index": TK_LEAF_RESOLVER_INDEX,
        "crate_path": "molt_runtime_tk",
        "crate_resolver_path": "molt_runtime_tk::intrinsics_generated::tk_resolver",
        "function_path_prefix": "crate::intrinsics",
    },
    "archive": {
        "output": SERIAL_LEAF_RESOLVERS_DIR / "archive_resolver.rs",
        "module_index": SERIAL_LEAF_RESOLVER_INDEX,
        "crate_path": "molt_runtime_serial",
        "crate_resolver_path": (
            "molt_runtime_serial::intrinsics_generated::archive_resolver"
        ),
        "function_path_prefix": "crate::zipfile",
    },
    "base64": {
        "output": SERIAL_LEAF_RESOLVERS_DIR / "base64_resolver.rs",
        "module_index": SERIAL_LEAF_RESOLVER_INDEX,
        "crate_path": "molt_runtime_serial",
        "crate_resolver_path": (
            "molt_runtime_serial::intrinsics_generated::base64_resolver"
        ),
        "function_path_prefix": "crate::base64_mod",
    },
    "binascii": {
        "output": SERIAL_LEAF_RESOLVERS_DIR / "binascii_resolver.rs",
        "module_index": SERIAL_LEAF_RESOLVER_INDEX,
        "crate_path": "molt_runtime_serial",
        "crate_resolver_path": (
            "molt_runtime_serial::intrinsics_generated::binascii_resolver"
        ),
        "function_path_prefix": "crate::binascii",
    },
    "configparser": {
        "output": SERIAL_LEAF_RESOLVERS_DIR / "configparser_resolver.rs",
        "module_index": SERIAL_LEAF_RESOLVER_INDEX,
        "crate_path": "molt_runtime_serial",
        "crate_resolver_path": (
            "molt_runtime_serial::intrinsics_generated::configparser_resolver"
        ),
        "function_path_prefix": "crate::configparser",
    },
    "csv": {
        "output": SERIAL_LEAF_RESOLVERS_DIR / "csv_resolver.rs",
        "module_index": SERIAL_LEAF_RESOLVER_INDEX,
        "crate_path": "molt_runtime_serial",
        "crate_resolver_path": "molt_runtime_serial::intrinsics_generated::csv_resolver",
        "function_path_prefix": "crate::csv",
    },
    "datetime": {
        "output": SERIAL_LEAF_RESOLVERS_DIR / "datetime_resolver.rs",
        "module_index": SERIAL_LEAF_RESOLVER_INDEX,
        "crate_path": "molt_runtime_serial",
        "crate_resolver_path": (
            "molt_runtime_serial::intrinsics_generated::datetime_resolver"
        ),
        "function_path_prefix": "crate::datetime",
    },
    "decimal": {
        "output": SERIAL_LEAF_RESOLVERS_DIR / "decimal_resolver.rs",
        "module_index": SERIAL_LEAF_RESOLVER_INDEX,
        "crate_path": "molt_runtime_serial",
        "crate_resolver_path": (
            "molt_runtime_serial::intrinsics_generated::decimal_resolver"
        ),
        "function_path_prefix": "crate::decimal",
    },
    "email": {
        "output": SERIAL_LEAF_RESOLVERS_DIR / "email_resolver.rs",
        "module_index": SERIAL_LEAF_RESOLVER_INDEX,
        "crate_path": "molt_runtime_serial",
        "crate_resolver_path": (
            "molt_runtime_serial::intrinsics_generated::email_resolver"
        ),
        "function_path_prefix": "crate::email",
    },
    "quopri": {
        "output": SERIAL_LEAF_RESOLVERS_DIR / "quopri_resolver.rs",
        "module_index": SERIAL_LEAF_RESOLVER_INDEX,
        "crate_path": "molt_runtime_serial",
        "crate_resolver_path": (
            "molt_runtime_serial::intrinsics_generated::quopri_resolver"
        ),
        "function_path_prefix": "crate::email",
    },
    "struct": {
        "output": SERIAL_LEAF_RESOLVERS_DIR / "struct_resolver.rs",
        "module_index": SERIAL_LEAF_RESOLVER_INDEX,
        "crate_path": "molt_runtime_serial",
        "crate_resolver_path": (
            "molt_runtime_serial::intrinsics_generated::struct_resolver"
        ),
        "function_path_prefix": "crate::structs",
    },
    "uu": {
        "output": SERIAL_LEAF_RESOLVERS_DIR / "uu_resolver.rs",
        "module_index": SERIAL_LEAF_RESOLVER_INDEX,
        "crate_path": "molt_runtime_serial",
        "crate_resolver_path": "molt_runtime_serial::intrinsics_generated::uu_resolver",
        "function_path_prefix": "crate::binascii",
    },
    "crypto": {
        "output": CRYPTO_LEAF_RESOLVERS_DIR / "crypto_resolver.rs",
        "module_index": CRYPTO_LEAF_RESOLVER_INDEX,
        "crate_path": "molt_runtime_crypto",
        "crate_resolver_path": (
            "molt_runtime_crypto::intrinsics_generated::crypto_resolver"
        ),
        "path_prefixes": (
            ("molt_hash_", "crate::hashlib"),
            ("molt_hmac_", "crate::hmac"),
            ("molt_compare_digest", "crate::hmac"),
            ("molt_pbkdf2_", "crate::hashlib"),
            ("molt_scrypt", "crate::hashlib"),
            ("molt_secrets_", "crate::secrets"),
        ),
    },
}
# Outputs this generator once rendered and no longer does. Retirement is part of
# the authority: rendering fails closed while any of them (or an orphaned
# ``*_resolver.rs`` in a directory whose resolvers this generator owns) exists.
RETIRED_OUTPUTS = (ROOT / "runtime/molt-backend/src/intrinsic_symbol_overrides.rs",)
# Formatting runs one guarded rustfmt per batch of scratch files; keep each
# command line well inside the 32,767-character Windows limit.


def _validate_declared_features(availability: IntrinsicAvailability) -> None:
    """Every declared feature must be a molt-runtime Cargo feature."""
    cargo = tomllib.loads(RUNTIME_CARGO_TOML.read_text(encoding="utf-8"))
    known = set(cargo.get("features", {}))
    unknown = sorted(availability.features() - known)
    if unknown:
        raise RuntimeError(
            "intrinsic cfg declarations name features molt-runtime does not "
            f"define: {', '.join(unknown)}"
        )


def _strip_manifest_header(text: str) -> str:
    lines = text.splitlines()
    idx = 0
    while idx < len(lines) and lines[idx].lstrip().startswith("#"):
        idx += 1
    if idx < len(lines) and lines[idx].strip() == "":
        idx += 1
    return "\n".join(lines[idx:]).rstrip() + "\n"


def _load_manifest() -> tuple[str, list[IntrinsicEntry]]:
    raw = MANIFEST.read_text(encoding="utf-8")
    entries = parse_intrinsic_manifest(raw)
    public = load_public_objects()
    for entry in entries:
        entry.public = public.get(entry.name)
        if entry.public:
            for signature in (entry.public.call, entry.public.call_before_314):
                if signature and (signature.arity != entry.arity or entry.defaults):
                    raise ValueError(
                        f"{entry.name}: public signature must match callback arity and own its defaults"
                    )
    return raw, entries


def _validate_symbols(
    entries: list[IntrinsicEntry], generated_sources: Mapping[Path, str] | None = None
) -> None:
    runtime_root = ROOT / "runtime"
    src_roots = sorted(path for path in runtime_root.glob("*/src") if path.is_dir())
    rs_files = [rs for src_root in src_roots for rs in src_root.rglob("*.rs")]
    generated_sources = generated_sources or {}
    corpus = "\n".join(
        path.read_text(encoding="utf-8")
        for path in rs_files
        if path not in generated_sources
    )
    # Single-pass: extract all function names defined in the corpus â€” O(n+m)
    # instead of O(n*m) regex searches per symbol
    defined_fns = set(re.findall(r"\bfn\s+(\w+)", corpus))
    selected = {entry.name for entry in entries}
    missing_factories = [
        identity.class_factory
        for runtime, identity in load_public_objects().items()
        if runtime in selected
        and identity.class_factory
        and identity.class_factory not in defined_fns
    ]
    if missing_factories:
        raise RuntimeError(f"missing public type class producers: {missing_factories}")
    for source in generated_sources.values():
        defined_fns.update(re.findall(r"\bfn\s+(\w+)", source))
    # Each typed body has exactly one physical C entry emitted by the context
    # ABI generator; intrinsic identities remain logical manifest identities.
    defined_fns.update(
        name.removesuffix("_attached_body")
        for name in tuple(defined_fns)
        if name.endswith("_attached_body")
    )
    missing = [entry.symbol for entry in entries if entry.symbol not in defined_fns]
    if missing:
        missing_list = ", ".join(sorted(set(missing)))
        raise RuntimeError(f"missing intrinsic symbols in runtime: {missing_list}")


# ---------------------------------------------------------------------------
# Module categorization for per-module resolver splitting
# ---------------------------------------------------------------------------


def _load_categories() -> tuple[
    list[str],  # builtin_symbols (exact names)
    list[str],  # internal_prefixes
    OrderedDict[str, list[str]],  # module_name -> prefix list
]:
    """Load categories.toml and return classification rules.

    Returns (builtin_symbols, internal_prefixes, stdlib_modules) where
    *stdlib_modules* is an OrderedDict mapping module name to its list of
    symbol prefixes (with the ``molt_`` prefix already prepended).
    """
    raw = CATEGORIES_TOML.read_bytes()
    data = tomllib.loads(raw.decode())

    builtin_symbols: list[str] = []
    for category, symbols in data.get("builtin", {}).items():
        if not isinstance(symbols, list) or not all(
            isinstance(symbol, str) and symbol for symbol in symbols
        ):
            raise TypeError(f"builtin.{category} must be a list of non-empty strings")
        builtin_symbols.extend(symbols)
    builtin_symbols = list(dict.fromkeys(builtin_symbols))

    # Internal: prefixes (need ``molt_`` prepended)
    internal_prefixes: list[str] = [
        f"molt_{p}" for p in data.get("internal", {}).get("prefixes", [])
    ]

    # Stdlib modules: each [stdlib.<mod>] has a ``prefixes`` list
    stdlib_modules: OrderedDict[str, list[str]] = OrderedDict()
    for mod_name, mod_data in data.get("stdlib", {}).items():
        prefixes = [f"molt_{p}" for p in mod_data.get("prefixes", [])]
        if prefixes:
            stdlib_modules[mod_name] = prefixes

    return builtin_symbols, internal_prefixes, stdlib_modules


def _feature_gate_for_symbol(symbol: str) -> str | None:
    """Return the Cargo feature *symbol*'s manifest entry declares, if any."""
    return _RUNTIME_AVAILABILITY.feature_gate_for_symbol(symbol)


def _cfg_gate_for_symbol(symbol: str) -> str | None:
    """Return the complete Rust cfg predicate *symbol*'s entry declares."""
    return _RUNTIME_AVAILABILITY.cfg_for_symbol(symbol).rust_predicate()


# Additional prefix-to-module mapping for modules NOT yet in categories.toml.
# These are checked *after* categories.toml rules so the TOML file wins.
_EXTRA_PREFIX_MODULES: list[tuple[str, str]] = [
    ("molt_pathlib_", "pathlib"),
    ("molt_hashlib_", "hashlib"),
    ("molt_ssl_", "ssl"),
    ("molt_atexit_", "atexit"),
    ("molt_itertools_", "itertools"),
    ("molt_functools_", "functools"),
    ("molt_enum_", "enum"),
    ("molt_dataclasses_", "dataclasses"),
    ("molt_heapq_", "heapq"),
    ("molt_bisect_", "bisect"),
    ("molt_insort_", "bisect"),
    ("molt_copy_", "copy"),
    ("molt_copyreg_", "copyreg"),
    ("molt_typing_", "typing"),
    ("molt_inspect_", "inspect"),
    ("molt_warnings_", "warnings"),
    ("molt_traceback_", "traceback"),
    ("molt_linecache_", "linecache"),
    ("molt_tokenize_", "tokenize"),
    ("molt_sys_", "sys"),
    ("molt_platform_", "platform"),
    ("molt_codecs_", "codecs"),
    ("molt_encodings_", "codecs"),
    ("molt_pprint_", "pprint"),
    ("molt_shutil_", "shutil"),
    ("molt_shlex_", "shlex"),
    ("molt_fnmatch", "fnmatch"),
    ("molt_pickle_", "serialization"),
    ("molt_uuid_", "uuid"),
    ("molt_socketpair", "socket"),
    ("molt_multiprocessing_", "multiprocessing"),
    ("molt_subprocess_", "subprocess"),
    ("molt_queue_", "queue"),
    ("molt_gc_", "gc"),
    ("molt_array_", "array"),
    ("molt_memoryview_", "memoryview"),
    ("molt_operator_", "operator"),
    ("molt_keyword_", "keyword"),
    ("molt_opcode_", "opcode"),
    ("molt_site_", "site"),
    ("molt_gettext_", "gettext"),
    ("molt_compileall_", "compileall"),
    ("molt_py_compile_", "py_compile"),
    ("molt_runpy_", "runpy"),
    ("molt_pkgutil_", "pkgutil"),
    ("molt_stat_", "stat"),
    ("molt_fcntl_", "fcntl"),
    ("molt_punycode_", "punycode"),
    ("molt_this_", "this"),
    ("molt_protocol_", "asyncio"),
    ("molt_event_", "asyncio"),
    ("molt_future_", "asyncio"),
    ("molt_asyncgen_", "asyncio"),
    ("molt_promise_", "asyncio"),
    ("molt_compile_", "compile"),
    ("molt_errno_", "errno"),
    ("molt_condition_", "threading"),
    ("molt_semaphore_", "threading"),
    ("molt_barrier_", "threading"),
    ("molt_rlock_", "threading"),
    ("molt_local_", "threading"),
    ("molt_spawn_", "subprocess"),
    ("molt_chan_", "chan"),
    ("molt_generic_alias_", "typing"),
    ("molt_text_io_wrapper_", "io"),
    ("molt_stringio_", "io"),
    ("molt_bytesio_", "io"),
    ("molt_buffered_", "io"),
    ("molt_path_", "pathlib"),
    ("molt_token_payload", "tokenize"),
    ("molt_repr_from", "reprlib"),
]


def _classify_symbol(
    symbol: str,
    builtin_symbols: list[str],
    internal_prefixes: list[str],
    stdlib_modules: OrderedDict[str, list[str]],
) -> str:
    """Return the resolver module name for *symbol*.

    Returns ``"core"`` for builtins/internal, or a module name string.
    """
    # Check builtin exact matches
    if symbol in builtin_symbols:
        return "core"

    # Check internal prefixes
    for pfx in internal_prefixes:
        if symbol.startswith(pfx):
            return "core"

    # Check categories.toml stdlib modules (longest prefix wins)
    best_mod: str | None = None
    best_len = 0
    for mod_name, prefixes in stdlib_modules.items():
        for pfx in prefixes:
            if symbol.startswith(pfx) and len(pfx) > best_len:
                best_mod = mod_name
                best_len = len(pfx)

    # Check extra prefix table (longest prefix wins)
    for pfx, mod_name in _EXTRA_PREFIX_MODULES:
        if symbol.startswith(pfx) and len(pfx) > best_len:
            best_mod = mod_name
            best_len = len(pfx)

    if best_mod is not None:
        return best_mod

    # Fallback: core
    return "core"


def _resolver_module_name(module_name: str) -> str:
    ident = re.sub(r"[^A-Za-z0-9_]", "_", module_name)
    if not ident or ident[0].isdigit():
        ident = f"module_{ident}"
    return f"{ident}_resolver"


def _resolver_file_name(module_name: str) -> str:
    return f"{_resolver_module_name(module_name)}.rs"


def _append_resolver_arm(lines: list[str], symbol: str) -> None:
    # A resolver returns only the executable target, the app resolver's
    # contract. Identity is never the resolver's to choose (HF-881).
    line = f'        "{symbol}" => Some(crate::{symbol} as *const ()),\n'
    if len(line.rstrip("\n")) <= 100:
        lines.append(line)
        return
    lines.append(f'        "{symbol}" => {{\n')
    lines.append(f"            Some(crate::{symbol} as *const ())\n")
    lines.append("        }\n")


def _append_leaf_resolver_arm(
    lines: list[str],
    symbol: str,
    *,
    function_path_prefix: str,
) -> None:
    lines.append(
        f'        "{symbol}" => Some({function_path_prefix}::{symbol} as *const ()),\n'
    )


def _leaf_function_path_prefix(
    mod_name: str,
    symbol: str,
    leaf: Mapping[str, object],
) -> str:
    path_prefixes = leaf.get("path_prefixes")
    if path_prefixes is None:
        return str(leaf["function_path_prefix"])

    best: tuple[int, str] | None = None
    if not isinstance(path_prefixes, tuple | list):
        raise TypeError(f"leaf resolver {mod_name!r} path_prefixes must be a sequence")
    for entry in path_prefixes:
        if not isinstance(entry, tuple | list) or len(entry) != 2:
            raise TypeError(
                f"leaf resolver {mod_name!r} path_prefixes entries must be pairs"
            )
        prefix, function_path_prefix = entry
        if not all(isinstance(value, str) for value in (prefix, function_path_prefix)):
            raise TypeError(
                f"leaf resolver {mod_name!r} path_prefixes entries must be strings"
            )
        if symbol.startswith(prefix) and (best is None or len(prefix) > best[0]):
            best = (len(prefix), function_path_prefix)

    if best is None:
        raise RuntimeError(
            f"leaf resolver {mod_name!r} has no path_prefixes entry for {symbol!r}"
        )
    return best[1]


def _leaf_resolver_output(mod_name: str, leaf: Mapping[str, object]) -> Path:
    output = leaf["output"]
    if not isinstance(output, Path):
        raise TypeError(f"leaf resolver output for {mod_name!r} must be a Path")
    return output


def _render_leaf_resolver_module(
    mod_name: str,
    symbols: list[str],
    leaf: Mapping[str, object],
) -> str:
    lines: list[str] = []
    lines.append("// @generated by tools/gen_intrinsics.py. DO NOT EDIT.\n")
    lines.append("#[inline(never)]\n")
    lines.append("#[cold]\n")
    lines.append("pub fn resolve_symbol_with(symbol: &str) -> Option<*const ()> {\n")
    lines.append("    match symbol {\n")
    for sym in symbols:
        _append_leaf_resolver_arm(
            lines,
            sym,
            function_path_prefix=_leaf_function_path_prefix(mod_name, sym, leaf),
        )
    lines.append("        _ => None,\n")
    lines.append("    }\n")
    lines.append("}\n")
    return "".join(lines)


def _render_leaf_facade_resolver_module(
    leaf: Mapping[str, object],
    cfg_gate: str,
) -> str:
    crate_path = str(leaf["crate_path"])
    resolver_path = str(
        leaf.get("crate_resolver_path", f"{crate_path}::intrinsics_generated")
    )
    lines: list[str] = []
    lines.append("// @generated by tools/gen_intrinsics.py. DO NOT EDIT.\n")
    lines.append("#[inline(never)]\n")
    lines.append("#[cold]\n")
    lines.append("pub(super) fn resolve_symbol(symbol: &str) -> Option<*const ()> {\n")
    lines.append(f"    #[cfg({cfg_gate})]\n")
    lines.append("    {\n")
    lines.append(f"        {resolver_path}::resolve_symbol_with(symbol)\n")
    lines.append("    }\n")
    lines.append(f"    #[cfg(not({cfg_gate}))]\n")
    lines.append("    {\n")
    lines.append("        let _ = symbol;\n")
    lines.append("        None\n")
    lines.append("    }\n")
    lines.append("}\n")
    return "".join(lines)


def _leaf_index_module_dir(index_path: Path) -> Path:
    """The directory holding the resolver modules a leaf index declares."""
    if index_path.name == "mod.rs":
        return index_path.parent
    return index_path.parent / index_path.stem


def _render_leaf_resolver_index(modules: set[str]) -> str:
    lines: list[str] = []
    lines.append("// @generated by tools/gen_intrinsics.py. DO NOT EDIT.\n")
    for module in sorted(modules):
        lines.append(f"pub mod {module};\n")
    return "".join(lines)


def _leaf_resolver_feature_gate(mod_name: str, symbols: list[str]) -> str:
    gates = {_feature_gate_for_symbol(sym) for sym in symbols}
    if len(gates) == 1 and None not in gates:
        gate = next(iter(gates))
        assert gate is not None
        return gate
    rendered = ", ".join(
        "<none>" if gate is None else gate
        for gate in sorted(gates, key=lambda value: "" if value is None else value)
    )
    raise RuntimeError(
        f"leaf resolver {mod_name!r} must map to one runtime feature gate; "
        f"found: {rendered or '<empty>'}"
    )


def _leaf_resolver_cfg_gate(mod_name: str, symbols: list[str]) -> str:
    gates = {_cfg_gate_for_symbol(sym) for sym in symbols}
    if len(gates) == 1 and None not in gates:
        gate = next(iter(gates))
        assert gate is not None
        return gate
    rendered = ", ".join(
        "<none>" if gate is None else gate
        for gate in sorted(gates, key=lambda value: "" if value is None else value)
    )
    raise RuntimeError(
        f"leaf resolver {mod_name!r} must map to one runtime cfg gate; "
        f"found: {rendered or '<empty>'}"
    )


def _append_declared_absence_probe(
    lines: list[str], gate: str, symbols: Sequence[str]
) -> None:
    """Prove that no build outside *gate* defines *symbols*.

    Outside the declared cfg each name must resolve to its sentinel in
    ``declared_absent``. A definition that survives (a hand stub, or a
    definition gated more widely than declared) is a second glob candidate,
    and rustc rejects the ambiguous name.
    """
    lines.append("\n")
    lines.append(f"#[cfg(not({gate}))]\n")
    lines.append("const _: () = {\n")
    lines.append("    #[allow(unused_imports)]\n")
    lines.append("    use crate::*;\n")
    lines.append("    use super::declared_absent::*;\n")
    for sym in symbols:
        lines.append(f"    let _ = {sym};\n")
    lines.append("};\n")


def _render_resolver_modules(
    module_symbols: OrderedDict[str, list[str]],
) -> tuple[dict[Path, str], tuple[Path, ...]]:
    """Render every resolver module as unformatted Rust.

    Returns the sources keyed by output path, plus the directories whose
    ``*_resolver.rs`` files this generator owns outright.
    """
    sources: dict[Path, str] = {}
    leaf_indexes: dict[Path, set[str]] = {}
    declared_absent: dict[str, str] = {}

    mod_lines: list[str] = []
    mod_lines.append("// @generated by tools/gen_intrinsics.py. DO NOT EDIT.\n")
    for mod_name in module_symbols:
        mod_lines.append(f"mod {_resolver_module_name(mod_name)};\n")
    mod_lines.append("\n")
    mod_lines.append(
        "pub(crate) fn resolve_symbol(symbol: &str) -> Option<*const ()> {\n"
    )
    for mod_name in module_symbols:
        resolver_mod = _resolver_module_name(mod_name)
        mod_lines.append(
            f"    if let Some(v) = {resolver_mod}::resolve_symbol(symbol) {{\n"
        )
        mod_lines.append("        return Some(v);\n")
        mod_lines.append("    }\n")
    mod_lines.append("    None\n")
    mod_lines.append("}\n")

    for mod_name, symbols in module_symbols.items():
        leaf = LEAF_RESOLVER_REGISTRIES.get(mod_name)
        if leaf is not None:
            cfg_gate = _leaf_resolver_cfg_gate(mod_name, symbols)
            output = _leaf_resolver_output(mod_name, leaf)
            sources[output] = _render_leaf_resolver_module(mod_name, symbols, leaf)
            sources[OUT_RS_RESOLVERS_DIR / _resolver_file_name(mod_name)] = (
                _render_leaf_facade_resolver_module(leaf, cfg_gate)
            )
            module_index = leaf.get("module_index")
            if isinstance(module_index, Path):
                leaf_indexes.setdefault(module_index, set()).add(output.stem)
            continue

        lines: list[str] = []
        lines.append("// @generated by tools/gen_intrinsics.py. DO NOT EDIT.\n")
        lines.append("#[inline(never)]\n")
        lines.append("#[cold]\n")

        # Collect complete feature/target gates, preserving symbol order.
        gated: dict[str | None, list[str]] = {}
        for sym in symbols:
            gate = _cfg_gate_for_symbol(sym)
            gated.setdefault(gate, []).append(sym)

        lines.append(
            "pub(super) fn resolve_symbol(symbol: &str) -> Option<*const ()> {\n"
        )
        lines.append("    match symbol {\n")
        for gate, syms in gated.items():
            for sym in syms:
                if gate:
                    lines.append(f"        #[cfg({gate})]\n")
                _append_resolver_arm(lines, sym)
        lines.append("        _ => None,\n")
        lines.append("    }\n")
        lines.append("}\n")
        for gate, syms in gated.items():
            if gate is None:
                continue
            declared_absent.update((sym, gate) for sym in syms)
            _append_declared_absence_probe(lines, gate, syms)
        sources[OUT_RS_RESOLVERS_DIR / _resolver_file_name(mod_name)] = "".join(lines)
    if declared_absent:
        mod_lines.append("\n")
        mod_lines.append(
            "// One sentinel per declared-gated symbol. A build outside a symbol's\n"
            "// declared cfg resolves its probe here; a definition that is still\n"
            "// present makes the name ambiguous and fails to compile (HF-487).\n"
        )
        # Sentinels exist exactly when their absence probes do. When every
        # symbol is available, the marker module itself is absent as well.
        absent_cfg = ", ".join(
            f"not({gate})" for gate in sorted(set(declared_absent.values()))
        )
        mod_lines.append(f"#[cfg(any({absent_cfg}))]\n")
        mod_lines.append("#[allow(non_upper_case_globals)]\n")
        mod_lines.append("mod declared_absent {\n")
        # A marker type, not `()`: a probe's `let _ =` then binds no unit
        # value (clippy::let_unit_value).
        mod_lines.append("    pub(super) struct DeclaredAbsent;\n")
        for sym in sorted(declared_absent):
            mod_lines.append(f"    #[cfg(not({declared_absent[sym]}))]\n")
            mod_lines.append(
                f"    pub(super) const {sym}: DeclaredAbsent = DeclaredAbsent;\n"
            )
        mod_lines.append("}\n")
    sources[OUT_RS_RESOLVERS_DIR / "mod.rs"] = "".join(mod_lines)
    for index_path, modules in leaf_indexes.items():
        sources[index_path] = _render_leaf_resolver_index(modules)
    owned_dirs = (
        OUT_RS_RESOLVERS_DIR,
        *(_leaf_index_module_dir(index_path) for index_path in leaf_indexes),
    )
    return sources, owned_dirs


def _fingerprint(payload: str) -> int:
    """The first eight bytes of the payload's sha256, little-endian."""
    import hashlib

    return int.from_bytes(hashlib.sha256(payload.encode()).digest()[:8], "little")


def _render_generated_rs(
    entries: list[IntrinsicEntry],
    registry: _Registry,
) -> tuple[dict[Path, str], tuple[Path, ...]]:
    """Render ``generated.rs`` and its resolver tree as unformatted Rust.

    Returns the sources keyed by output path and the resolver directories this
    generator owns (see :func:`_render_resolver_modules`).
    """
    builtin_symbols, internal_prefixes, stdlib_modules = _load_categories()

    # Classify every unique symbol into a module bucket
    module_symbols: OrderedDict[str, list[str]] = OrderedDict()
    seen_symbols: set[str] = set()
    for entry in entries:
        symbol = entry.symbol
        if symbol in seen_symbols:
            continue
        seen_symbols.add(symbol)
        mod = _classify_symbol(
            symbol, builtin_symbols, internal_prefixes, stdlib_modules
        )
        module_symbols.setdefault(mod, []).append(symbol)

    module_symbols = OrderedDict(sorted(module_symbols.items()))
    sources, owned_dirs = _render_resolver_modules(module_symbols)

    lines: list[str] = []
    lines.append("// @generated by tools/gen_intrinsics.py. DO NOT EDIT.\n")
    lines.append('#[path = "generated_resolvers/mod.rs"]\n')
    lines.append("mod generated_resolvers;\n")
    lines.append("\n")
    lines.append("pub(crate) use generated_resolvers::resolve_symbol;\n\n")
    lines.append(
        "macro_rules! intrinsic_argument_binding {\n"
        "    ($identity:expr, $wrap:path) => {\n"
        "        match $identity {\n"
    )
    for entry in entries:
        if entry.argument_binder is None or entry.name != entry.symbol:
            continue
        if predicate := entry.cfg.rust_predicate():
            lines.append(f"            #[cfg({predicate})]\n")
        lines.append(
            f"            id if id.is(fn_key!({entry.symbol})) => "
            f"Some($wrap({entry.argument_binder})),\n"
        )
    lines.append(
        "            _ => None,\n        }\n    };\n}\n"
        "pub(crate) use intrinsic_argument_binding;\n\n"
    )
    lines.append("#[derive(Clone, Copy)]\n")
    lines.append("pub(crate) enum IntrinsicDefaultValue {\n")
    lines.append("    None,\n")
    lines.append("    Bool(bool),\n")
    lines.append("    Int(i64),\n")
    lines.append("    FloatBits(u64),\n")
    lines.append("    Missing,\n")
    lines.append("}\n\n")
    lines.append("#[derive(Clone, Copy)]\n")
    lines.append("pub(crate) struct IntrinsicSpec {\n")
    lines.append("    pub name: &'static str,\n")
    lines.append("    pub symbol: &'static str,\n")
    lines.append("    pub arity: u8,\n")
    lines.append("    pub defaults: &'static [IntrinsicDefaultValue],\n")
    lines.append(
        "    pub public: Option<super::public_objects_generated::PublicObjectId>,\n"
    )
    lines.append(
        "    /// The typed identity (HF-881); `None` for a raw compiler primitive.\n"
    )
    lines.append(
        "    pub callable: Option<crate::builtins::functions::RuntimeCallable>,\n"
    )
    lines.append("}\n\n")
    lines.append("/// Ordered by public lookup name for the shared resolver.\n")
    lines.append("pub(crate) const INTRINSICS: &[IntrinsicSpec] = &[\n")
    non_callable = registry.non_callable
    for entry in sorted(entries, key=lambda entry: entry.name):
        lines.append("    IntrinsicSpec {\n")
        lines.append(f'        name: "{entry.name}",\n')
        lines.append(f'        symbol: "{entry.symbol}",\n')
        lines.append(f"        arity: {entry.arity},\n")
        defaults = ", ".join(map(rust_intrinsic_default, entry.defaults))
        lines.append(f"        defaults: &[{defaults}],\n")
        public = (
            "Some(super::public_objects_generated::PublicObjectId::"
            + public_object_id(entry.name)
            + ")"
            if entry.public
            and entry.public.kind == PublicObjectKind.BUILTIN_FUNCTION_OR_METHOD
            else "None"
        )
        lines.append(f"        public: {public},\n")
        callable = (
            "None"
            if entry.symbol in non_callable
            else f"Some(crate::builtins::functions::RuntimeCallable::{entry.symbol})"
        )
        lines.append(f"        callable: {callable},\n")
        lines.append("    },\n")
    lines.append("];\n\n")
    lines.append("pub(crate) use molt_codegen_abi::INTRINSIC_MANIFEST_FINGERPRINT;\n")

    sources[OUT_RS] = "".join(lines)
    sources[OUT_RUNTIME_ROOTS_RS] = _render_runtime_roots_rs(registry)
    return sources, owned_dirs


def runtime_root_variant(name: str) -> str:
    """The ``RuntimeRoot`` variant of a module name: each dotted segment in
    CamelCase, a leading underscore spelled ``Private`` (``_warnings`` ->
    ``PrivateWarnings``, ``molt.gpu.tensor`` -> ``MoltGpuTensor``)."""
    parts: list[str] = []
    for segment in name.split("."):
        if segment.startswith("_"):
            parts.append("Private")
        parts.extend(word[:1].upper() + word[1:] for word in segment.split("_") if word)
    return "".join(parts)


def _name_ids(registry: _Registry) -> dict[str, str]:
    """The NameId variant of each spelling."""
    return {spelling: identity for identity, spelling in registry.names.items()}


def _render_runtime_roots_rs(registry: _Registry) -> str:
    """The ``RuntimeRoot`` enum, shared by the runtime and its satellite
    crates through molt-codegen-abi (bedrock design §13 D6, IC6)."""
    variants = {root: runtime_root_variant(root) for root in registry.callers}
    if len(set(variants.values())) != len(variants):
        raise ValueError(f"runtime roots collide as RuntimeRoot variants: {variants}")
    lines = [
        "// @generated by tools/gen_intrinsics.py from runtime/runtime_abi.toml\n",
        "// DO NOT EDIT BY HAND.\n\n",
        f"pub const RUNTIME_ROOTS_FINGERPRINT: u64 = 0x{registry.roots_fingerprint:016x};\n",
        f"pub const INTRINSIC_MANIFEST_FINGERPRINT: u64 = 0x{registry.manifest_fingerprint:016x};\n\n",
        "runtime_roots! {\n",
    ]
    for root, callers in registry.callers.items():
        lines.append(f'    {variants[root]} => "{root}" [{", ".join(callers)}],\n')
    lines.append("}\n\nruntime_imports! {\n")
    compiled: list[str] = []
    called: list[str] = []
    for symbol, targets in registry.declarations.items():
        roots = ", ".join(variants[root] for root in targets)
        member = registry.methods.get(symbol)
        selector = f" as {symbol.upper()}_MEMBER {member}" if member else ""
        rows = compiled if symbol in registry.compiled_only else called
        rows.append(f"    {symbol} => [{roots}]{selector},\n")
    lines.extend(["    compiled {\n", *compiled, "    }\n", *called])
    lines.append("}\n\nruntime_reductions! {\n")
    for maker, symbol in registry.reductions.items():
        lines.append(f"    {maker} => {symbol},\n")
    lines.append("}\n\nruntime_completions! {\n")
    for module, steps in registry.completions.items():
        rows = ", ".join(
            f"{step.kind} {f'NameId::{step.member} ' if step.member else ''}"
            f"({', '.join(variants[root] for root in step.roots)})"
            for step in steps
        )
        lines.append(f"    {variants[module]} => [{rows}],\n")
    lines.append("}\n\nruntime_importers! {\n")
    name_ids = _name_ids(registry)
    for importer in registry.importers:
        members = ", ".join(f"NameId::{name_ids[name]}" for name in importer.members)
        sources = ", ".join(
            f'"{owner}" NameId::{name_ids[name]}' for owner, name in importer.reached_by
        )
        lines.append(f"    {importer.symbol} [{members}] from [{sources}],\n")
    lines.append(
        f"}}\n\npinned_entries!({', '.join(registry.pinned_entries.values())});\n"
    )
    return "".join(lines)


def _render_pyi(raw_manifest: str) -> str:
    # Availability is a build fact owned by the manifest and its generated
    # gate table; the typing projection carries signatures only.
    body = "".join(
        line
        for line in _strip_manifest_header(raw_manifest).splitlines(keepends=True)
        if not line.startswith(("# cfg: ", "# argument-binder: "))
    )
    header = (
        "# @generated by tools/gen_intrinsics.py from "
        "runtime/molt-runtime/src/intrinsics/manifest.pyi\n"
    )
    return header + body


def _render_intrinsic_names_rs(entries: list[IntrinsicEntry]) -> str:
    symbols = sorted({entry.symbol for entry in entries})
    aliases = sorted(
        (entry.name, entry.symbol) for entry in entries if entry.name != entry.symbol
    )
    lines = [
        "// @generated by tools/gen_intrinsics.py from the intrinsic manifest.",
        "// DO NOT EDIT BY HAND.",
        "",
        "pub static INTRINSIC_SYMBOLS: &[&str] = &[",
        *(f'    "{symbol}",' for symbol in symbols),
        "];",
        "",
        "pub fn canonical_intrinsic_name(name: &str) -> &str {",
        "    match name {",
        *(f'        "{alias}" => "{symbol}",' for alias, symbol in aliases),
        "        _ => name,",
        "    }",
        "}",
        "",
    ]
    return "\n".join(lines)


def _render_intrinsic_symbols_py(
    entries: list[IntrinsicEntry], registry: _Registry
) -> str:
    lines: list[str] = []
    lines.append(
        "# @generated by tools/gen_intrinsics.py from "
        "runtime/molt-runtime/src/intrinsics/manifest.pyi\n"
    )
    lines.append("# DO NOT EDIT BY HAND.\n\n")
    lines.append("from __future__ import annotations\n\n")
    lines.append("INTRINSIC_SIGNATURES: dict[str, tuple[str, int]] = {\n")
    for entry in entries:
        lines.append(f'    "{entry.name}": ("{entry.symbol}", {entry.arity}),\n')
    lines.append("}\n\n")
    lines.append(
        "# Each intrinsic's concrete trailing positional defaults, as Python\n"
        "# values (manifest defaults; None, bool or int).\n"
        "INTRINSIC_DEFAULTS: dict[str, tuple[int | bool | None, ...]] = {\n"
    )
    for entry in entries:
        if entry.defaults:
            lines.append(f'    "{entry.name}": {entry.defaults!r},\n')
    lines.append("}\n\n")
    lines.append(
        "# Declarations whose Python binder must run before the raw entry.\n"
        "INTRINSICS_WITH_ARGUMENT_BINDERS = frozenset({\n"
    )
    for entry in entries:
        if entry.argument_binder is not None:
            lines.append(f'    "{entry.name}",\n')
    lines.append("})\n\n\n")
    lines.append(
        "# The runtime roots in RuntimeRoot order (runtime ABI `runtime_roots`).\n"
    )
    names = registry.callers
    roots = ", ".join(f'"{root}"' for root in names) + ("," if len(names) == 1 else "")
    lines.append(f"RUNTIME_ROOTS: tuple[str, ...] = ({roots})\n")
    lines.append(
        "# The roots each declaring runtime entry's Rust body imports.\n"
        "INTRINSIC_RUNTIME_ROOTS: dict[str, tuple[str, ...]] = {\n"
    )
    for symbol, declared_roots in registry.declarations.items():
        declared = ", ".join(f'"{root}"' for root in declared_roots)
        comma = "," if len(declared_roots) == 1 else ""
        lines.append(f'    "{symbol}": ({declared}{comma}),\n')
    lines.append("}\n")
    lines.append(f"RUNTIME_ROOTS_FINGERPRINT = 0x{registry.roots_fingerprint:016x}\n")
    lines.append(
        f"INTRINSIC_MANIFEST_FINGERPRINT = 0x{registry.manifest_fingerprint:016x}\n\n\n"
    )
    lines.append("def intrinsic_runtime_symbol_name(name: str) -> str:\n")
    lines.append("    signature = INTRINSIC_SIGNATURES.get(name)\n")
    lines.append("    return name if signature is None else signature[0]\n")
    return "".join(lines)


_RUNTIME_FEATURE_GATES_FUNCTIONS = """

def feature_for_symbol(symbol: str) -> str | None:
    \"\"\"Return the Cargo feature whose build defines *symbol*, or None.\"\"\"
    return RUNTIME_SYMBOL_FEATURES.get(symbol)


def target_arch(target: ArtifactTarget) -> str:
    \"\"\"The architecture that availability facts name for *target*.\"\"\"
    match target:
        case NativeTargetSpec():
            return target.arch
        case TargetKind.WASI | TargetKind.WASM_UNKNOWN:
            return "wasm32"
        case _:
            assert_never(target)


def target_os(target: ArtifactTarget) -> str:
    \"\"\"The OS that availability facts name for *target*.\"\"\"
    match target:
        case NativeTargetSpec():
            return target.os
        case TargetKind.WASI:
            return "wasi"
        case TargetKind.WASM_UNKNOWN:
            return "none"
        case _:
            assert_never(target)


def unsupported_target_arches_for_symbol(symbol: str) -> tuple[str, ...]:
    \"\"\"Return architectures where *symbol* has no provider.\"\"\"
    return RUNTIME_SYMBOL_UNSUPPORTED_TARGET_ARCHES.get(symbol, ())


def supported_target_oses_for_symbol(symbol: str) -> tuple[str, ...]:
    \"\"\"Return required OSes, or () for no OS requirement.\"\"\"
    return RUNTIME_SYMBOL_SUPPORTED_TARGET_OSES.get(symbol, ())


def unsupported_target_oses_for_symbol(symbol: str) -> tuple[str, ...]:
    \"\"\"Return OSes where *symbol* has no provider.\"\"\"
    return RUNTIME_SYMBOL_UNSUPPORTED_TARGET_OSES.get(symbol, ())


def runtime_symbol_available_on_target(symbol: str, *, target: ArtifactTarget) -> bool:
    \"\"\"Whether *symbol* has a provider for *target*.\"\"\"
    if target_arch(target) in unsupported_target_arches_for_symbol(symbol):
        return False
    os_name = target_os(target)
    supported_oses = supported_target_oses_for_symbol(symbol)
    if supported_oses and os_name not in supported_oses:
        return False
    return os_name not in unsupported_target_oses_for_symbol(symbol)


def features_unsupported_on_target(
    *, target_arch: str | None, target_os: str | None
) -> frozenset[str]:
    \"\"\"Features with no provider on the target.\"\"\"
    unsupported = {
        feature
        for feature, arches in RUNTIME_FEATURE_TARGET_ARCH_EXCLUSIONS.items()
        if target_arch in arches
    }
    unsupported.update(
        feature
        for feature, oses in RUNTIME_FEATURE_TARGET_OS_EXCLUSIONS.items()
        if target_os in oses
    )
    return frozenset(unsupported)
"""


def _render_tuple(values: Sequence[str]) -> str:
    rendered = ", ".join(f'"{value}"' for value in values)
    return f"({rendered},)" if len(values) == 1 else f"({rendered})"


def _render_runtime_feature_gates_py(availability: IntrinsicAvailability) -> str:
    lines: list[str] = []
    lines.append(
        '"""Generated runtime intrinsic availability: one exact fact per symbol.\n\n'
        "Source authority: each entry's ``# cfg:`` declaration in\n"
        "runtime/molt-runtime/src/intrinsics/manifest.pyi. The generated Rust\n"
        "resolvers prove at compile time that each definition's cfg equals its\n"
        "declaration, so a runtime built without a symbol's feature never\n"
        "defines it, and reachability must select or refuse that feature.\n"
        '"""\n\n'
    )
    lines.append("# @generated by tools/gen_intrinsics.py. DO NOT EDIT.\n\n")
    lines.append("from __future__ import annotations\n\n")
    lines.append("from typing import assert_never\n\n")
    lines.append("from molt.compilation_target import ArtifactTarget, TargetKind\n")
    lines.append("from molt.native_target import NativeTargetSpec\n\n")
    symbol_cfgs = availability.symbol_cfgs
    lines.append("RUNTIME_SYMBOL_FEATURES: dict[str, str] = {\n")
    for symbol, cfg in symbol_cfgs.items():
        if cfg.feature is not None:
            lines.append(f'    "{symbol}": "{cfg.feature}",\n')
    lines.append("}\n\n")
    for name, field in (
        ("RUNTIME_SYMBOL_UNSUPPORTED_TARGET_ARCHES", "unsupported_target_arches"),
        ("RUNTIME_SYMBOL_SUPPORTED_TARGET_OSES", "supported_target_oses"),
        ("RUNTIME_SYMBOL_UNSUPPORTED_TARGET_OSES", "unsupported_target_oses"),
    ):
        lines.append(f"{name}: dict[str, tuple[str, ...]] = {{\n")
        for symbol, cfg in symbol_cfgs.items():
            values = getattr(cfg, field)
            if values:
                lines.append(f'    "{symbol}": {_render_tuple(values)},\n')
        lines.append("}\n\n")
    for name, exclusions in (
        (
            "RUNTIME_FEATURE_TARGET_ARCH_EXCLUSIONS",
            availability.feature_target_arch_exclusions(),
        ),
        (
            "RUNTIME_FEATURE_TARGET_OS_EXCLUSIONS",
            availability.feature_target_os_exclusions(),
        ),
    ):
        lines.append(f"{name}: dict[str, frozenset[str]] = {{\n")
        for feature, values in exclusions:
            rendered = ", ".join(f'"{value}"' for value in values)
            lines.append(f'    "{feature}": frozenset({{{rendered}}}),\n')
        lines.append("}\n\n")
    lines.append("RUNTIME_FEATURES: frozenset[str] = frozenset(\n")
    lines.append("    {\n")
    for feature in sorted(availability.features()):
        lines.append(f'        "{feature}",\n')
    lines.append("    }\n")
    lines.append(")\n")
    lines.append(_RUNTIME_FEATURE_GATES_FUNCTIONS)
    return "".join(lines)


def _stale_generated_files(
    rendered: Mapping[Path, str], owned_dirs: Sequence[Path]
) -> list[Path]:
    """Files this generator owns that the current render no longer produces."""
    stale = [path for path in RETIRED_OUTPUTS if path.exists()]
    for directory in owned_dirs:
        stale.extend(
            path
            for path in sorted(directory.glob("*_resolver.rs"))
            if path not in rendered
        )
    return stale


def generated_outputs() -> dict[Path, str]:
    """Each output path mapped to its exact generated text.

    A file this generator owns but no longer renders (a retired output, or a
    resolver module whose category disappeared) is part of the authority too:
    rendering raises while one exists, so ``--check`` and ``--write`` both
    fail closed naming the files to delete.
    """
    raw, entries = _load_manifest()
    public_type_getters = _render_public_type_getters()
    _validate_symbols(entries, public_type_getters)
    _validate_declared_features(_RUNTIME_AVAILABILITY)
    registry = _registry(entries)
    rust_sources, owned_dirs = _render_generated_rs(entries, registry)
    public_rs, public_py = _render_public_objects(entries, registry)
    rust_sources[OUT_PUBLIC_RS] = public_rs
    rust_sources[OUT_PINNED_CLASSES_RS] = _render_pinned_classes()
    rust_sources[OUT_PINNED_MEMBERS_RS] = _render_pinned_members(registry)
    rust_sources[OUT_INTRINSIC_NAMES_RS] = _render_intrinsic_names_rs(entries)
    rust_sources.update(public_type_getters)
    posix_rs, posix_names = _render_posix_inventory()
    rust_sources[OUT_POSIX_INVENTORY_RS] = posix_rs
    stale = _stale_generated_files(rust_sources, owned_dirs)
    if stale:
        raise RuntimeError(
            "delete generated files that tools/gen_intrinsics.py no longer "
            "renders: " + ", ".join(display_path(path) for path in stale)
        )
    outputs = rustfmt_sources(rust_sources, label="intrinsic Rust sources")
    outputs[OUT_RUNTIME_FEATURE_GATES_PY] = _render_runtime_feature_gates_py(
        _RUNTIME_AVAILABILITY
    )
    outputs[OUT_PYI] = _render_pyi(raw)
    outputs[OUT_INTRINSIC_SYMBOLS_PY] = _render_intrinsic_symbols_py(entries, registry)
    outputs[OUT_PUBLIC_PY] = ruff_format_source(public_py, path=OUT_PUBLIC_PY)
    outputs.update(_render_publication_sites())
    outputs[POSIX_PROVIDER] = _replace_region(
        outputs[POSIX_PROVIDER], "POSIX INVENTORY", posix_names
    )
    return outputs


def _replace_region(text: str, label: str, body: str) -> str:
    start = f"# BEGIN {label}\n"
    end = f"# END {label}\n"
    if text.count(start) != 1 or text.count(end) != 1:
        raise ValueError(f"{label}: missing generated region")
    before, rest = text.split(start)
    _old, after = rest.split(end)
    return before + start + body + end + after


# `sys.platform` of each inventory column and the Rust predicate that selects it.
_POSIX_TARGETS = {
    "linux": 'target_os = "linux"',
    "darwin": 'target_os = "macos"',
    "wasi": 'target_arch = "wasm32"',
}


def _render_posix_inventory() -> tuple[str, str]:
    """The Rust value table and the Python name block, in one shared order."""
    inventory = tomllib.loads(POSIX_INVENTORY.read_text(encoding="utf-8"))
    groups = inventory["constants"]
    named = {name for group in groups for name in group["names"]}
    fixed = [inventory["values"], *inventory["values_by_target"].values()]
    targets = {
        target
        for group in (*groups, *inventory["sysconf_names"])
        for target in group["targets"]
    }.union(inventory["values_by_target"], *inventory["have_functions"].values())
    unknown = targets - _POSIX_TARGETS.keys()
    unnamed = {name for values in fixed for name in values} - named
    if unknown or unnamed:
        raise ValueError(f"posix inventory: undeclared {sorted(unknown | unnamed)}")
    rust = [
        "// @generated by tools/gen_intrinsics.py. DO NOT EDIT.\n",
        '#[cfg(target_arch = "wasm32")]\nuse super::libc;\n',
    ]
    python = [
        "# Generated by tools/gen_intrinsics.py from posix_inventory.toml.\n",
        '_constants = _require_intrinsic("molt_os_posix_constants")()\n',
    ]
    for index, (target, predicate) in enumerate(_POSIX_TARGETS.items()):
        values = inventory["values"] | inventory["values_by_target"].get(target, {})
        by_minor: dict[int, list[str]] = {}
        for group in groups:
            if target in group["targets"]:
                by_minor.setdefault(group["min_python_minor"], []).extend(
                    group["names"]
                )
        ordered = [name for minor in sorted(by_minor) for name in by_minor[minor]]
        if len(ordered) != len(set(ordered)):
            raise ValueError(f"posix inventory: {target} repeats a constant")
        cells = [
            str(values[name]) if name in values else f"libc::{name} as i64"
            for name in ordered
        ]
        rust.append(
            f"#[cfg({predicate})]\n"
            f"pub(super) const CONSTANTS: &[i64] = &[{', '.join(cells)}];\n"
        )
        python.append(f'{"el" if index else ""}if _sys.platform == "{target}":\n')
        offset = 0
        for minor in sorted(by_minor):
            names = by_minor[minor]
            indent = "    "
            if minor > min(by_minor):
                python.append(f"    if _sys.version_info >= (3, {minor}):\n")
                indent = "        "
            unpack = "".join(f"{indent}    {name},\n" for name in names)
            stop = offset + len(names)
            python.append(
                f"{indent}(\n{unpack}{indent}) = _constants[{offset}:{stop}]\n"
            )
            offset = stop
        have = "".join(
            f'        "{name}",\n'
            for name, providers in inventory["have_functions"].items()
            if target in providers
        )
        python.append(f"    _have_functions = [\n{have}    ]\n")
    python.append(
        "else:\n"
        '    raise ImportError(f"posix has no inventory for {_sys.platform!r}")\n'
    )
    for group in inventory["sysconf_names"]:
        for target in group["targets"]:
            rows = ", ".join(
                f'("{name}", libc::_{name} as i64)' for name in group["names"]
            )
            rust.append(
                f"#[cfg({_POSIX_TARGETS[target]})]\n"
                f"pub(super) const SYSCONF_NAMES: &[(&str, i64)] = &[{rows}];\n"
            )
    others = ", ".join(_POSIX_TARGETS.values())
    rust.append(
        f"#[cfg(not(any({others})))]\npub(super) const CONSTANTS: &[i64] = &[];\n"
    )
    return "".join(rust), "".join(python)


def _render_public_objects(
    entries: list[IntrinsicEntry], registry: _Registry
) -> tuple[str, str]:
    objects = load_public_objects()
    name_ids = _name_ids(registry)
    rust = [
        "// @generated by tools/gen_intrinsics.py. DO NOT EDIT.\n",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n",
        "pub(crate) enum PublicObjectKind {\n",
        *(
            "    " + kind.name.title().replace("_", "") + ",\n"
            for kind in PublicObjectKind
        ),
        "}\n",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n",
        "pub(crate) struct PublicObjectIdentity {\n",
        "    pub kind: PublicObjectKind,\n",
        "    pub name: crate::NameId,\n",
        "    pub qualname: crate::NameId,\n",
        "    pub module: crate::NameId,\n",
        "}\n",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n",
        "pub(crate) enum PublicObjectId {\n",
        *("    " + public_object_id(runtime) + ",\n" for runtime in objects),
        "}\n",
        "impl PublicObjectId {\n",
        "    pub(crate) const fn identity(self) -> PublicObjectIdentity {\n",
        "        match self {\n",
    ]
    python = [
        "# @generated by tools/gen_intrinsics.py. DO NOT EDIT.\n",
        "from dataclasses import dataclass\nfrom enum import Enum\n\n",
        "class PublicObjectKind(Enum):\n",
        *(f"    {kind.name} = {kind.value!r}\n" for kind in PublicObjectKind),
        "\n@dataclass(frozen=True)\nclass PublicObjectIdentity:\n",
        "    kind: PublicObjectKind\n    name: str\n    qualname: str\n    module: str\n\n",
        "    module_315: str | None = None\n",
        "PUBLIC_OBJECTS: dict[str, PublicObjectIdentity] = {\n",
    ]
    for runtime, identity in objects.items():
        rust.append(
            f"            Self::{public_object_id(runtime)} => PublicObjectIdentity {{ "
            f"kind: PublicObjectKind::{identity.kind.name.title().replace('_', '')}, "
            f"name: crate::NameId::{name_ids[identity.name]}, "
            f"qualname: crate::NameId::{name_ids[identity.qualname]}, "
            f"module: crate::NameId::{name_ids[identity.module]} "
            "},\n"
        )
        python.append(
            f"    {runtime!r}: PublicObjectIdentity(PublicObjectKind.{identity.kind.name}, "
            f"{identity.name!r}, {identity.qualname!r}, {identity.module!r}"
            + (f", {identity.module_315!r}" if identity.module_315 else "")
            + "),\n"
        )
    rust.append("        }\n    }\n")
    rust.append(
        "    pub(crate) fn identity_at(self, py: &crate::PyToken<'_>) -> PublicObjectIdentity {\n"
        "        let mut identity = self.identity();\n"
        "        let relocated = match self {\n"
    )
    for runtime, identity in objects.items():
        if identity.module_315:
            rust.append(
                f"                Self::{public_object_id(runtime)} => "
                f"Some(crate::NameId::{name_ids[identity.module_315]}),\n"
            )
    rust.append(
        "            _ => None,\n        };\n"
        "        if let Some(module) = relocated\n"
        "            && crate::object::ops_sys::runtime_target_minor(py) >= 15\n"
        "        {\n            identity.module = module;\n        }\n"
        "        identity\n    }\n"
    )
    rust.append(
        "    pub(crate) const fn from_instance_shape(shape: molt_runtime_core::ObjectShapeId) -> Option<Self> {\n        match shape {\n"
    )
    for runtime, identity in objects.items():
        if identity.instance_shape:
            rust.append(
                f"            molt_runtime_core::ObjectShapeId::{identity.instance_shape} => Some(Self::{public_object_id(runtime)}),\n"
            )
    rust.append("            _ => None,\n        }\n    }\n}\n")
    # Objects a compiled call with exactly the intrinsic's positional arity
    # may replace by a direct call of the intrinsic: calling the object binds
    # its positional words straight to its entry (no declared signature, no
    # constructor). One authority for the compiler table and the runtime test.
    adapted = {entry.name for entry in entries if entry.argument_binder is not None}
    direct = [
        (runtime, identity)
        for runtime, identity in objects.items()
        if runtime not in adapted and _is_direct_call_public_object(identity)
    ]
    rust.append(
        "/// Public objects whose call with exactly their intrinsic's positional\n"
        "/// arity is a direct call of the intrinsic (closed-world bindings).\n"
        "pub(crate) const DIRECT_CALL_PUBLIC_OBJECTS: &[PublicObjectId] = &[\n"
    )
    rust.extend(
        f"    PublicObjectId::{public_object_id(runtime)},\n" for runtime, _ in direct
    )
    rust.append("];\n")
    rust.append(_render_public_constructors(objects))
    python.append("}\n")
    python.append(
        "\n# Public bindings whose call with exactly the intrinsic's positional arity is a\n"
        "# direct call of the intrinsic: binding -> intrinsic (closed-world bindings).\n"
        "PUBLIC_DIRECT_CALL_BINDINGS: dict[str, str] = {\n"
    )
    python.extend(
        f"    {binding!r}: {runtime!r},\n"
        for runtime, identity in direct
        for binding in identity.publication_bindings
    )
    python.append("}\n")
    python.extend(
        [
            "\n@dataclass(frozen=True)\nclass PublicCallSignature:\n",
            "    posonly: tuple[str, ...]\n    positional: tuple[str, ...]\n",
            "    defaults: tuple[str, ...]\n    kwonly: tuple[str, ...]\n",
            "    kwdefaults: tuple[str, ...]\n    vararg: str | None\n    varkw: str | None\n\n",
            "PUBLIC_CALL_SIGNATURES: dict[str, PublicCallSignature] = {\n",
        ]
    )
    for runtime, identity in objects.items():
        if (call := identity.call) is not None:
            python.append(
                f"    {runtime!r}: PublicCallSignature({call.posonly!r}, {call.positional!r}, "
                f"{call.defaults!r}, {call.kwonly!r}, {call.kwdefaults!r}, {call.vararg!r}, {call.varkw!r}),\n"
            )
    python.append("}\n")
    return "".join(rust), "".join(python)


def _pinned_class_objects() -> dict[str, PublicObjectIdentity]:
    return {
        runtime: identity
        for runtime, identity in load_public_objects().items()
        if identity.pinned_class is not None
    }


def _compiled_doc(node: ast.ClassDef | ast.FunctionDef, minor: int) -> str | None:
    """The docstring as CPython's compiler stores it: from 3.13 without the
    common indentation. Unlike ``inspect.cleandoc`` it keeps blank lines."""
    text = ast.get_docstring(node, clean=False)
    if text is None or minor < 13:
        return text
    first, *rest = text.split("\n")
    margin = min(
        (len(line) - len(line.lstrip(" ")) for line in rest if line.strip(" ")),
        default=0,
    )
    return "\n".join([first.lstrip(" "), *(line[margin:] for line in rest)])


_DESCRIPTOR_KINDS = {
    "classmethod": "ClassMethod",
    "staticmethod": "StaticMethod",
    "property": "Property",
}


def _shared_function(
    value: ast.expr, definitions: Mapping[str, ast.ClassDef | ast.FunctionDef]
) -> tuple[str, ast.FunctionDef] | None:
    """The kind and function of ``name = function`` or ``name = classmethod(function)``."""
    kind = "Function"
    if (
        isinstance(value, ast.Call)
        and isinstance(value.func, ast.Name)
        and value.func.id in _DESCRIPTOR_KINDS
        and len(value.args) == 1
        and not value.keywords
    ):
        kind, value = _DESCRIPTOR_KINDS[value.func.id], value.args[0]
    function = definitions.get(value.id) if isinstance(value, ast.Name) else None
    return (kind, function) if isinstance(function, ast.FunctionDef) else None


def _pinned_class_facts(
    data: bytes, qualname: str, native: Collection[str], minor: int
) -> dict[str, object]:
    """What a read of the class can see before the module body runs.

    Data is complete here. A function is its descriptor kind, its docstring and
    the module function that the statement stores, if it defines none itself.
    The body stays in the module.
    """
    module = ast.parse(data)
    definitions = {
        node.name: node
        for node in module.body
        if isinstance(node, (ast.ClassDef, ast.FunctionDef))
    }
    node = definitions[qualname]
    constants = {"__doc__": _compiled_doc(node, minor)}
    functions = {}
    stored = set()
    for member in node.body:
        if isinstance(member, ast.Assign):
            name = member.targets[0].id
            shared = _shared_function(member.value, definitions)
            if (shared is not None) is not (name in native):
                raise ValueError(
                    f"{qualname}.{name}: a stored function needs a native body, "
                    "and other data has none"
                )
            if shared is None:
                constants[name] = ast.literal_eval(member.value)
            else:
                kind, function = shared
                functions[name] = [kind, _compiled_doc(function, minor), function.name]
        if not isinstance(member, ast.FunctionDef):
            continue
        stored.update(
            item.attr
            for item in ast.walk(member)
            if isinstance(item, ast.Attribute)
            and isinstance(item.ctx, ast.Store)
            and isinstance(item.value, ast.Name)
            and item.value.id == "self"
        )
        kind = "Function"
        for position, decorator in enumerate(member.decorator_list):
            name = ast.unparse(decorator)
            if position == 0 and name in _DESCRIPTOR_KINDS:
                kind = _DESCRIPTOR_KINDS[name]
            elif name == f"{member.name}.setter" and member.name in functions:
                kind = "Setter"
            elif name not in definitions or "_wrap(" not in ast.unparse(
                definitions[name]
            ):
                # `_wrap` keeps the name, the module and the docstring.
                raise ValueError(f"{qualname}.{member.name}: decorator {name}")
        if kind == "Setter":
            # The property and its docstring come from the getter.
            continue
        functions[member.name] = [kind, _compiled_doc(member, minor), None]
    if bad := [
        name
        for name, value in constants.items()
        if type(value) is not str and (name, value) != ("__doc__", None)
    ]:
        raise ValueError(f"{qualname}: only text constants are supported, not {bad}")
    return {
        "constants": constants,
        "first_line": node.lineno,
        "static_attributes": sorted(stored),
        "functions": functions,
    }


def _pinned_class_receipt(data: bytes, qualname: str) -> dict[str, object]:
    """Digest one top-level class statement by whole source lines.

    A member runs from its first decorator, or its statement, to its last line.
    The header runs from the class to the line before the first member.
    ``pinned_class.rs`` computes the same digests from the source it compiles.
    """
    import hashlib

    lines = data.split(b"\n")

    def digest(first: int, last: int) -> str:
        return hashlib.sha256(b"\n".join(lines[first - 1 : last])).hexdigest()

    def first_line(node: ast.stmt) -> int:
        decorators = getattr(node, "decorator_list", ())
        return min([node.lineno, *(item.lineno for item in decorators)])

    found = [
        node
        for node in ast.parse(data).body
        if isinstance(node, ast.ClassDef) and node.name == qualname
    ]
    if len(found) != 1:
        raise ValueError(f"{qualname}: {len(found)} top-level class statements")
    members = []
    for position, node in enumerate(found[0].body):
        if isinstance(node, ast.FunctionDef):
            name = node.name
        elif (
            isinstance(node, ast.Assign)
            and len(node.targets) == 1
            and isinstance(node.targets[0], ast.Name)
        ):
            name = node.targets[0].id
        elif position == 0 and ast.get_docstring(found[0]) is not None:
            name = "__doc__"
        else:
            raise ValueError(f"{qualname}: line {node.lineno} binds no single member")
        members.append([name, digest(first_line(node), node.end_lineno)])
    start, body = first_line(found[0]), first_line(found[0].body[0])
    if body <= found[0].lineno:
        raise ValueError(f"{qualname}: the class body shares the header line")
    return {"header": digest(start, body - 1), "members": members}


def _pinned_class_files(releases: dict[str, dict[str, dict]]) -> dict[Path, str]:
    """One file for each pinned module: module to release to receipt."""
    import json

    return {
        PINNED_CLASS_RECEIPTS / f"{module}.json": json.dumps(rows, indent=1) + "\n"
        for module, rows in releases.items()
    }


def capture_pinned_classes() -> dict[Path, str]:
    """Read each class statement in every pinned release (needs the sources)."""
    from molt._stdlib_members_generated import STDLIB_INDEX
    from molt.stdlib_sources import upstream_lib, verify_member

    releases: dict[str, dict[str, dict]] = {}
    for index in STDLIB_INDEX.values():
        lib = upstream_lib(ROOT, index.release)
        for identity in _pinned_class_objects().values():
            member = index.upstream[identity.pinned_class.module]
            data = (lib / member.relative).read_bytes()
            verify_member(member.relative, member, data)
            module = releases.setdefault(identity.pinned_class.module, {})
            row = module.setdefault(
                index.release, {"source_sha256": member.sha256, "classes": {}}
            )
            row["classes"][identity.qualname] = {
                **_pinned_class_receipt(data, identity.qualname),
                **_pinned_class_facts(
                    data,
                    identity.qualname,
                    identity.pinned_class.native,
                    int(index.release.split(".")[1]),
                ),
            }
    return _pinned_class_files(releases)


def _pinned_function_rows(entries: Mapping[str, str]) -> dict[str, list[str]]:
    """The members of the native classes that stay Python, by module entry."""
    import json

    rows: dict[str, set[str]] = {}
    for identity in _pinned_class_objects().values():
        receipt = json.loads(
            (PINNED_CLASS_RECEIPTS / f"{identity.pinned_class.module}.json").read_text(
                encoding="utf-8"
            )
        )
        rows.setdefault(entries[identity.module], set()).update(
            name
            for release in receipt.values()
            for name in release["classes"][identity.qualname]["functions"]
            if name not in identity.pinned_class.native
        )
    return {entry: sorted(names) for entry, names in sorted(rows.items())}


def _shared_rows(releases: list[tuple[int, list]]) -> list[tuple[int, object]]:
    """Each distinct row once, with the bits of the releases that have it.

    A release's rows keep their order. A row that has another place in another
    release is emitted twice.
    """
    merged: list[list] = []
    for bit, rows in releases:
        at = 0
        for row in rows:
            found = next(
                (index for index in range(at, len(merged)) if merged[index][1] == row),
                None,
            )
            if found is None:
                merged.insert(at, [0, row])
                found = at
            merged[found][0] |= 1 << bit
            at = found + 1
    for bit, rows in releases:
        assert [row for mask, row in merged if mask >> bit & 1] == rows
    return [(mask, row) for mask, row in merged]


def _render_pinned_members(registry: _Registry) -> str:
    """The native class members that the runtime builds from pinned facts."""
    import json

    from molt._stdlib_members_generated import STDLIB_INDEX

    variants = _name_ids(registry)
    entries = registry.pinned_entries

    def text(value: str | None) -> str:
        return "None" if value is None else f"Some({json.dumps(value)})"

    minors = [int(index.release.split(".")[1]) for index in STDLIB_INDEX.values()]
    lines = [
        "// @generated by tools/gen_intrinsics.py. DO NOT EDIT.\n",
        "use super::public_objects::PinnedFunctionKind::*;\n",
        "use super::public_objects::{PinnedClassMembers, PinnedFunction, PinnedStatement};\n",
        "use super::public_objects_generated::PublicObjectId;\n\n",
        "pub(crate) const PINNED_CLASS_MEMBERS: &[PinnedClassMembers] = &[\n",
    ]
    for runtime, identity in _pinned_class_objects().items():
        path = PINNED_CLASS_RECEIPTS / f"{identity.pinned_class.module}.json"
        receipt = json.loads(path.read_text(encoding="utf-8"))
        rows = [
            receipt[index.release]["classes"][identity.qualname]
            for index in STDLIB_INDEX.values()
        ]
        bits = range(len(minors))
        statements = ", ".join(
            f"PinnedStatement {{ minor: {minor}, first_line: {row['first_line']}, "
            f"static_attributes: &[{', '.join(map(json.dumps, row['static_attributes']))}] }}"
            for minor, row in zip(minors, rows, strict=True)
        )
        constants = ", ".join(
            f"({mask}, crate::NameId::{variants[name]}, {text(value)})"
            for mask, (name, value) in _shared_rows(
                [
                    (bit, list(row["constants"].items()))
                    for bit, row in zip(bits, rows, strict=True)
                ]
            )
        )
        lines.append(
            f"PinnedClassMembers {{ class: PublicObjectId::{public_object_id(runtime)}, "
            f"entry: || fn_ref!({entries[identity.module]}), "
            f"published: crate::builtins::types::{runtime}_attached_body, "
            f'qualname: "{identity.qualname}", '
            f"statements: &[{statements}], constants: &[{constants}], functions: &[\n"
        )
        lines.extend(
            f"PinnedFunction {{ releases: {mask}, name: crate::NameId::{variants[name]}, "
            f"kind: {kind}, doc: {text(doc)}, "
            f"shared: {f'Some(crate::NameId::{variants[shared]})' if shared else 'None'}, "
            f"native: {str(name in identity.pinned_class.native).lower()} }},\n"
            for mask, (name, (kind, doc, shared)) in _shared_rows(
                [
                    (bit, list(row["functions"].items()))
                    for bit, row in zip(bits, rows, strict=True)
                ]
            )
        )
        lines.append("] },\n")
    lines.append("];\n")
    return "".join(lines)


def _render_pinned_classes() -> str:
    import json

    from molt._stdlib_members_generated import STDLIB_INDEX

    objects = _pinned_class_objects()
    recapture = "run tools/gen_intrinsics.py --capture-pinned-classes"
    texts = {
        path: path.read_text(encoding="utf-8")
        for path in PINNED_CLASS_RECEIPTS.glob("*.json")
    }
    receipts = {path.stem: json.loads(text) for path, text in texts.items()}
    classes: dict[str, set[str]] = {}
    for identity in objects.values():
        classes.setdefault(identity.pinned_class.module, set()).add(identity.qualname)
    releases = {index.release for index in STDLIB_INDEX.values()}
    if (
        texts != _pinned_class_files(receipts)
        or receipts.keys() != classes.keys()
        or any(
            rows.keys() != releases
            or any(row["classes"].keys() != classes[module] for row in rows.values())
            for module, rows in receipts.items()
        )
    ):
        raise ValueError(f"pinned class receipts do not match the rows; {recapture}")

    def octets(value: str) -> str:
        return "[" + ", ".join(f"0x{byte:02x}" for byte in bytes.fromhex(value)) + "]"

    lines = [
        "// @generated by tools/gen_intrinsics.py. DO NOT EDIT.\n",
        "use crate::pinned_class::{MemberSource::*, PinnedClassReceipt, PinnedMember};\n",
        "use molt_codegen_abi::RuntimeCallable;\n\n",
        "pub(crate) const PINNED_CLASSES: &[PinnedClassReceipt] = &[\n",
    ]
    seen = {runtime: set() for runtime in objects}
    for index in STDLIB_INDEX.values():
        for runtime, identity in objects.items():
            pinned = identity.pinned_class
            source = receipts[pinned.module][index.release]
            row = source["classes"][identity.qualname]
            if source["source_sha256"] != index.upstream[pinned.module].sha256:
                raise ValueError(
                    f"{identity.bindings[0]}: CPython {index.release} pin changed; "
                    f"{recapture}"
                )
            seen[runtime].update(name for name, _ in row["members"])
            lines.append(
                f"    PinnedClassReceipt {{ class: RuntimeCallable::{runtime}, "
                f'module: "{pinned.module}", qualname: "{identity.qualname}", '
                f'release: "{index.release}", '
                f"minor: {index.release.split('.')[1]}, "
                f"header: {octets(row['header'])}, members: &[\n"
            )
            lines.extend(
                f'        PinnedMember {{ name: "{name}", '
                f"source: {'Pinned' if name in row['functions'] and name not in pinned.native else 'Native'}, "
                f"digest: {octets(digest)} }},\n"
                for name, digest in row["members"]
            )
            lines.append("    ] },\n")
    for runtime, identity in objects.items():
        if absent := sorted(set(identity.pinned_class.native) - seen[runtime]):
            raise ValueError(f"{runtime}: no pinned release has members {absent}")
    lines.append("];\n")
    return "".join(lines)


def _is_direct_call_public_object(identity: PublicObjectIdentity) -> bool:
    return (
        identity.kind is PublicObjectKind.BUILTIN_FUNCTION_OR_METHOD
        and identity.producer is PublicObjectProducer.INTRINSIC
        and identity.call is None
        and identity.call_before_314 is None
        and identity.constructor is None
        and identity.constructor_312 is None
    )


def _render_public_constructors(objects) -> str:
    from tools.cpython_census.call_conventions import CallConvention

    import struct

    def default(value: str) -> str:
        prefix = "super::generated::IntrinsicDefaultValue::"
        if value in ("None", "Missing"):
            return prefix + value
        if value in ("True", "False"):
            return prefix + "Bool(" + value.lower() + ")"
        if re.fullmatch(r"-?[0-9]+", value):
            return prefix + f"Int({int(value)})"
        bits = struct.unpack("<Q", struct.pack("<d", float(value)))[0]
        return prefix + f"FloatBits(0x{bits:016x})"

    def signature(value) -> str:
        positional = ", ".join(
            'b"' + name + '"' for name in (*value.posonly, *value.positional)
        )
        kwonly = ", ".join('"' + name + '"' for name in value.kwonly)
        return (
            "PublicSignatureSpec {"
            f"arity: {value.arity}, positional: &[{positional}], posonly: {len(value.posonly)},"
            f"vararg: {str(value.vararg is not None).lower()}, varkw: {str(value.varkw is not None).lower()},"
            f"defaults: &[{', '.join(map(default, value.defaults))}],"
            f"kwonly: &[{kwonly}], kwdefaults: &[{', '.join(map(default, value.kwdefaults))}]"
            "}"
        )

    lines = [
        "#[derive(Clone, Copy)]\npub(crate) struct PublicSignatureSpec {\n",
        "    pub arity: u64,\n",
        "    pub positional: &'static [&'static [u8]],\n    pub posonly: usize,\n",
        "    pub vararg: bool,\n    pub varkw: bool,\n",
        "    pub defaults: &'static [super::generated::IntrinsicDefaultValue],\n",
        "    pub kwonly: &'static [&'static str],\n",
        "    pub kwdefaults: &'static [super::generated::IntrinsicDefaultValue],\n}\n",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\npub(crate) enum CallConvention {\n",
        *(
            f"    {convention.name.title().replace('_', '')},\n"
            for convention in CallConvention
            if convention
            not in (CallConvention.OWN_TEXT, CallConvention.KEYWORDS_VARIADIC)
        ),
        "}\n",
        "#[derive(Clone, Copy)]\npub(crate) struct PublicConstructorSpec {\n",
        "    pub callback: crate::builtins::functions::RuntimeCallableRef,\n",
        "    pub signature: PublicSignatureSpec,\n}\n",
        "impl PublicObjectId {\n    pub(crate) fn constructor(self, python_313: bool) -> Option<PublicConstructorSpec> {\n        match self {\n",
    ]
    for runtime, identity in objects.items():
        for constructor, guard in (
            (identity.constructor_312, " if !python_313"),
            (identity.constructor, ""),
        ):
            if constructor is None:
                continue
            args = ", ".join(["u64"] * (constructor.arity + 1))
            lines.extend(
                [
                    f"            Self::{public_object_id(runtime)}{guard} => {{\n",
                    f'                let callback: unsafe extern "C" fn({args}) -> u64 = crate::{constructor.callback};\n',
                    "                Some(PublicConstructorSpec {\n",
                    "                    callback: crate::builtins::functions::RuntimeCallableRef {\n",
                    f"                        key: crate::builtins::functions::RuntimeCallable::{constructor.callback}.key(),\n",
                    "                        target: callback as *const (),\n",
                    "                    },\n",
                    f"                    signature: {signature(constructor)},\n",
                    "                })\n            },\n",
                ]
            )
        if identity.constructor is None:
            lines.append(f"            Self::{public_object_id(runtime)} => None,\n")
    lines.append("        }\n    }\n")
    lines.append(
        "    pub(crate) fn call_signature(self, python_314: bool) -> Option<PublicSignatureSpec> {\n        match self {\n"
    )
    for runtime, identity in objects.items():
        for value, guard in (
            (identity.call_before_314, " if !python_314"),
            (identity.call, ""),
        ):
            if value is not None:
                lines.append(
                    f"            Self::{public_object_id(runtime)}{guard} => Some({signature(value)}),\n"
                )
    lines.append("            _ => None,\n        }\n    }\n")
    lines.extend(_render_call_conventions())
    lines.append("}\n")
    lines.append(_render_method_arguments())
    return "".join(lines)


def _rust_minor_pattern(minors: Iterable[str]) -> str:
    """The Rust pattern of these minors: each run of them is one range."""
    runs: list[list[int]] = []
    for minor in sorted(map(int, minors)):
        if runs and runs[-1][-1] == minor - 1:
            runs[-1].append(minor)
        else:
            runs.append([minor])
    return " | ".join(
        str(run[0]) if len(run) == 1 else f"{run[0]}..={run[-1]}" for run in runs
    )


def _render_call_conventions() -> list[str]:
    """The parser that pinned CPython runs for each public C function."""
    from tools.cpython_census.call_conventions import CallConvention, load_conventions

    minors: dict[tuple[str, CallConvention], list[str]] = {}
    for runtime, releases in load_conventions().items():
        for release, convention in sorted(releases.items()):
            if convention not in (
                CallConvention.OWN_TEXT,
                CallConvention.KEYWORDS_VARIADIC,
            ):
                minors.setdefault((runtime, convention), []).append(
                    release.partition(".")[2]
                )
    return [
        "    /// None: a C function that writes its own error text or takes `*args`\n",
        "    /// with keywords, or a release without a captured C source between two\n",
        "    /// that differ.\n",
        "    pub(crate) const fn call_convention(self, python_minor: i64) -> Option<CallConvention> {\n",
        "        match (self, python_minor) {\n",
        *(
            f"            (Self::{public_object_id(runtime)}, {_rust_minor_pattern(releases)}) => "
            f"Some(CallConvention::{convention.name.title().replace('_', '')}),\n"
            for (runtime, convention), releases in sorted(minors.items())
        ),
        "            _ => None,\n        }\n    }\n",
    ]


def _render_method_arguments() -> str:
    """The argument count of each builtin method that a C parser checks."""
    from tools.cpython_census.call_conventions import (
        CallConvention,
        CallShape,
        load_method_shapes,
    )
    from tools.gen_runtime_names import load_names

    def count(shape: CallShape) -> str:
        match shape.convention:
            case CallConvention.NO_ARGUMENTS:
                return "NoArguments"
            case CallConvention.ONE_OBJECT:
                return "OneObject"
            case CallConvention.POSITIONAL | CallConvention.UNPACK_TUPLE:
                return f"Range({shape.minimum}, {shape.maximum})"
        return "Other"

    # A runtime method is declared by its NameId, so another name has no caller.
    name_ids = {spelling: identity for identity, spelling in load_names().items()}
    lines = [
        "/// The arguments a pinned C method accepts, without its receiver.\n",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n",
        "pub(crate) enum MethodArguments {\n",
        "    NoArguments,\n    OneObject,\n    Range(usize, usize),\n",
        "    /// The C method takes keywords or any count, or writes its own error text.\n",
        "    Other,\n}\n",
        "/// None: no captured C source gives the parser of this method in this release.\n",
        "pub(crate) fn method_arguments(\n",
        "    classes: &crate::builtins::classes::BuiltinClasses,\n",
        "    owner: u64,\n    name: crate::NameId,\n    python_minor: i64,\n",
        ") -> Option<MethodArguments> {\n    use crate::NameId as N;\n",
        "    use MethodArguments::*;\n",
    ]
    for field, methods in sorted(load_method_shapes().items()):
        arms: dict[tuple[str, str], list[str]] = {}
        for name, releases in methods.items():
            for release, shape in sorted(releases.items()):
                if name in name_ids:
                    arms.setdefault((name_ids[name], count(shape)), []).append(
                        release.partition(".")[2]
                    )
        if not arms:
            continue
        lines.append(f"    if owner == classes.{field} {{\n")
        lines.append("        return Some(match (name, python_minor) {\n")
        lines.extend(
            f"            (N::{name}, {_rust_minor_pattern(minors)}) => {value},\n"
            for (name, value), minors in sorted(arms.items())
        )
        lines.append("            _ => return None,\n        });\n    }\n")
    lines.append("    None\n}\n")
    return "".join(lines)


def _render_publication_sites() -> dict[Path, str]:
    outputs: dict[Path, str] = {}
    for runtime, identity in load_public_objects().items():
        if identity.pinned_class is not None:
            # The pinned class statement is this publication site.
            continue
        for binding in identity.publication_bindings:
            module, _, name = binding.rpartition(".")
            if module == "builtins":
                # The native builtins initializer is this publication site.
                continue
            if identity.kind == PublicObjectKind.TYPE and not identity.class_factory:
                raise ValueError(f"{binding}: native type has no class producer")
            if (
                identity.kind == PublicObjectKind.FUNCTION
                or identity.producer is PublicObjectProducer.COMPILED
                and not identity.publisher
            ) and (module != identity.module or name != identity.name):
                raise ValueError(f"{binding}: reexport the canonical Python function")
            path = ROOT / "src/molt/stdlib" / (module.replace(".", "/") + ".py")
            if not path.exists():
                path = path.with_suffix("") / "__init__.py"
            text = outputs.get(path, path.read_text(encoding="utf-8"))
            marker = re.search(rf"(?m)^([ \t]*)# BEGIN PUBLIC OBJECT {runtime}\n", text)
            if marker is None:
                raise ValueError(f"{binding}: missing canonical publication site")
            indent = marker[1]
            start = f"{indent}# BEGIN PUBLIC OBJECT {runtime}\n"
            end = f"{indent}# END PUBLIC OBJECT {runtime}\n"
            if text.count(start) != 1 or text.count(end) != 1:
                raise ValueError(f"{binding}: missing canonical publication site")
            begin, remainder = text.split(start)
            _old, tail = remainder.split(end)
            body = f"# BEGIN PUBLIC OBJECT {runtime}\n# Generated by tools/gen_intrinsics.py from public_objects.toml.\n"
            if identity.publisher_315 and binding != identity.publisher_315:
                provider, _, published_name = identity.publisher_315.rpartition(".")
                body += (
                    "if _sys.version_info >= (3, 15):\n"
                    f"    from {provider} import {published_name} as {name}\n"
                    "else:\n"
                    f"    {name} = _require_intrinsic({runtime!r})\n"
                )
            elif identity.publisher and binding != identity.publisher:
                provider, _, published_name = identity.publisher.rpartition(".")
                suffix = f" as {name}" if name != published_name else ""
                body += f"from {provider} import {published_name}{suffix}\n"
            elif identity.producer is PublicObjectProducer.COMPILED:
                # Reuse the existing native callable promotion used by _io and
                # _locale. The AOT body owns adaptation and its executable
                # binder; it is not wrapped in another callable or dispatch.
                def module_definitions(nodes):
                    for node in nodes:
                        if isinstance(node, (ast.FunctionDef, ast.ClassDef)):
                            yield node
                        elif isinstance(node, (ast.If, ast.Try)):
                            yield from module_definitions(node.body)
                            yield from module_definitions(node.orelse)

                definitions = [
                    node
                    for node in module_definitions(ast.parse(text).body)
                    if node.name == name
                ]
                if len(definitions) != 1 or not isinstance(
                    definitions[0], ast.FunctionDef
                ):
                    raise ValueError(
                        f"{binding}: compiled builtin has no unique source producer"
                    )
                body += (
                    f"{name}.__name__ = {identity.name!r}\n"
                    f"{name}.__qualname__ = {identity.qualname!r}\n"
                    f"{name}.__module__ = {identity.module!r}\n"
                    f"_require_intrinsic('molt_function_set_builtin')({name})\n"
                )
            elif identity.kind == PublicObjectKind.FUNCTION:
                body += (
                    f"{runtime.upper().replace('MOLT_', '_MOLT_', 1)} = _require_intrinsic({runtime!r})\n\n\n"
                    f"def {identity.name}({identity.signature}):\n"
                    f"    return {runtime.upper().replace('MOLT_', '_MOLT_', 1)}({identity.arguments})\n"
                )
            elif identity.kind == PublicObjectKind.TYPE:
                body += f"{name} = _require_intrinsic({runtime!r})()\n"
            else:
                body += f"{name} = _require_intrinsic({runtime!r})\n"
            body += f"# END PUBLIC OBJECT {runtime}\n"
            body = "".join(
                indent + line if line.strip() else line
                for line in body.splitlines(keepends=True)
            )
            outputs[path] = begin + body + tail
    itertools = ROOT / "src/molt/stdlib/itertools.py"
    text = outputs[itertools]
    start = "# BEGIN PUBLIC EXPORTS itertools\n"
    end = "# END PUBLIC EXPORTS itertools\n"
    if text.count(start) != 1 or text.count(end) != 1:
        raise ValueError("itertools: missing public export projection")
    names = sorted(
        binding.removeprefix("itertools.")
        for identity in load_public_objects().values()
        for binding in identity.bindings
        if binding.startswith("itertools.")
    )
    before, rest = text.split(start)
    _old, after = rest.split(end)
    outputs[itertools] = (
        before + start + "__all__ = " + repr(names) + "\n" + end + after
    )
    return outputs


def _render_public_type_getters() -> dict[Path, str]:
    outputs = {}
    for module, path, macro in (
        (
            "itertools",
            OUT_ITERTYPES_RS,
            "molt_runtime_core::with_attached_entry_nopanic!",
        ),
        ("functools", OUT_FUNCTOOLS_TYPES_RS, "crate::with_attached_entry_nopanic!"),
    ):
        lines = ["// @generated by tools/gen_intrinsics.py. DO NOT EDIT.\n"]
        token_type = (
            "molt_runtime_core::PyToken"
            if module == "itertools"
            else "crate::PyToken<'_>"
        )
        for runtime, identity in load_public_objects().items():
            if (
                identity.kind != PublicObjectKind.TYPE
                or identity.module != module
                or not identity.class_factory
            ):
                continue
            lines.extend(
                [
                    f"{'pub(crate)' if token_type.startswith('crate::') else 'pub'} fn {runtime}_attached_body(_py: &{token_type}) -> u64 {{\n",
                    f"    {macro}(_py, py, {{\n",
                    f"        let class = {identity.class_factory}(py);\n",
                    "        if class == 0 || obj_from_bits(class).as_ptr().is_none() || exception_pending(py) { return MoltObject::none().bits(); }\n",
                    "        inc_ref_bits(py, class);\n        class\n    })\n}\n",
                ]
            )
        import os

        crate = next(
            parent for parent in path.parents if (parent / "Cargo.toml").is_file()
        )
        generated = (
            crate / "src/attached_exports_generated" / path.relative_to(crate / "src")
        )
        lines.append(
            "\ninclude!("
            + repr(os.path.relpath(generated, path.parent)).replace(chr(39), chr(34))
            + ");\n"
        )
        outputs[path] = "".join(lines)
    return outputs


def main(argv: list[str] | None = None) -> int:
    arguments = sys.argv[1:] if argv is None else argv
    if arguments == ["--capture-pinned-classes"]:
        PINNED_CLASS_RECEIPTS.mkdir(exist_ok=True)
        for path, text in capture_pinned_classes().items():
            path.write_text(text, encoding="utf-8")
        return 0
    return generator_main(generated_outputs, argv, description=__doc__)


if __name__ == "__main__":
    raise SystemExit(main())
