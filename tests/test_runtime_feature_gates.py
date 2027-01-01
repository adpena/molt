"""Guards for the generated runtime intrinsic availability table.

``src/molt/_runtime_feature_gates.py`` projects each intrinsic's ``# cfg:``
declaration in ``runtime/molt-runtime/src/intrinsics/manifest.pyi``. The
generated resolvers prove at compile time that each definition's cfg equals its
declaration, so every declared feature removes its symbols from a runtime built
without it, and reachability selects or refuses that feature (HF-487).

These tests cover the projection's semantics and the two source rules the
compile check cannot see: no runtime export may stand in for a disabled feature,
and no body may branch on a feature its symbol does not declare (HF-1501).
"""

from __future__ import annotations

from tests.artifact_targets import artifact_target as _target

import re
import tomllib
from collections.abc import Iterator
from dataclasses import dataclass, field
from functools import cache
from pathlib import Path

import pytest

from molt._runtime_feature_gates import (
    RUNTIME_FEATURES,
    feature_for_symbol,
    features_unsupported_on_target,
    runtime_symbol_available_on_target,
)
from molt.cli.build_toolchain import _least_profiles
from molt.native_target import resolve_native_target_spec

ROOT = Path(__file__).resolve().parents[1]
RUNTIME_CRATE = ROOT / "runtime" / "molt-runtime"


def test_declared_features_are_runtime_cargo_features() -> None:
    cargo = tomllib.loads((RUNTIME_CRATE / "Cargo.toml").read_text(encoding="utf-8"))
    assert RUNTIME_FEATURES <= set(cargo["features"])


def test_symbol_features_are_exact_not_prefix_attributed() -> None:
    # One spelling family, two facts: networking and pure helpers. The core
    # compile() builtin needs no feature; the dbm module does.
    assert feature_for_symbol("molt_socket_new") == "stdlib_net"
    assert feature_for_symbol("molt_socket_htons") is None
    assert feature_for_symbol("molt_compile_builtin") is None
    assert feature_for_symbol("molt_dbm_dumb_open") == "stdlib_dbm"
    assert feature_for_symbol("molt_signal_default_int_handler") is None
    assert feature_for_symbol("molt_hash_builtin") is None
    for symbol in (
        "molt_hash_new",
        "molt_hash_update",
        "molt_hash_copy",
        "molt_hash_digest",
    ):
        assert feature_for_symbol(symbol) == "stdlib_crypto"


def test_sqlite_target_availability_is_generated_for_profiles_and_admission() -> None:
    assert runtime_symbol_available_on_target(
        "molt_sqlite3_connect",
        target=_target("x86_64-unknown-linux-gnu"),
    )
    assert not runtime_symbol_available_on_target(
        "molt_sqlite3_connect",
        target=_target("wasm32-wasip1"),
    )
    assert not runtime_symbol_available_on_target(
        "molt_sqlite3_connect",
        target=_target("wasm32-unknown-unknown"),
    )
    assert features_unsupported_on_target(
        target_arch="wasm32", target_os="wasi"
    ) == frozenset({"sqlite"})


@pytest.mark.parametrize(
    ("triple", "target_os", "available"),
    [
        ("aarch64-apple-darwin", "macos", True),
        ("x86_64-unknown-linux-gnu", "linux", True),
        ("wasm32-wasip1", "wasi", True),
        ("wasm32-unknown-unknown", "none", True),
        ("x86_64-pc-windows-msvc", "windows", False),
    ],
)
def test_networking_has_no_windows_provider(
    triple: str, target_os: str, available: bool
) -> None:
    for symbol in ("molt_socketpair", "molt_socket_new", "molt_ssl_wrap_socket"):
        assert (
            runtime_symbol_available_on_target(
                symbol,
                target=_target(triple),
            )
            is available
        )
    unsupported = features_unsupported_on_target(
        target_arch=triple.split("-", 1)[0], target_os=target_os
    )
    assert ("stdlib_net" in unsupported) is not available


@pytest.mark.parametrize(
    "triple,expected",
    [
        ("x86_64-pc-windows-msvc", True),
        ("x86_64-pc-windows-gnu", True),
        ("aarch64-pc-windows-msvc", True),
        ("x86_64-unknown-linux-gnu", False),
        ("aarch64-unknown-linux-musl", False),
        ("aarch64-apple-darwin", False),
        ("wasm32-wasip1", False),
        ("wasm32-unknown-unknown", False),
    ],
)
def test_windows_locale_provider_requires_actual_target_os(
    triple: str, expected: bool
) -> None:
    _assert_windows_locale_availability(_target(triple), expected)


@pytest.mark.parametrize(
    "host,expected",
    [("x86_64-pc-windows-msvc", True), ("x86_64-unknown-linux-gnu", False)],
)
def test_windows_locale_provider_follows_the_resolved_host(
    monkeypatch: pytest.MonkeyPatch, host: str, expected: bool
) -> None:
    # The host's OS comes from the same resolution as its arch (HF-608): a
    # target cannot pair one host's arch with another OS.
    monkeypatch.setattr("molt.native_target._host_target_triple", lambda **_: host)
    _assert_windows_locale_availability(_target(None), expected)


def _assert_windows_locale_availability(target, expected: bool) -> None:
    assert (
        runtime_symbol_available_on_target(
            "molt_locale_getdefaultlocale", target=target
        )
        is expected
    )
    for symbol in (
        "molt_locale_getencoding",
        "molt_locale_setlocale",
        "molt_locale_constants",
    ):
        assert runtime_symbol_available_on_target(symbol, target=target)


@pytest.mark.parametrize(
    "triple,networking",
    [
        ("x86_64-unknown-linux-gnu", "server"),
        ("aarch64-apple-darwin", "server"),
        ("x86_64-pc-windows-msvc", None),
        ("aarch64-pc-windows-msvc", None),
    ],
)
def test_a_receipt_names_the_least_profile_of_each_entry(
    triple: str, networking: str | None
) -> None:
    """The compiler takes the runtime of ``auto`` and each refusal from these."""
    least = _least_profiles(resolve_native_target_spec(triple))
    expected = {
        "molt_capabilities_has": None,
        "molt_asyncio_event_new": "micro",
        "molt_re_compile": "edge",
        "molt_unicodedata_category": "standard",
        "molt_hash_new": "server",
        "molt_socketpair": networking,
        "molt_sqlite3_connect": "full",
        "molt_unicodedata_lookup": "full",
        "molt_unicodedata_name": "full",
        "molt_locale_getdefaultlocale": None,
    }
    assert {symbol: least.get(symbol) for symbol in expected} == expected


def test_high_level_gpu_intrinsics_require_gpu_primitives() -> None:
    for symbol in (
        "molt_gpu_linear_contiguous",
        "molt_gpu_tensor__zeros",
        "molt_gpu_interop_decode_f16_bytes_to_f32",
        "molt_gpu_prim_create_tensor",
    ):
        assert feature_for_symbol(symbol) == "molt_gpu_primitives"


# --- No runtime export stands in for a disabled feature ---------------------

# A cfg predicate that holds only when a feature, or the networking provider a
# feature selects, is off. Target-only alternatives (`not(target_arch = ...)`)
# are separate providers, not stand-ins.
_FEATURE_FACT = re.compile(
    r"feature\s*=|\bmolt_has_net_io\b|\bmolt_wasm_net\b|\bmolt_net\b"
)


def _negates_feature(cfg: str) -> bool:
    """Whether some `not(...)` in *cfg* negates a feature-derived fact."""
    start = cfg.find("not(")
    while start != -1:
        depth, index = 0, start + len("not")
        for index in range(start + len("not"), len(cfg)):
            depth += {"(": 1, ")": -1}.get(cfg[index], 0)
            if depth == 0:
                break
        if _FEATURE_FACT.search(cfg[start:index]):
            return True
        start = cfg.find("not(", start + 1)
    return False


_ATTRIBUTE = re.compile(r"^\s*#\[(.*)\]\s*$")
_MOD_DECL = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;")
_EXPORT = re.compile(r"^\s*pub\s+(?:unsafe\s+)?extern\s+\"C\"\s+fn\s+(\w+)")
_GENERATED_RESOLVERS = RUNTIME_CRATE / "src" / "intrinsics" / "generated_resolvers"


def _cfgs(attributes: list[str]) -> list[str]:
    return [attribute for attribute in attributes if attribute.startswith("cfg(")]


def _lines(path: Path) -> list[str]:
    """The source lines of *path*, with each attribute on one line."""
    return re.sub(
        r"^\s*#\[[^\]]*\]",
        lambda match: "\n" + " ".join(match.group().split()),
        path.read_text(encoding="utf-8"),
        flags=re.MULTILINE,
    ).splitlines()


def _runtime_modules(
    path: Path, inherited: list[str], crate_src: Path
) -> Iterator[tuple[Path, list[str]]]:
    """Yield *path* and its module tree, each file with the cfgs above it.

    A satellite crate's own source compiled inline (``#[path]`` into another
    crate) while its crate feature is off is the same implementation linked
    from a different crate, not a stand-in, so files outside *crate_src* are
    walked for nested modules only.
    """
    if path.resolve().is_relative_to(crate_src.resolve()):
        yield path, inherited
    source = path.read_text(encoding="utf-8")
    if not re.search(r"\bmod\s+\w+\s*;", source):
        return
    attributes: list[str] = []
    for line in _lines(path):
        if match := _ATTRIBUTE.match(line):
            attributes.append(match.group(1))
            continue
        if line.strip().startswith("//") or not line.strip():
            continue
        if (decl := _MOD_DECL.match(line)) is not None:
            explicit = next(
                (
                    attribute[len('path = "') : -1]
                    for attribute in attributes
                    if attribute.startswith('path = "')
                ),
                None,
            )
            base = (
                path.parent
                if path.name in {"lib.rs", "mod.rs"}
                else path.with_suffix("")
            )
            candidates = (
                [path.parent / explicit]
                if explicit is not None
                else [base / f"{decl.group(1)}.rs", base / decl.group(1) / "mod.rs"]
            )
            for child in candidates:
                if (
                    child.is_file()
                    and child.resolve().parent != _GENERATED_RESOLVERS.resolve()
                ):
                    yield from _runtime_modules(
                        child, inherited + _cfgs(attributes), crate_src
                    )
                    break
        attributes = []


@cache
def _shipped_modules() -> tuple[tuple[Path, list[str]], ...]:
    return tuple(
        row
        for lib in sorted((ROOT / "runtime").glob("*/src/lib.rs"))
        for row in _runtime_modules(lib, [], lib.parent)
    )


def _feature_off_exports(path: Path, inherited: list[str]) -> list[str]:
    """The exports in *path* defined only when a feature is off."""
    found: list[str] = []
    attributes: list[str] = []
    for line in _lines(path):
        if match := _ATTRIBUTE.match(line):
            attributes.append(match.group(1))
            continue
        if line.strip().startswith("//") or not line.strip():
            continue
        if (
            export := _EXPORT.match(line)
        ) is not None and "unsafe(no_mangle)" in " ".join(attributes):
            cfgs = inherited + _cfgs(attributes)
            if any(_negates_feature(cfg) for cfg in cfgs):
                found.append(f"{export.group(1)} {cfgs}")
        attributes = []
    return found


def test_no_runtime_export_stands_in_for_a_disabled_feature() -> None:
    """A feature-off build lacks the feature's symbols; nothing replaces them.

    The generated resolvers' absence probes prove declared intrinsics are
    absent outside their cfg. This walks every runtime crate's module tree for
    the remaining shape: an export compiled only when a feature (or the
    networking provider it selects) is off, which would move a missing
    feature from build time to run time.
    """
    assert [
        f"{path.relative_to(ROOT)}: {export}"
        for path, inherited in _shipped_modules()
        for export in _feature_off_exports(path, inherited)
    ] == []


def test_feature_off_export_scan_detects_module_and_item_gates(tmp_path: Path) -> None:
    src = tmp_path / "src"
    src.mkdir()
    (src / "lib.rs").write_text(
        '#[cfg(not(any(molt_has_net_io, target_arch = "wasm32")))]\nmod stubs;\nmod real;\n',
        encoding="utf-8",
    )
    (src / "stubs.rs").write_text(
        '#[unsafe(no_mangle)]\npub extern "C" fn molt_socket_new() -> u64 { 0 }\n',
        encoding="utf-8",
    )
    (src / "real.rs").write_text(
        '#[cfg(not(feature = "stdlib_dbm"))]\n#[unsafe(no_mangle)]\n'
        'pub extern "C" fn molt_compile_builtin() -> u64 { 0 }\n'
        '#[cfg(not(target_arch = "wasm32"))]\n#[unsafe(no_mangle)]\n'
        'pub extern "C" fn molt_native_only() -> u64 { 0 }\n',
        encoding="utf-8",
    )
    assert [
        export.split()[0]
        for path, inherited in _runtime_modules(src / "lib.rs", [], src)
        for export in _feature_off_exports(path, inherited)
    ] == ["molt_socket_new", "molt_compile_builtin"]


# --- Branches inside a body (HF-1501) ---------------------------------------

# Comments, strings and character literals: text that holds no Rust structure.
_RUST_TEXT = re.compile(
    r"""//[^\n]*|/\*.*?\*/|b?r(\#*)".*?"\1|b?"(?:\\.|[^"\\])*"|'(?:\\.[^']*|[^\\'])'""",
    re.DOTALL,
)
# The items that can hold a branch. A static runs to its semicolon.
_ITEM = re.compile(
    r"((?:#\[[^\]]*\]\s*)*)"
    r"(?:pub(?:\([^)]*\))?\s+)?(?:(?:const|async|unsafe|extern)\s+)*"
    r"(?:(fn|mod)\s+(\w+)|(?<!')(?:static(?:\s+mut)?|const)\s+(\w+)\s*:(?!:)"
    r"|macro_rules!\s*(\w+))"
)
_CFG_USE = re.compile(r"cfg!\s*\(|#!?\[\s*cfg(?:_attr)?\s*\(")
_CFG_FACT = re.compile(
    r'(?<!\w)feature\s*=\s*"([^"]+)"|\b(molt_(?:has_|wasm_)?net(?:_io)?)\b'
)
_ATTRIBUTE_TEXT = re.compile(r"#\[(.*?)\]\s*(?=#|\Z)", re.DOTALL)
_DATA_TYPE = re.compile(r"(?:pub(?:\([^)]*\))?\s+)?(?:struct|enum|union)\s|\w+\s*:")
_BRACKET = re.compile(r"[(){}\[\];]")


def _blank(match: re.Match[str]) -> str:
    return re.sub(r"[^\n]", " ", match.group())


def _close(code: str, start: int) -> int:
    """The offset past the bracket that closes the one at *start*."""
    depth = 0
    for match in _BRACKET.finditer(code, start):
        if match.group() in "([{":
            depth += 1
        elif match.group() in ")]}":
            depth -= 1
            if depth == 0:
                return match.end()
    raise ValueError("unbalanced Rust source")


def _body(code: str, start: int) -> tuple[int, int] | None:
    """The braced body of the item whose name ends at *start*, if it has one."""
    at = start
    while (match := _BRACKET.search(code, at)) is not None:
        if match.group() == "{":
            return match.start(), _close(code, match.start())
        if match.group() not in "([":
            return None
        at = _close(code, match.start())
    return None


def _semicolon(code: str, start: int) -> int:
    """The end of the constant whose name ends at *start*."""
    at = start
    while (match := _BRACKET.search(code, at)) is not None:
        if match.group() not in "([{":
            return match.end()
        at = _close(code, match.start())
    return len(code)


def _cfg_features(cfg: str) -> set[str]:
    """The declared runtime features a cfg text depends on."""
    named = {feature or "stdlib_net" for feature, _provider in _CFG_FACT.findall(cfg)}
    return named & RUNTIME_FEATURES


def _gated_statement(code: str, start: int) -> tuple[int, int]:
    """The statement, arm or field that the attribute ending at *start* gates."""
    while (attribute := re.compile(r"\s*#\[").match(code, start)) is not None:
        start = _close(code, attribute.end() - 1)
    at = start
    while (match := re.compile(r"[(){}\[\];,]").search(code, at)) is not None:
        if match.group() in ")]},":
            return start, match.start()
        if match.group() == ";":
            return start, match.end()
        at = _close(code, match.start())
        if match.group() == "{" and not re.compile(r"\s*(?:=>|else\b|[.?])").match(
            code, at
        ):
            return start, at
    return start, len(code)


def _terms(cfg: str) -> list[str]:
    """The comma-separated terms of *cfg* at bracket depth zero."""
    terms, depth, at = [], 0, 0
    for index, char in enumerate(cfg):
        depth += {"(": 1, ")": -1}.get(char, 0)
        if char == "," and depth == 0:
            terms.append(cfg[at:index])
            at = index + 1
    return [term.strip() for term in (*terms, cfg[at:]) if term.strip()]


def _needs(cfg: str, on: bool = True) -> set[str]:
    """What must be on (or off, for ``on=False``) wherever *cfg* holds.

    The names are the declared features and ``test``. ``any(A, B)`` holds
    without A, so it needs neither.
    """
    head = re.match(
        r"(cfg!|cfg_attr|cfg|all|any|not)\s*\((.*)\)$", cfg.strip(), re.DOTALL
    )
    if head is None:
        named = _cfg_features(cfg) | ({"test"} if cfg.strip() == "test" else set())
        return named if on else set()
    operator, terms = head.group(1), _terms(head.group(2))
    if operator == "not":
        # not(all(A, B)) is any(not(A), not(B)), and the other way round.
        inner = re.match(r"(all|any|not)\s*\((.*)\)$", terms[0], re.DOTALL)
        if inner is None:
            return set() if on else _needs(terms[0])
        if inner.group(1) == "not":
            return _needs(_terms(inner.group(2))[0], on)
        operator = "any" if inner.group(1) == "all" else "all"
        terms = [f"not({term})" for term in _terms(inner.group(2))]
    elif operator == "cfg_attr":
        terms = terms[:1]
    needs = [_needs(term, on) for term in terms]
    if not needs:
        return set()
    return set.intersection(*needs) if operator == "any" else set.union(*needs)


@dataclass
class _Branch:
    """What one function or constant compiles with a feature, and without it."""

    on: list[str] = field(default_factory=list)
    off: list[str] = field(default_factory=list)


def _undeclared_branches(
    source: str, inherited: list[str]
) -> dict[tuple[str, str], _Branch]:
    """Each ``(item, feature)`` whose meaning changes with an undeclared feature.

    Two shapes hide a feature from reachability: a cfg inside a function, a
    constant, a static or a macro, and an item that exists for the feature-off
    build. An item declares a feature through its symbol's manifest cfg or
    through a cfg on it or a module around it. A module that only the
    feature-off build has is one finding, at its ``mod`` line. Test code is not
    shipped, so it is free. A field, a variant and a data type decide nothing:
    the function that uses one does.
    """
    code = _RUST_TEXT.sub(_blank, source)
    items: list[tuple[int, int, bool, str, list[str]]] = []
    for match in _ITEM.finditer(code):
        _attributes, kind, function, constant, macro = match.groups()
        span = (
            _body(code, match.end())
            if constant is None
            else (match.end(), _semicolon(code, match.end()))
        )
        if span is not None:
            cfgs = _cfgs(_ATTRIBUTE_TEXT.findall(source[match.start(1) : match.end(1)]))
            name = function or constant or macro
            items.append((*span, kind != "mod", name, cfgs))

    found: dict[tuple[str, str], _Branch] = {}
    for use in _CFG_USE.finditer(code):
        around = [row for row in items if row[0] <= use.start() < row[1]]
        cfgs = [*inherited, *(cfg for row in around for cfg in row[4])]
        end = _close(code, use.end() - 1)
        cfg = source[use.start() : end].lstrip("#![ \n")
        declared = {name for each in cfgs for name in _needs(each)}
        if "test" in declared or "test" in _needs(cfg):
            continue
        name = max((row for row in around if row[2]), default=(0, 0, True, None))[3]
        if name is not None:
            symbol = name.removesuffix("_attached_body")
            if (feature := feature_for_symbol(symbol)) is not None:
                declared.add(feature)
        else:
            # The `mod` line of a feature-off module already reports it.
            declared.update(
                feature
                for each in cfgs
                if _negates_feature(each)
                for feature in _cfg_features(each)
            )
        features = _cfg_features(cfg) - declared
        if not features:
            continue
        off = _negates_feature(cfg)
        if cfg.startswith("cfg!"):
            text = cfg
        else:
            begin, stop = _gated_statement(code, code.index("]", end) + 1)
            text = " ".join(source[begin:stop].split())
            if name is None:
                if _DATA_TYPE.match(text) or not (off or "path" in cfg):
                    continue
                head = text.partition("{")[0].strip()
                item = re.search(r"\b(?:fn|mod|const|static|type)\s+(\w+)", head)
                name = item.group(1) if item else head
        for feature in features:
            branch = found.setdefault((name or cfg, feature), _Branch())
            (branch.off if off else branch.on).append(text)
    return found


_RUNTIME_SRC = "runtime/molt-runtime/src/"

# Core code may touch an object that only the feature's own code creates. The
# answer without the feature is then the same, because no such object exists.
# This is a list and not a derived set: "the branch names an item only the
# feature has" also holds for `"zip" => Format::Zip`, the defect itself. So a
# row names its object, and every feature-on statement must use that object.
# What such a function does instead, without the feature, is in _WITHOUT_FEATURE.
_FEATURE_OBJECTS = {
    "io_poller": "the I/O driver; only socket and stream futures register with it",
    "poller": "the I/O driver, bound to a local before the workers stop",
    "io_wait_poll_fn_addr": "the poll function of an I/O wait future",
    "traced_net_poll_kind": "trace names of the socket futures' poll functions",
    "net_task_shape_for_poll_fn": "object shapes of the socket futures",
    "RuntimeCallable": "poll functions of socket futures, one constant for each",
    "targets": "the same poll functions, one match arm for each",
    "molt_binascii_a2b_base64": "an intrinsic that declares the feature itself",
    "BlockOnWaitSpec::Io": "the wait of an I/O wait future",
    "DetachedResource": "the socket or websocket an I/O wait future owned",
    "ObjectShapeResourceSlot": "the socket or websocket slot of such a future",
    "SOCK_REGISTRY": "TLS sockets; only the gated wrap_socket adds one",
    "socket_state": "socket tables; only socket code fills them",
    "socket_runtime_state_clear": "empties the socket tables at exit",
    "molt_runtime_serial": "links the leaf crate's function table to the runtime",
}
_SERVES_FEATURE_OBJECTS: dict[tuple[str, str, str], tuple[str, ...]] = {
    (_RUNTIME_SRC + path, function, feature): tuple(objects)
    for path, function, feature, *objects in (
        (
            "async_rt/channels/websocket.rs",
            "molt_ws_close_attached_body",
            "stdlib_net",
            "io_poller",
        ),
        ("async_rt/channels/websocket.rs", "ws_ref_dec", "stdlib_net", "io_poller"),
        (
            "async_rt/event_loop.rs",
            "molt_event_loop_run_once_attached_body",
            "stdlib_net",
            "io_poller",
        ),
        ("async_rt/event_loop/park.rs", "park", "stdlib_net", "io_poller"),
        (
            "async_rt/generators_async_future.rs",
            "cancel_future_task",
            "stdlib_net",
            "io_poller",
        ),
        (
            "async_rt/poll.rs",
            "is_io_wait_poll_fn",
            "stdlib_net",
            "io_wait_poll_fn_addr",
        ),
        ("async_rt/poll.rs", "traced_poll_kind", "stdlib_net", "traced_net_poll_kind"),
        (
            "async_rt/scheduler/block_wait.rs",
            "wait_spec_for_ptr",
            "stdlib_net",
            "io_wait_poll_fn_addr",
        ),
        ("async_rt/scheduler/mod.rs", "drain_ready", "stdlib_net", "io_poller"),
        (
            "async_rt/scheduler/mod.rs",
            "molt_block_on_attached_body",
            "stdlib_net",
            "BlockOnWaitSpec::Io",
        ),
        (
            "builtins/functions/runtime_callables_generated.rs",
            "runtime_poll_callable_target_ptr",
            "stdlib_net",
            "RuntimeCallable",
            "targets",
        ),
        (
            "builtins/ssl.rs",
            "molt_ssl_socket_close_attached_body",
            "stdlib_net",
            "SOCK_REGISTRY",
        ),
        (
            "intrinsics/generated.rs",
            "intrinsic_argument_binding",
            "stdlib_serial",
            "molt_binascii_a2b_base64",
        ),
        ("object/heap_lifecycle.rs", "release_all", "stdlib_net", "DetachedResource"),
        (
            "object/mod.rs",
            "object_shape_clear_cycle_edges",
            "stdlib_net",
            "ObjectShapeResourceSlot",
        ),
        (
            "object/mod.rs",
            "task_shape_for_poll_fn",
            "stdlib_net",
            "net_task_shape_for_poll_fn",
        ),
        (
            "state/lifecycle.rs",
            "runtime_teardown_inner",
            "stdlib_net",
            "socket_runtime_state_clear",
        ),
        (
            "state/lifecycle.rs",
            "shutdown_started_runtime_workers",
            "stdlib_net",
            "poller",
        ),
        (
            "state/runtime_state.rs",
            "initialize_runtime_state",
            "stdlib_serial",
            "molt_runtime_serial",
        ),
        (
            "state/runtime_state.rs",
            "with_process_registry",
            "stdlib_net",
            "io_poller",
            "socket_state",
        ),
    )
}

# The exact text of each feature-off statement in core code. The first five are
# what a function above does when no feature object can exist. The last three
# compile a satellite crate's own source into the runtime while that crate is
# not linked: the same code, from one file.
_WITHOUT_FEATURE = {
    (_RUNTIME_SRC + path, item, feature): [text]
    for path, item, feature, text in (
        (
            "async_rt/event_loop/park.rs",
            "park",
            "stdlib_net",
            "std::thread::sleep(crate::async_rt::host_progress::idle_wait_duration("
            " false, timeout, ));",
        ),
        (
            "async_rt/generators_async_future.rs",
            "cancel_future_task",
            "stdlib_net",
            "let _ = poll_fn;",
        ),
        (
            "async_rt/poll.rs",
            "is_io_wait_poll_fn",
            "stdlib_net",
            "{ let _ = poll_fn; false }",
        ),
        (
            "builtins/ssl.rs",
            "molt_ssl_socket_close_attached_body",
            "stdlib_net",
            "let _ = id;",
        ),
        (
            "object/mod.rs",
            "object_shape_clear_cycle_edges",
            "stdlib_net",
            "assert!( resource_slot == ObjectShapeResourceSlot::None,"
            ' "I/O wait futures require a networking provider" );',
        ),
        ("lib.rs", "bridge", "stdlib_http", "mod bridge;"),
        (
            "lib.rs",
            "pub use crate::builtins::functions_logging::*;",
            "stdlib_http",
            "pub use crate::builtins::functions_logging::*;",
        ),
        (
            "builtins/mod.rs",
            "functions_logging",
            "stdlib_http",
            "pub(crate) mod functions_logging;",
        ),
    )
}

# OPEN, HF-1501: the import search no longer reads archives, but `read_file`, the
# extension check and the zip source loader still do. Without the feature they
# answer that the archive member is absent or unsupported, and no symbol declares
# the feature. The set ends when only `zipimport` reads archives
# (docs/design/foundation/import_native_default_finders.md, section 14). No row
# may join this set.
_ARCHIVE_SEARCH_OPEN = {
    (
        _RUNTIME_SRC + "builtins/platform_importlib_support.rs",
        function,
        "stdlib_archive",
    )
    for function in (
        "zip_archive_entry_exists",
        "zip_archive_has_prefix",
        "zip_archive_read_entry",
    )
}


def test_no_runtime_function_hides_a_feature_in_its_body() -> None:
    """Reachability sees a symbol's declared feature, never a branch inside it.

    ``auto`` links the smallest tier that holds the declared features, so a body
    that needs one more feature takes its feature-off branch without a word.
    """
    found = {
        (path.relative_to(ROOT).as_posix(), function, feature): gated
        for path, inherited in _shipped_modules()
        if "cfg" in (source := path.read_text(encoding="utf-8"))
        and _cfg_features(source)
        for (function, feature), gated in _undeclared_branches(
            source, inherited
        ).items()
    }
    assert (
        set(found)
        == set(_SERVES_FEATURE_OBJECTS) | set(_WITHOUT_FEATURE) | _ARCHIVE_SEARCH_OPEN
    )
    assert [
        (row, statement)
        for row, branch in found.items()
        if row not in _ARCHIVE_SEARCH_OPEN
        for statement in branch.on
        if not any(
            re.search(rf"(?<!\w){name}(?!\w)", statement)
            for name in _SERVES_FEATURE_OBJECTS.get(row, ())
        )
    ] == []
    assert {
        row: branch.off
        for row, branch in found.items()
        if branch.off and row not in _ARCHIVE_SEARCH_OPEN
    } == _WITHOUT_FEATURE
    # Every object is explained, and no explanation outlives its rows.
    used = {name for objects in _SERVES_FEATURE_OBJECTS.values() for name in objects}
    assert used == set(_FEATURE_OBJECTS)


def test_undeclared_branch_scan_refuses_each_hidden_shape() -> None:
    # The two shutil shapes and the archive twin as HF-1501 found them, then the
    # same twin as each other kind of item.
    source = """
pub(crate) fn molt_shutil_probe_attached_body(name: &str) -> u64 {
    match name {
        #[cfg(feature = "stdlib_archive")]
        "zip" => { Format::Zip.id() }
        _ => 0, // a brace in text: }
    }
}
fn expression(name: &str) -> bool {
    cfg!(feature = "stdlib_archive") && name.ends_with('}')
}
#[cfg(feature = "stdlib_archive")]
fn twin(rows: [u8; 2]) -> bool { rows[0] == 0 }
#[cfg(not(feature = "stdlib_archive"))]
fn twin(_rows: [u8; 2]) -> bool { false }
// Declared by the symbol, by the item, and by nothing a symbol declares.
fn molt_ast_parse_attached_body() { if cfg!(feature = "stdlib_ast") {} }
#[cfg(feature = "stdlib_archive")]
fn gated() { #[cfg(feature = "stdlib_archive")] let _ = 1; }
fn vectorized() { #[cfg(feature = "simdutf")] let _ = 1; }
#[cfg(target_os = "linux")]
fn per_target() -> u8 { 1 }
#[cfg(not(target_os = "linux"))]
fn per_target() -> u8 { 2 }
#[cfg(test)]
mod tests { fn check() { if cfg!(feature = "stdlib_archive") {} } }
#[cfg(any(test, not(feature = "stdlib_archive")))]
mod inline_twin { pub fn hidden() {} }
#[cfg(not(feature = "stdlib_archive"))]
use crate::absent::open as open_archive;
#[cfg(not(feature = "stdlib_archive"))]
impl Reader for Absent { fn read(&self) {} }
#[cfg_attr(feature = "stdlib_archive", path = "real.rs")]
mod by_path;
#[cfg(not(feature = "stdlib_archive"))]
const LIMIT: usize = 0;
const HAS_ZIP: bool = cfg!(feature = "stdlib_archive");
static FORMATS: &[(&str, u8)] = &[("tar", 1), #[cfg(feature = "stdlib_archive")] ("zip", 2)];
macro_rules! has_zip { () => { cfg!(feature = "stdlib_archive") }; }
#[cfg(any(feature = "stdlib_archive", feature = "stdlib_ast"))]
fn either() -> bool { cfg!(feature = "stdlib_archive") }
"""
    use = 'cfg!(feature = "stdlib_archive")'
    hidden = {
        "molt_shutil_probe_attached_body": (['"zip" => { Format::Zip.id() }'], []),
        "expression": ([use], []),
        "twin": ([], ["fn twin(_rows: [u8; 2]) -> bool { false }"]),
        "inline_twin": ([], ["mod inline_twin { pub fn hidden() {} }"]),
        "use crate::absent::open as open_archive;": (
            [],
            ["use crate::absent::open as open_archive;"],
        ),
        "impl Reader for Absent": (
            [],
            ["impl Reader for Absent { fn read(&self) {} }"],
        ),
        "by_path": (["mod by_path;"], []),
        "LIMIT": ([], ["const LIMIT: usize = 0;"]),
        "HAS_ZIP": ([use], []),
        "FORMATS": (['("zip", 2)'], []),
        "has_zip": ([use], []),
        "either": ([use], []),
    }
    assert _undeclared_branches(source, []) == {
        (item, "stdlib_archive"): _Branch(*texts) for item, texts in hidden.items()
    }
    # A module that needs the feature declares it for everything in it.
    assert _undeclared_branches(source, ['cfg(feature = "stdlib_archive")']) == {}


def _mod_builtins_cfg_prefix(lib_rs: str) -> str | None:
    """Return the `#[cfg(...)]` attribute gating `mod builtins;`, or None.

    Matches an optional attribute line immediately preceding the module
    declaration. When `mod builtins;` is declared unconditionally (the correct
    core-authority shape) this returns None.
    """
    match = re.search(
        r"(?:#\[cfg\(([^\]]+)\)\]\s*\n)?[ \t]*mod builtins;",
        lib_rs,
    )
    assert match is not None, "lib.rs must declare `mod builtins;`"
    return match.group(1)


def _expand_cargo_feature_names(feature: str, features: dict) -> set[str]:
    """Transitively expand *feature* to the molt-runtime feature names reached.

    Skips ``dep:crate`` and ``crate/feat`` / ``crate?/feat`` cross-crate
    activations (they select dependency features, not molt-runtime's own).
    Includes the seed feature itself so a directly-triggering seed is caught.
    """
    reached: set[str] = set()
    stack = [feature]
    while stack:
        current = stack.pop()
        if current in reached:
            continue
        reached.add(current)
        for entry in features.get(current, []):
            if entry.startswith("dep:") or "/" in entry:
                continue
            stack.append(entry)
    return reached


def test_core_builtins_authority_compiles_unconditionally() -> None:
    """`builtins` is the crate-root CORE authority and must never be gated.

    `runtime/molt-runtime/src/builtins/mod.rs` re-exports the core runtime
    symbols (`raise_exception`, `to_i64`/`to_f64`, `molt_type_new`,
    `attr_lookup_ptr`, `ellipsis_bits`, the whole exception machinery) that
    ~230 files reference UNCONDITIONALLY via `crate::…`. Gating the module
    behind a derived `molt_runtime_builtins` cfg (or any other cfg) drops it for
    feature subsets that enable no `stdlib_*`/`builtin_*` feature — e.g. the
    wasm-browser split-runtime numpy/scipy compute plan — producing thousands of
    `E0433 cannot find 'builtins' in 'crate'` / `E0432 unresolved import`
    errors. Only the OPTIONAL stdlib submodules inside `builtins/mod.rs` may be
    feature-gated (they already are, internally); the core module is
    unconditional by construction.
    """

    lib_rs = (RUNTIME_CRATE / "src" / "lib.rs").read_text(encoding="utf-8")
    build_rs = (RUNTIME_CRATE / "build.rs").read_text(encoding="utf-8")

    cfg = _mod_builtins_cfg_prefix(lib_rs)
    assert cfg is None, (
        "`mod builtins;` must compile UNCONDITIONALLY (it is the crate-root "
        "core authority), but it is gated behind "
        f"`#[cfg({cfg})]`. Remove the outer gate; keep only the per-feature "
        "gates on the OPTIONAL stdlib submodules inside builtins/mod.rs."
    )

    # The vestigial derived cfg must be fully removed, not merely unreferenced,
    # so a future edit cannot silently re-gate the core module.
    assert "molt_runtime_builtins" not in lib_rs
    assert "molt_runtime_builtins" not in build_rs


def test_zero_stdlib_wasm_browser_profile_keeps_core_builtins() -> None:
    """Regression for the witness blocker: the MINIMAL zero-stdlib wasm-browser
    split-runtime feature set must still compile the core builtins authority.

    The browser split-runtime numpy/scipy compute runtime is built with
    ``cargo rustc -p molt-runtime --target wasm32-wasip1 --lib
    --no-default-features --features wasm_freestanding`` — a feature set that
    enables NONE of the ``stdlib_*``/``builtin_*``/``sqlite``/
    ``molt_gpu_primitives`` features. This test asserts that fact from
    Cargo.toml (so the reproduction stays honest), then asserts the core
    ``builtins`` module is not gated out of such a build. Under the previous
    ``#[cfg(molt_runtime_builtins)]`` gating this feature set dropped
    ``mod builtins`` and produced 2824 compile errors that reached the witness;
    the existing gate tests never exercised a zero-stdlib profile, which is the
    coverage gap this closes.
    """

    cargo = tomllib.loads((RUNTIME_CRATE / "Cargo.toml").read_text(encoding="utf-8"))
    features = cargo.get("features", {})

    def _triggers_builtins(feature: str) -> bool:
        upper = feature.upper()
        return (
            upper.startswith("STDLIB_")
            or upper.startswith("BUILTIN_")
            or upper in {"SQLITE", "MOLT_GPU_PRIMITIVES"}
        )

    reached = _expand_cargo_feature_names("wasm_freestanding", features)
    triggering = sorted(f for f in reached if _triggers_builtins(f))
    assert triggering == [], (
        "wasm_freestanding unexpectedly chains builtins-triggering features "
        f"{triggering}; the zero-stdlib reproduction is no longer minimal — "
        "update this test to a feature set that truly enables no stdlib_/"
        "builtin_ feature."
    )

    lib_rs = (RUNTIME_CRATE / "src" / "lib.rs").read_text(encoding="utf-8")
    assert _mod_builtins_cfg_prefix(lib_rs) is None, (
        "The zero-stdlib wasm-browser split-runtime feature set enables no "
        "builtins-triggering feature, so any cfg gating `mod builtins;` drops "
        "the crate-root core authority and reintroduces the witness blocker."
    )
