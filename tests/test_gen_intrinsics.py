from __future__ import annotations

import importlib
import json
from pathlib import Path

import pytest

from tools import gen_intrinsics
from tools.check_rust_toolchain import RUST_EDITION
from tools.import_file import molt_module_name
from tools.intrinsic_manifest import parse_intrinsic_manifest
from tools.public_objects import load_public_objects


ROOT = Path(__file__).resolve().parents[1]


@pytest.mark.parametrize("version", ["3.12", "3.14"])
def test_public_object_declaration_matches_cpython_census(version: str) -> None:
    fixture = json.loads(
        (
            ROOT
            / "tests/fixtures/public_object_identity"
            / f"cpython-{version}-darwin.json"
        ).read_text(encoding="utf-8")
    )
    assert fixture["implementation"] == "cpython"
    assert fixture["version"][:2] == [int(part) for part in version.split(".")]
    for symbol, identity in load_public_objects().items():
        if fixture["version"][1] < identity.min_python_minor:
            continue
        expected = {
            "kind": identity.kind.value,
            "__name__": identity.name,
            "__qualname__": identity.qualname,
            "__module__": identity.module,
        }
        for binding in identity.bindings:
            module, _, name = binding.rpartition(".")
            assert fixture["modules"][module]["objects"][name] == expected, (
                symbol,
                binding,
            )


def test_public_census_oracle_uses_the_compiled_consumers_bootstrap(
    tmp_path: Path,
) -> None:
    import sys
    from types import SimpleNamespace

    from tests.process_guard_common import run_guarded_test_process
    from tools.cpython_census import public_objects as census

    # This control is independent of the census emitter. inspect, imported by
    # the driver/pytest, attaches collections.abc; a minimal consumer does not.
    control = tmp_path / "namespace_control.py"
    control.write_text(
        "import json, collections\n"
        "print(json.dumps(sorted(name for name in vars(collections) "
        "if not name.startswith('_'))))\n",
        encoding="utf-8",
    )
    actual = run_guarded_test_process(
        [sys.executable, "-I", "-S", str(control)], check=True
    )
    expected = set(json.loads(actual.stdout))
    module, observation = census.observe(
        "collections", SimpleNamespace(run=run_guarded_test_process)
    )
    assert module == "collections"
    assert set(observation["objects"]) == expected
    assert "abc" not in expected


def test_public_census_preserves_normal_site_builtins(tmp_path: Path) -> None:
    import sys
    from types import SimpleNamespace

    from tests.process_guard_common import run_guarded_test_process
    from tools.cpython_census import public_objects as census

    control = tmp_path / "normal_builtins.py"
    names = ("copyright", "credits", "exit", "help", "license", "quit")
    control.write_text(
        "import builtins, json\n"
        f"names = {names!r}\n"
        "print(json.dumps({name: type(getattr(builtins, name)).__name__ for name in names}))\n",
        encoding="utf-8",
    )
    normal = run_guarded_test_process([sys.executable, "-I", str(control)], check=True)
    expected = json.loads(normal.stdout)
    _, observation = census.observe(
        "builtins", SimpleNamespace(run=run_guarded_test_process)
    )
    assert {name: observation["objects"][name]["kind"] for name in names} == expected


def test_backend_symbol_overrides_file_is_removed() -> None:
    module = gen_intrinsics
    overrides = ROOT / "runtime/molt-backend/src/intrinsic_symbol_overrides.rs"
    assert overrides in module.RETIRED_OUTPUTS
    for retired in module.RETIRED_OUTPUTS:
        assert not retired.exists()


def test_public_math_signatures_match_the_independent_host_binder() -> None:
    import inspect
    import sys

    for identity in load_public_objects().values():
        if (
            identity.module != "math"
            or identity.call is None
            or sys.version_info.minor < identity.min_python_minor
        ):
            continue
        declaration = identity.call
        function = getattr(importlib.import_module("math"), identity.name)
        if identity.name == "hypot":
            # CPython exposes this binder in its docstring, without a text signature.
            assert function.__text_signature__ is None
            assert function.__doc__.splitlines()[0] == "hypot(*coordinates) -> value"
            assert declaration.vararg == "coordinates"
            assert not (
                declaration.posonly
                or declaration.positional
                or declaration.kwonly
                or declaration.varkw
            )
            continue
        signature = inspect.signature(function)
        parameters = list(signature.parameters.values())
        assert declaration.posonly == tuple(
            p.name for p in parameters if p.kind == p.POSITIONAL_ONLY
        )
        assert declaration.positional == tuple(
            p.name for p in parameters if p.kind == p.POSITIONAL_OR_KEYWORD
        )
        assert declaration.kwonly == tuple(
            p.name for p in parameters if p.kind == p.KEYWORD_ONLY
        )
        assert declaration.vararg == next(
            (p.name for p in parameters if p.kind == p.VAR_POSITIONAL), None
        )
        assert declaration.varkw == next(
            (p.name for p in parameters if p.kind == p.VAR_KEYWORD), None
        )
        assert tuple(float(value) for value in declaration.kwdefaults) == tuple(
            p.default for p in parameters if p.kind == p.KEYWORD_ONLY
        )


@pytest.mark.parametrize(
    "shape",
    [
        'posonly = ["x", "x"]',
        'kwonly = ["start"]',
        'kwonly = ["tolerance"]\nkwdefaults = ["1e999"]',
    ],
)
def test_public_signature_rejects_ambiguous_or_unrepresentable_binding(
    tmp_path: Path, shape: str
) -> None:
    path = tmp_path / "public.toml"
    path.write_text(
        """[object.molt_probe]
kind = "builtin_function_or_method"
name = "probe"
qualname = "probe"
module = "math"
bindings = ["math.probe"]
[object.molt_probe.call]
"""
        + shape
        + "\n",
        encoding="utf-8",
    )
    with pytest.raises(ValueError):
        load_public_objects(path)


def test_async_sleep_intrinsic_symbol_matches_public_name() -> None:
    module = gen_intrinsics
    _raw, entries = module._load_manifest()
    symbols = {entry.name: entry.symbol for entry in entries}
    assert symbols["molt_async_sleep"] == "molt_async_sleep"


def test_all_stdlib_literal_intrinsic_requests_are_manifested() -> None:
    from molt.stdlib_intrinsic_policy import intrinsic_names_from_source

    module = gen_intrinsics
    _raw, entries = module._load_manifest()
    declared = {entry.name for entry in entries}
    stdlib = ROOT / "src" / "molt" / "stdlib"
    missing = {
        path.relative_to(stdlib).as_posix(): sorted(required - declared)
        for path in sorted(stdlib.rglob("*.py"))
        if (required := intrinsic_names_from_source(path.read_text(encoding="utf-8")))
        - declared
    }
    assert missing == {}, (
        f"stdlib intrinsic requests lack canonical declarations: {missing}"
    )


def test_manifest_literal_defaults_feed_generated_intrinsic_metadata() -> None:
    module = gen_intrinsics
    _raw, entries = module._load_manifest()

    by_name = {entry.name: entry for entry in entries}
    length_hint = by_name["molt_operator_length_hint"]

    assert length_hint.arity == 2
    assert length_hint.defaults == (0,)
    assert by_name["molt_getframe"].arity == 1
    assert by_name["molt_getframe"].defaults == (0,)
    # CPython Modules/_json.c uses On|p with strict initialized to 1.
    assert by_name["molt_json_scanstring_obj"].arity == 3
    assert by_name["molt_json_scanstring_obj"].defaults == (True,)
    for name in ("molt_require_intrinsic_runtime", "molt_load_intrinsic_runtime"):
        assert by_name[name].arity == 2
        assert by_name[name].defaults == (None,)
    assert by_name["molt_runtime_active_runtime"].arity == 0
    assert by_name["molt_runtime_active_runtime"].defaults == ()

    generated = (ROOT / "runtime/molt-runtime/src/intrinsics/generated.rs").read_text(
        encoding="utf-8"
    )
    assert "pub(crate) enum IntrinsicDefaultValue" in generated
    assert "molt_operator_length_hint" in generated
    assert "defaults: &[IntrinsicDefaultValue::Int(0)]," in generated

    registry = (ROOT / "runtime/molt-runtime/src/intrinsics/registry.rs").read_text(
        encoding="utf-8"
    )
    assert "fn attach_function_defaults" not in registry


def test_public_intrinsic_names_are_explicit_declarations() -> None:
    module = gen_intrinsics
    _raw, entries = module._load_manifest()
    by_name = {entry.name: entry for entry in entries}
    # CPython method declarations differ from runtime spelling and aliases.
    for intrinsic, expected in (
        ("molt_math_floor", "floor"),
        ("molt_operator_and", "and_"),
        ("molt_operator_countof", "countOf"),
        ("molt_json_scanstring_obj", "scanstring"),
        ("molt_string_formatter_parse", "formatter_parser"),
        ("molt_time_monotonic", "monotonic"),  # socketserver.time is an alias.
        ("molt_process_spawn", "fork_exec"),
    ):
        assert by_name[intrinsic].public.name == expected
    assert by_name["molt_capabilities_has"].public is None
    with pytest.raises(ValueError, match="public_objects.toml"):
        parse_intrinsic_manifest(
            "# python-name: public_name\ndef molt_private(value: Any) -> Any: ...\n"
        )


@pytest.mark.parametrize(
    "declaration",
    [
        "# python-name: bad-name\ndef molt_x() -> None: ...\n",
        "# python-name: \ndef molt_x() -> None: ...\n",
        "# python-name: 'quoted'\ndef molt_x() -> None: ...\n",
        "# python-name: first\n# python-name: second\ndef molt_x() -> None: ...\n",
        "# python-name: orphan\n",
        "# python-name: detached\nfrom typing import Any\ndef molt_x() -> None: ...\n",
    ],
)
def test_invalid_public_intrinsic_name_declarations_fail_closed(
    declaration: str,
) -> None:
    with pytest.raises(ValueError):
        parse_intrinsic_manifest(declaration)


@pytest.mark.parametrize("name", [True, 12, {}, "", "has space", "é"])
def test_public_intrinsic_name_facts_validate_type_and_grammar(
    name: object, tmp_path: Path
) -> None:
    import json

    declaration = tmp_path / "public.toml"
    declaration.write_text(
        '[object.molt_test]\nkind = "builtin_function_or_method"\n'
        f"name = {json.dumps(name, ensure_ascii=False)}\n"
        'qualname = "test"\nmodule = "test"\nbindings = ["test.test"]\n',
        encoding="utf-8",
    )
    with pytest.raises(ValueError):
        load_public_objects(declaration)


@pytest.mark.parametrize(
    "declaration",
    [
        "# runtime-symbol: missing\ndef molt_alias(x: Any) -> Any: ...\n",
        "# runtime-symbol: 'molt_target'\ndef molt_alias(x: Any) -> Any: ...\n",
        "# runtime-symbol: molt_target\n# runtime-symbol: molt_target\ndef molt_alias(x: Any) -> Any: ...\n",
        "# runtime-symbol: molt_target\ndef molt_alias() -> Any: ...\n",
        "# runtime-symbol: molt_target\ndef molt_alias(x: Any) -> int: ...\n",
        "# runtime-symbol: molt_target\ndef molt_alias(x: Any = None) -> Any: ...\n",
        "# runtime-symbol: molt_target\ndef molt_alias(x: Any) -> Any: ...\n# runtime-symbol: molt_alias\ndef molt_chain(x: Any) -> Any: ...\n",
        "# runtime-symbol: molt_target\n",
    ],
)
def test_intrinsic_aliases_reject_noncanonical_targets_and_signature_drift(
    declaration: str,
) -> None:
    with pytest.raises(ValueError):
        parse_intrinsic_manifest("def molt_target(x: Any) -> Any: ...\n" + declaration)


def test_distinct_public_aliases_share_only_the_executable_symbol() -> None:
    module = gen_intrinsics
    _, entries = module._load_manifest()
    by_name = {entry.name: entry for entry in entries}
    for alias, target, public_name in (
        ("molt_operator_inv", "molt_operator_invert", "inv"),
        ("molt_binascii_hexlify", "molt_binascii_b2a_hex", "hexlify"),
        ("molt_binascii_unhexlify", "molt_binascii_a2b_hex", "unhexlify"),
    ):
        assert by_name[alias].symbol == target
        assert by_name[alias].public.name == public_name
        assert by_name[alias].public.name != by_name[target].public.name
        assert by_name[alias].arity == by_name[target].arity
        assert by_name[alias].defaults == by_name[target].defaults


def test_ssl_intrinsics_split_core_state_from_networking() -> None:
    module = gen_intrinsics
    net_cfg = 'all(feature = "stdlib_net", not(target_os = "windows"))'
    # Context objects and constants need no socket; socket operations do.
    for symbol in (
        "molt_ssl_context_new",
        "molt_ssl_create_default_context",
        "molt_ssl_cert_none",
        "molt_ssl_socket_close",
    ):
        assert module._cfg_gate_for_symbol(symbol) is None, symbol
    for symbol in (
        "molt_ssl_wrap_socket",
        "molt_ssl_socket_do_handshake",
        "molt_ssl_socket_read",
        "molt_ssl_socket_unwrap",
    ):
        assert module._cfg_gate_for_symbol(symbol) == net_cfg, symbol

    generated = (
        ROOT / "runtime/molt-runtime/src/intrinsics/generated_resolvers/ssl_resolver.rs"
    ).read_text(encoding="utf-8")
    assert f'#[cfg({net_cfg})]\n        "molt_ssl_wrap_socket" =>' in generated
    assert '"molt_ssl_context_new" =>' in generated
    assert f'#[cfg({net_cfg})]\n        "molt_ssl_context_new"' not in generated


def test_unicode_names_feature_refines_module_without_reclassifying_it() -> None:
    module = gen_intrinsics
    builtin, internal, stdlib = module._load_categories()
    for symbol in ("molt_unicodedata_name", "molt_unicodedata_lookup"):
        assert module._feature_gate_for_symbol(symbol) == "stdlib_unicode_names"
        assert module._cfg_gate_for_symbol(symbol) == 'feature = "stdlib_unicode_names"'
        assert (
            module._classify_symbol(symbol, builtin, internal, stdlib) == "unicodedata"
        )
    assert module._feature_gate_for_symbol("molt_unicodedata_category") == "stdlib_text"


def test_reported_hidden_feature_symbols_declare_their_features() -> None:
    # HF-487: these were reachable under `auto` while their prefix mapped to
    # no feature, so a micro runtime linked a stub that failed at run time.
    module = gen_intrinsics
    # compile() is a core builtin; the stubs that hid it are gone.
    assert module._feature_gate_for_symbol("molt_compile_builtin") is None
    assert module._feature_gate_for_symbol("molt_codeop_compile") is None
    assert module._feature_gate_for_symbol("molt_ast_parse") == "stdlib_ast"
    for symbol in ("molt_socketpair", "molt_socket_new", "molt_io_wait_new"):
        assert module._feature_gate_for_symbol(symbol) == "stdlib_net", symbol
    # Pure socket helpers need no networking provider.
    for symbol in ("molt_socket_htons", "molt_socket_inet_pton"):
        assert module._feature_gate_for_symbol(symbol) is None, symbol


def test_intrinsic_target_availability_is_manifest_owned() -> None:
    module = gen_intrinsics
    availability = module._RUNTIME_AVAILABILITY

    assert module._cfg_gate_for_symbol("molt_db_query_obj") is None
    assert availability.target_arch_exclusions_for_symbol("molt_sqlite3_connect") == (
        "wasm32",
    )
    assert module._cfg_gate_for_symbol("molt_sqlite3_connect") == (
        'all(feature = "sqlite", not(target_arch = "wasm32"))'
    )
    assert availability.feature_target_arch_exclusions() == (("sqlite", ("wasm32",)),)
    assert availability.feature_target_os_exclusions() == (
        ("stdlib_net", ("windows",)),
    )
    assert availability.supported_target_oses_for_symbol(
        "molt_locale_getdefaultlocale"
    ) == ("windows",)
    assert module._cfg_gate_for_symbol("molt_locale_getdefaultlocale") == (
        'target_os = "windows"'
    )
    for symbol in (
        "molt_locale_setlocale",
        "molt_locale_getencoding",
        "molt_locale_constants",
    ):
        assert module._cfg_gate_for_symbol(symbol) is None

    generated = (
        ROOT
        / "runtime/molt-runtime/src/intrinsics/generated_resolvers/sqlite_resolver.rs"
    ).read_text(encoding="utf-8")
    assert '#[cfg(all(feature = "sqlite", not(target_arch = "wasm32")))]' in generated
    locale_resolver = (
        ROOT
        / "runtime/molt-runtime/src/intrinsics/generated_resolvers/locale_resolver.rs"
    ).read_text(encoding="utf-8")
    assert (
        '#[cfg(target_os = "windows")]\n        "molt_locale_getdefaultlocale" =>'
        in locale_resolver
    )


@pytest.mark.parametrize(
    ("declaration", "expected"),
    [
        ('feature = "stdlib_math"', 'feature = "stdlib_math"'),
        (
            'feature = "sqlite", not(target_arch = "wasm32")',
            'all(feature = "sqlite", not(target_arch = "wasm32"))',
        ),
        ('target_os = "windows"', 'target_os = "windows"'),
        (
            'feature = "stdlib_net", not(target_os = "windows")',
            'all(feature = "stdlib_net", not(target_os = "windows"))',
        ),
        (
            'any(target_os = "linux", target_os = "macos")',
            'any(target_os = "linux", target_os = "macos")',
        ),
    ],
)
def test_cfg_declarations_round_trip_to_rust_predicates(
    declaration: str, expected: str
) -> None:
    (entry,) = parse_intrinsic_manifest(
        f"# cfg: {declaration}\ndef molt_probe(x: Any) -> Any: ...\n"
    )
    assert entry.cfg.declaration() == declaration
    assert entry.cfg.rust_predicate() == expected


@pytest.mark.parametrize(
    ("declaration", "message"),
    [
        ('feature = "a", feature = "b"', "more than one feature"),
        ("feature = stdlib_math", "unsupported cfg conjunct"),
        ('not(feature = "stdlib_math")', "unsupported cfg conjunct"),
        ('target_os = "linux", not(target_os = "windows")', "requires and excludes"),
        ('not(target_arch = "wasm32"), feature = "sqlite"', "not canonical"),
        ('any(target_os = "linux")', "two or more"),
        ('not(target_arch = "wasm32"), not(target_arch = "wasm32")', "repeats"),
    ],
)
def test_cfg_declarations_reject_ambiguous_or_noncanonical_spellings(
    declaration: str, message: str
) -> None:
    with pytest.raises(ValueError, match=message):
        parse_intrinsic_manifest(
            f"# cfg: {declaration}\ndef molt_probe(x: Any) -> Any: ...\n"
        )


def test_cfg_belongs_to_the_executable_not_an_alias() -> None:
    entries = {
        entry.name: entry
        for entry in parse_intrinsic_manifest(
            '# cfg: feature = "stdlib_math"\n'
            "def molt_target(x: Any) -> Any: ...\n"
            "# runtime-symbol: molt_target\n"
            "def molt_alias(x: Any) -> Any: ...\n"
        )
    }
    assert entries["molt_alias"].cfg == entries["molt_target"].cfg
    with pytest.raises(ValueError, match="canonical declaration"):
        parse_intrinsic_manifest(
            "def molt_target(x: Any) -> Any: ...\n"
            '# cfg: feature = "stdlib_math"\n'
            "# runtime-symbol: molt_target\n"
            "def molt_alias(x: Any) -> Any: ...\n"
        )


@pytest.mark.parametrize(
    ("declaration", "message"),
    [
        ('not(target_arch = "riscv64")', "unknown target_arch"),
        ('target_os = "win32"', "unknown target_os"),
    ],
)
def test_availability_rejects_unknown_targets(declaration: str, message: str) -> None:
    from tools.wasm_abi_gen.intrinsic_availability import (
        intrinsic_availability_from_entries,
    )

    entries = parse_intrinsic_manifest(
        f"# cfg: {declaration}\ndef molt_probe(x: Any) -> Any: ...\n"
    )
    with pytest.raises(TypeError, match=message):
        intrinsic_availability_from_entries(entries)


def test_declared_features_must_be_runtime_cargo_features() -> None:
    from tools.wasm_abi_gen.intrinsic_availability import (
        intrinsic_availability_from_entries,
    )

    gen_intrinsics._validate_declared_features(gen_intrinsics._RUNTIME_AVAILABILITY)
    bogus = intrinsic_availability_from_entries(
        parse_intrinsic_manifest(
            '# cfg: feature = "stdlib_imaginary"\ndef molt_probe(x: Any) -> Any: ...\n'
        )
    )
    with pytest.raises(RuntimeError, match="stdlib_imaginary"):
        gen_intrinsics._validate_declared_features(bogus)


def test_all_canonical_builtin_symbols_are_ungated() -> None:
    module = gen_intrinsics
    builtin_symbols, _internal_prefixes, _stdlib_modules = module._load_categories()

    assert builtin_symbols
    for symbol in builtin_symbols:
        assert module._cfg_gate_for_symbol(symbol) is None

    assert module._feature_gate_for_symbol("molt_hash_builtin") is None
    for symbol in (
        "molt_hash_new",
        "molt_hash_update",
        "molt_hash_copy",
        "molt_hash_digest",
    ):
        assert module._feature_gate_for_symbol(symbol) == "stdlib_crypto"


def test_runtime_feature_gates_are_generated_from_the_manifest() -> None:
    module = gen_intrinsics
    gates_path = ROOT / "src/molt/_runtime_feature_gates.py"
    gates_module = importlib.import_module(str(molt_module_name(gates_path)))
    availability = module._RUNTIME_AVAILABILITY

    assert gates_module.RUNTIME_SYMBOL_FEATURES == {
        symbol: cfg.feature
        for symbol, cfg in availability.symbol_cfgs.items()
        if cfg.feature is not None
    }
    assert gates_module.RUNTIME_FEATURES == availability.features()
    assert gates_module.RUNTIME_SYMBOL_UNSUPPORTED_TARGET_OSES["molt_socketpair"] == (
        "windows",
    )
    assert not hasattr(gates_module, "LINK_AFFECTING_FEATURES")
    assert "# @generated by tools/gen_intrinsics.py. DO NOT EDIT." in (
        gates_path.read_text(encoding="utf-8")
    )


def test_gated_core_symbols_carry_compile_time_absence_probes() -> None:
    """A build outside a declared cfg must not define the symbol (HF-487).

    Each gated core resolver names its symbols in a probe compiled only
    outside the declared cfg. There the name must resolve to the
    `declared_absent` sentinel; a surviving definition (a hand stub, or a
    definition gated more widely than declared) makes it ambiguous, so rustc
    rejects the build.
    """
    resolvers = ROOT / "runtime/molt-runtime/src/intrinsics/generated_resolvers"
    ast_resolver = (resolvers / "ast_resolver.rs").read_text(encoding="utf-8")
    assert '#[cfg(not(feature = "stdlib_ast"))]\nconst _: () = {' in ast_resolver
    assert "    let _ = molt_ast_parse;\n" in ast_resolver
    socket_resolver = (resolvers / "socket_resolver.rs").read_text(encoding="utf-8")
    assert (
        '#[cfg(not(all(feature = "stdlib_net", not(target_os = "windows"))))]'
        in socket_resolver
    )
    index = (resolvers / "mod.rs").read_text(encoding="utf-8")
    assert "mod declared_absent {" in index
    assert "allow(dead_code" not in index
    # A marker type, so a probe binds no unit value (clippy::let_unit_value).
    assert "    pub(super) struct DeclaredAbsent;\n" in index
    assert (
        '    #[cfg(not(feature = "stdlib_ast"))]\n'
        "    pub(super) const molt_ast_parse: DeclaredAbsent = DeclaredAbsent;\n"
        in index
    )
    assert "molt_compile_builtin" not in index
    assert (
        '    #[cfg(not(all(feature = "stdlib_net", not(target_os = "windows"))))]\n'
        "    pub(super) const molt_socketpair: DeclaredAbsent = DeclaredAbsent;\n"
        in index
    )
    # Leaf crates are optional dependencies: dropping the feature drops the
    # crate, so their symbols need no probe.
    assert "molt_math_sqrt" not in index


@pytest.mark.parametrize(
    ("features", "definition", "diagnostic"),
    [
        ((), "declared", None),
        (("stdlib_ast",), "declared", None),
        (("stdlib_net",), "declared", None),
        (("stdlib_ast", "stdlib_net"), "declared", None),
        ((), "leaked", "ambiguous"),
        (("stdlib_ast",), "missing", "cannot find value"),
    ],
)
def test_absence_sentinels_have_exact_cfg_and_reject_surviving_definitions(
    tmp_path, monkeypatch, features, definition, diagnostic
) -> None:
    from collections import OrderedDict
    import shutil

    from tests.process_guard_common import run_guarded_test_process
    from tools.wasm_abi_gen.intrinsic_availability import (
        intrinsic_availability_from_entries,
    )

    rustc = shutil.which("rustc")
    assert rustc is not None, "owning intrinsic-registry proof requires rustc"
    entries = parse_intrinsic_manifest(
        '# cfg: feature = "stdlib_ast"\n'
        "def molt_probe_a() -> Any: ...\n"
        '# cfg: feature = "stdlib_net"\n'
        "def molt_probe_b() -> Any: ...\n"
    )
    monkeypatch.setattr(
        gen_intrinsics,
        "_RUNTIME_AVAILABILITY",
        intrinsic_availability_from_entries(entries),
    )
    sources, _owned = gen_intrinsics._render_resolver_modules(
        OrderedDict([("fixture_probe", [entry.symbol for entry in entries])])
    )
    directory = tmp_path / "resolvers"
    directory.mkdir()
    for path, content in sources.items():
        assert path.parent == gen_intrinsics.OUT_RS_RESOLVERS_DIR
        (directory / path.name).write_text(content, encoding="utf-8")

    # Real rustc distinguishes both complementary availability and the critical
    # leaked-definition ambiguity. No wildcard dead-code allowance is present.
    source = (
        '#[path = "resolvers/mod.rs"] mod resolvers;\n'
        "pub fn lookup(name: &str) -> Option<*const ()> { resolvers::resolve_symbol(name) }\n"
        '#[cfg(feature = "stdlib_net")] pub fn molt_probe_b() {}\n'
    )
    if definition != "missing":
        if definition != "leaked":
            source += '#[cfg(feature = "stdlib_ast")]\n'
        source += "pub fn molt_probe_a() {}\n"
    unit = tmp_path / "probe.rs"
    unit.write_text(source, encoding="utf-8")
    result = run_guarded_test_process(
        [
            rustc,
            f"--edition={RUST_EDITION}",
            "--crate-type=lib",
            "--emit=metadata",
            "-Dwarnings",
            *(
                argument
                for feature in features
                for argument in ("--cfg", f'feature="{feature}"')
            ),
            str(unit),
            "-o",
            str(tmp_path / "probe.rmeta"),
        ],
        cwd=ROOT,
        capture_output=True,
        text=True,
        check=False,
    )
    if diagnostic is None:
        assert result.returncode == 0, (result.stdout, result.stderr)
    else:
        assert result.returncode != 0
        assert diagnostic in result.stderr
        assert "molt_probe_a" in result.stderr


def test_intrinsic_symbol_table_is_generated_from_manifest() -> None:
    module = gen_intrinsics
    _raw, entries = module._load_manifest()
    symbols_path = ROOT / "src/molt/_intrinsic_symbols.py"
    symbols_module = importlib.import_module(str(molt_module_name(symbols_path)))

    expected = {entry.name: (entry.symbol, entry.arity) for entry in entries}
    assert symbols_module.INTRINSIC_SIGNATURES == expected
    assert symbols_module.INTRINSIC_SIGNATURES["molt_capabilities_list"] == (
        "molt_capabilities_list",
        0,
    )
    assert symbols_module.INTRINSIC_SIGNATURES["molt_operator_length_hint"] == (
        "molt_operator_length_hint",
        2,
    )
    assert symbols_module.INTRINSIC_SIGNATURES["molt_compile_builtin"] == (
        "molt_compile_builtin",
        6,
    )
    assert (
        symbols_module.intrinsic_runtime_symbol_name("molt_ssl_context_new")
        == "molt_ssl_context_new"
    )
    assert symbols_module.intrinsic_runtime_symbol_name("not_manifested") == (
        "not_manifested"
    )
    assert "# @generated by tools/gen_intrinsics.py" in symbols_path.read_text(
        encoding="utf-8"
    )


def test_intrinsic_signature_projection_counts_slots_not_required_arguments() -> None:
    entries = parse_intrinsic_manifest(
        "def molt_zero() -> Any: ...\n"
        "# argument-binder: bind_probe\n"
        "def molt_target(\n"
        "    value: tuple[int, int],\n"
        "    limit: int = 0,\n"
        ") -> Any: ...\n"
        "# runtime-symbol: molt_target\n"
        "def molt_alias(\n"
        "    value: tuple[int, int],\n"
        "    limit: int = 0,\n"
        ") -> Any: ...\n"
    )
    namespace = {}
    exec(gen_intrinsics._render_intrinsic_symbols_py(entries), namespace)
    assert namespace["INTRINSIC_SIGNATURES"] == {
        "molt_zero": ("molt_zero", 0),
        "molt_target": ("molt_target", 2),
        "molt_alias": ("molt_target", 2),
    }
    assert namespace["INTRINSICS_WITH_ARGUMENT_BINDERS"] == {
        "molt_target",
        "molt_alias",
    }
    assert namespace["intrinsic_runtime_symbol_name"]("molt_alias") == "molt_target"
    assert namespace["intrinsic_runtime_symbol_name"]("absent") == "absent"


def test_toml_prefixes_do_not_fall_back_to_extra_prefix_modules() -> None:
    module = gen_intrinsics
    _builtin_symbols, _internal_prefixes, stdlib_modules = module._load_categories()
    toml_prefixes = [
        (prefix, module_name)
        for module_name, prefixes in stdlib_modules.items()
        for prefix in prefixes
    ]
    shadowed = [
        (extra_prefix, extra_module, toml_prefix, toml_module)
        for extra_prefix, extra_module in module._EXTRA_PREFIX_MODULES
        for toml_prefix, toml_module in toml_prefixes
        if extra_prefix.startswith(toml_prefix)
    ]
    assert shadowed == []


def test_generated_resolvers_are_split_from_manifest_table() -> None:
    """Resolver address-taking is generated into per-module Rust files."""
    generated_path = ROOT / "runtime/molt-runtime/src/intrinsics/generated.rs"
    resolver_root = ROOT / "runtime/molt-runtime/src/intrinsics/generated_resolvers"
    generated = generated_path.read_text(encoding="utf-8")
    resolver_mod = (resolver_root / "mod.rs").read_text(encoding="utf-8")
    core_resolver = (resolver_root / "core_resolver.rs").read_text(encoding="utf-8")
    ssl_resolver = (resolver_root / "ssl_resolver.rs").read_text(encoding="utf-8")

    assert (
        '#[path = "generated_resolvers/mod.rs"]\nmod generated_resolvers;' in generated
    )
    assert "pub(crate) use generated_resolvers::resolve_symbol;" in generated
    assert "IntrinsicSpec {" in generated
    assert "fn resolve_core_symbol" not in generated
    assert "mod core_resolver;" in resolver_mod
    assert "pub(crate) fn resolve_symbol" in resolver_mod
    assert "molt_capabilities_trusted" in core_resolver
    assert "molt_ssl_context_new" not in core_resolver
    assert "molt_ssl_context_new" in ssl_resolver

    html_resolver = (resolver_root / "html_resolver.rs").read_text(encoding="utf-8")
    unicodedata_resolver = (resolver_root / "unicodedata_resolver.rs").read_text(
        encoding="utf-8"
    )
    zoneinfo_resolver = (resolver_root / "zoneinfo_resolver.rs").read_text(
        encoding="utf-8"
    )
    assert '#[cfg(feature = "stdlib_text")]' in html_resolver
    assert '#[cfg(feature = "stdlib_text")]' in unicodedata_resolver
    assert '#[cfg(feature = "stdlib_zoneinfo")]' in zoneinfo_resolver


def test_stringprep_category_is_toml_owned() -> None:
    module = gen_intrinsics
    builtin_symbols, internal_prefixes, stdlib_modules = module._load_categories()

    assert stdlib_modules["stringprep"] == ["molt_stringprep_"]
    assert ("molt_stringprep_", "stringprep") not in module._EXTRA_PREFIX_MODULES
    assert "feature" not in module.LEAF_RESOLVER_REGISTRIES["stringprep"]
    assert (
        module._classify_symbol(
            "molt_stringprep_in_table",
            builtin_symbols,
            internal_prefixes,
            stdlib_modules,
        )
        == "stringprep"
    )
    assert (
        module._leaf_resolver_feature_gate("stringprep", ["molt_stringprep_in_table"])
        == "stdlib_stringprep"
    )


def test_stringprep_resolver_is_leaf_owned() -> None:
    resolver_root = ROOT / "runtime/molt-runtime/src/intrinsics/generated_resolvers"
    facade_resolver = (resolver_root / "stringprep_resolver.rs").read_text(
        encoding="utf-8"
    )
    leaf_resolver = (
        ROOT / "runtime/molt-runtime-stringprep/src/intrinsics_generated.rs"
    ).read_text(encoding="utf-8")

    assert "molt_runtime_stringprep::intrinsics_generated::resolve_symbol_with" in (
        facade_resolver
    )
    assert "runtime_fn_addr" not in facade_resolver
    assert "crate::molt_stringprep_in_table as *const ()" not in facade_resolver
    assert "pub fn resolve_symbol_with" in leaf_resolver
    assert "crate::stringprep::molt_stringprep_in_table as *const ()" in leaf_resolver
    assert "runtime_fn_addr" not in leaf_resolver
    assert "molt_runtime_stringprep::stringprep::molt_stringprep_in_table" not in (
        leaf_resolver
    )


def test_collections_categories_are_toml_owned() -> None:
    module = gen_intrinsics
    builtin_symbols, internal_prefixes, stdlib_modules = module._load_categories()

    assert stdlib_modules["collections"] == [
        "molt_namedtuple_",
        "molt_ordereddict_",
        "molt_defaultdict_",
        "molt_deque_",
    ]
    for prefix in (
        "molt_namedtuple_",
        "molt_ordereddict_",
        "molt_defaultdict_",
        "molt_deque_",
    ):
        assert all(prefix != extra[0] for extra in module._EXTRA_PREFIX_MODULES)

    assert (
        module._classify_symbol(
            "molt_deque_append",
            builtin_symbols,
            internal_prefixes,
            stdlib_modules,
        )
        == "collections"
    )
    assert (
        module._classify_symbol(
            "molt_collections_abc_runtime_types",
            builtin_symbols,
            internal_prefixes,
            stdlib_modules,
        )
        == "core"
    )


def test_collections_resolvers_are_leaf_owned() -> None:
    resolver_root = ROOT / "runtime/molt-runtime/src/intrinsics/generated_resolvers"
    facade_collections = (resolver_root / "collections_resolver.rs").read_text(
        encoding="utf-8"
    )
    leaf_root = ROOT / "runtime/molt-runtime-collections/src/intrinsics_generated"
    leaf_index = (leaf_root / "mod.rs").read_text(encoding="utf-8")
    leaf_collections = (leaf_root / "collections_resolver.rs").read_text(
        encoding="utf-8"
    )
    assert "pub mod collections_resolver;" in leaf_index

    assert (
        "molt_runtime_collections::intrinsics_generated::collections_resolver"
        "::resolve_symbol_with" in facade_collections
    )
    assert "crate::molt_deque_append as *const ()" not in facade_collections
    assert "runtime_fn_addr" not in facade_collections

    assert "crate::collections_ext::molt_deque_append as *const ()" in (
        leaf_collections
    )
    assert "molt_runtime_collections::collections_ext::molt_deque_append" not in (
        leaf_collections
    )


def test_serial_resolvers_are_leaf_owned() -> None:
    resolver_root = ROOT / "runtime/molt-runtime/src/intrinsics/generated_resolvers"
    leaf_root = ROOT / "runtime/molt-runtime-serial/src/intrinsics_generated"
    leaf_index = (leaf_root / "mod.rs").read_text(encoding="utf-8")

    cases = {
        "base64": ("stdlib_serial", "base64_mod", "molt_base64_b64encode"),
        "binascii": ("stdlib_serial", "binascii", "molt_binascii_crc32"),
        "configparser": (
            "stdlib_serial",
            "configparser",
            "molt_configparser_new",
        ),
        "csv": ("stdlib_csv", "csv", "molt_csv_reader_new"),
        "datetime": ("stdlib_serial", "datetime", "molt_datetime_is_leap"),
        "decimal": ("stdlib_decimal", "decimal", "molt_decimal_context_new"),
        "email": ("stdlib_email", "email", "molt_email_message_new"),
        "quopri": ("stdlib_email", "email", "molt_quopri_encode"),
        "struct": ("stdlib_serial", "structs", "molt_struct_pack"),
        "uu": ("stdlib_serial", "binascii", "molt_uu_codec_encode"),
        "archive": ("stdlib_archive", "zipfile", "molt_zipfile_crc32"),
    }

    for module_name, (feature, rust_module, symbol) in cases.items():
        facade = (resolver_root / f"{module_name}_resolver.rs").read_text(
            encoding="utf-8"
        )
        leaf = (leaf_root / f"{module_name}_resolver.rs").read_text(encoding="utf-8")

        assert f"pub mod {module_name}_resolver;" in leaf_index
        assert f'#[cfg(feature = "{feature}")]' in facade
        assert (
            "molt_runtime_serial::intrinsics_generated"
            f"::{module_name}_resolver::resolve_symbol_with"
        ) in facade
        assert f"crate::{symbol} as *const ()" not in facade
        assert "runtime_fn_addr" not in facade
        assert f"crate::{rust_module}::{symbol} as *const ()" in leaf
        assert f"molt_runtime_serial::{rust_module}::{symbol}" not in leaf


def test_crypto_resolver_is_leaf_owned_with_per_symbol_paths() -> None:
    resolver_root = ROOT / "runtime/molt-runtime/src/intrinsics/generated_resolvers"
    leaf_root = ROOT / "runtime/molt-runtime-crypto/src/intrinsics_generated"
    facade = (resolver_root / "crypto_resolver.rs").read_text(encoding="utf-8")
    leaf_index = (leaf_root / "mod.rs").read_text(encoding="utf-8")
    leaf = (leaf_root / "crypto_resolver.rs").read_text(encoding="utf-8")

    assert "pub mod crypto_resolver;" in leaf_index
    assert '#[cfg(feature = "stdlib_crypto")]' in facade
    assert (
        "molt_runtime_crypto::intrinsics_generated"
        "::crypto_resolver::resolve_symbol_with"
    ) in facade
    assert "crate::molt_hash_new as *const ()" not in facade
    assert "runtime_fn_addr" not in facade

    cases = {
        "hashlib": ("molt_hash_new", "molt_pbkdf2_hmac", "molt_scrypt"),
        "hmac": ("molt_hmac_new", "molt_compare_digest"),
        "secrets": ("molt_secrets_token_bytes",),
    }
    for rust_module, symbols in cases.items():
        for symbol in symbols:
            assert f"crate::{rust_module}::{symbol} as *const ()" in leaf
            assert f"molt_runtime_crypto::{rust_module}::{symbol}" not in leaf


def test_orphaned_resolvers_are_reported_not_deleted(tmp_path: Path) -> None:
    module = gen_intrinsics
    resolver_root = tmp_path / "generated_resolvers"
    resolver_root.mkdir()
    hidden_temp = resolver_root / ".ssl_resolver.rs.12345.tmp.rs"
    hidden_temp.write_text("temp", encoding="utf-8")
    stale_resolver = resolver_root / "removed_resolver.rs"
    stale_resolver.write_text("stale", encoding="utf-8")
    current = resolver_root / "core_resolver.rs"
    current.write_text("current", encoding="utf-8")

    stale = module._stale_generated_files({current: "rendered"}, (resolver_root,))

    assert stale == [stale_resolver]
    assert stale_resolver.read_text(encoding="utf-8") == "stale"
    assert hidden_temp.read_text(encoding="utf-8") == "temp"


def test_generated_outputs_fail_closed_on_orphaned_resolver(
    monkeypatch, tmp_path: Path
) -> None:
    module = gen_intrinsics
    resolver_root = tmp_path / "generated_resolvers"
    resolver_root.mkdir()
    stale_resolver = resolver_root / "removed_resolver.rs"
    stale_resolver.write_text("stale", encoding="utf-8")
    monkeypatch.setattr(module, "OUT_RS_RESOLVERS_DIR", resolver_root)

    def unreachable_rustfmt(_sources, *, label) -> None:
        raise AssertionError("orphaned outputs must fail before formatting")

    monkeypatch.setattr(module, "rustfmt_sources", unreachable_rustfmt)

    with pytest.raises(RuntimeError, match="no longer renders") as raised:
        module.generated_outputs()

    expected_path = (
        stale_resolver.resolve().relative_to(ROOT).as_posix()
        if stale_resolver.resolve().is_relative_to(ROOT)
        else str(stale_resolver)
    )
    assert expected_path in str(raised.value)
    assert stale_resolver.read_text(encoding="utf-8") == "stale"


def test_retired_outputs_fail_closed(monkeypatch, tmp_path: Path) -> None:
    module = gen_intrinsics
    retired = tmp_path / "intrinsic_symbol_overrides.rs"
    monkeypatch.setattr(module, "RETIRED_OUTPUTS", (retired,))
    assert module._stale_generated_files({}, ()) == []

    retired.write_text("// stale\n", encoding="utf-8")

    assert module._stale_generated_files({}, ()) == [retired]
    assert retired.exists()


def test_resolver_render_covers_every_owned_directory() -> None:
    module = gen_intrinsics
    _raw, entries = module._load_manifest()

    sources, owned_dirs = module._render_generated_rs(entries)

    assert module.OUT_RS in sources
    assert module.OUT_RS_RESOLVERS_DIR / "mod.rs" in sources
    assert owned_dirs[0] == module.OUT_RS_RESOLVERS_DIR
    for directory in owned_dirs:
        assert any(path.parent == directory for path in sources), directory
    assert module._stale_generated_files(sources, owned_dirs) == []


def test_release_observer_declarations_name_parameters_by_index() -> None:
    from tools.intrinsic_manifest import ReleaseObserver, ReleaseObserverKind

    entries = {
        entry.name: entry
        for entry in parse_intrinsic_manifest(
            "# release-observer: weak-reference(obj)\n"
            "def molt_register(ref: Any, obj: Any, callback: Any) -> bool: ...\n"
            "# release-observer: weak-reference\n"
            "def molt_ref_type() -> type: ...\n"
            "# release-observer: global-lifetimes\n"
            "def molt_get_objects() -> list[Any]: ...\n"
            "def molt_plain(x: Any) -> Any: ...\n"
        )
    }
    assert entries["molt_register"].release_observer == ReleaseObserver(
        ReleaseObserverKind.WEAK_REFERENCE, (1,)
    )
    assert entries["molt_ref_type"].release_observer == ReleaseObserver(
        ReleaseObserverKind.WEAK_REFERENCE
    )
    assert entries["molt_get_objects"].release_observer == ReleaseObserver(
        ReleaseObserverKind.GLOBAL_LIFETIMES
    )
    assert entries["molt_plain"].release_observer is None


@pytest.mark.parametrize(
    ("declaration", "message"),
    [
        ("# release-observer: weak-reference(missing)", "unknown parameter"),
        ("# release-observer: global-lifetimes(obj)", "names no parameters"),
        ("# release-observer: weak-reference(obj, ref)", "in order"),
        ("# release-observer: finalizer", "invalid release-observer"),
    ],
)
def test_release_observer_declarations_reject_unknown_or_unordered_parameters(
    declaration: str, message: str
) -> None:
    with pytest.raises(ValueError, match=message):
        parse_intrinsic_manifest(
            f"{declaration}\ndef molt_register(ref: Any, obj: Any) -> bool: ...\n"
        )
