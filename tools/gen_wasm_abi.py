#!/usr/bin/env python3
"""Generate WASM ABI/import registry artifacts from the canonical manifest.

Usage::

    python tools/generators.py write --only tools/gen_wasm_abi.py
    python tools/gen_wasm_abi.py --check

Use the manifest runner for writes so declared consumers, including the browser
asset graph, are synchronized. This module's ``generated_outputs()`` and
low-level ``--write`` operate on the ABI projection alone.
"""

from __future__ import annotations

from collections.abc import Mapping
import ast
import hashlib
import json
import tomllib
import os
import re
import sys
from pathlib import Path

_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)

from tools.generator_io import (  # noqa: E402
    display_path,
    generator_main,
    ruff_format_source,
    rustfmt_source,
    rustfmt_sources,
    rustfmt_version,
)

from tools.intrinsic_manifest import ReleaseObserver, ReleaseObserverKind  # noqa: E402
from tools.op_kinds.render_wire import variant as _wire_kind_variant  # noqa: E402
from tools.wasm_abi_gen.attached_entries import (  # noqa: E402
    CALL_CENSUS_NAMES_RS,
    render_attached_entries,
)
from tools.wasm_abi_gen import compiled_declaration  # noqa: E402
from tools.wasm_abi_gen.object_layout import (  # noqa: E402
    lean_header_facts,
    render_rust_activation_layout,
    render_rust_allocation_layout,
    render_rust_buffer2d_layout,
    render_python_builtin_type_tags,
    render_python_generator_control,
    render_python_object_identity,
    render_python_registry_policy,
    render_rust_builtin_type_tags,
    render_rust_type_parameter_kinds,
    render_rust_cell_storage,
    render_rust_dictionary_storage,
    render_rust_class_storage,
    render_rust_registry_records,
    render_rust_registry_policy,
    render_rust_class_layout_policy,
    render_rust_code_payload,
    render_rust_c_heap_header,
    render_rust_cpython_long,
    render_rust_cpython_refcount,
    render_rust_cached_iterator_storage,
    render_rust_frame_record,
    render_rust_frame_bindings,
    render_rust_function_payload,
    render_rust_gc_layout,
    render_rust_header,
    render_rust_iterator_storage,
    render_rust_inline_byte_storage,
    render_rust_method_site_storage,
    render_rust_namespace_storage,
    render_rust_class_shaped_storage,
    render_rust_complex_storage,
    render_rust_marshal_wire,
    render_rust_memoryview_storage,
    render_rust_type_expression_storage,
    render_rust_context_trie_storage,
    render_rust_context_payload_storage,
    render_rust_native_descriptor_storage,
    render_rust_object_identity,
    render_rust_sequence_storage,
    render_rust_spliced_home_key_space,
    render_rust_tee_storage,
    render_rust_thread_record,
    render_rust_traceback_payload,
    render_rust_wrapper_storage,
)
from tools.wasm_abi_gen.value_boxing import (  # noqa: E402
    BoxedWord,
    render_js_boxing,
    render_lean_boxing,
    render_rust_boxing,
    render_rust_inline_int,
)
from tools.wasm_abi_gen.execution_context import (  # noqa: E402
    render_rust_context_abi,
    render_context_storage,
    render_python_context_abi,
    render_physical_symbol_macro,
    context_json,
    runtime_execution_specs,
)
from tools.wasm_abi_gen import render_python as _render_python  # noqa: E402
from tools.wasm_abi_gen import runtime_callables as _runtime_callables  # noqa: E402
from tools.wasm_abi_gen.manifest import (  # noqa: E402
    RUNTIME_IMPORT_ALLOCATION_FAILURE,
    RUNTIME_IMPORT_EFFECTS,
    RUNTIME_RETURN_CONTRACTS,
    WasmAbiManifestError,
    generator_cpython_abi_link_import_kinds,
    generator_cpython_abi_link_import_names,
    generator_input_files,
    generator_runtime_export_signature_rows,
    load_manifest,
    runtime_fn_specs,
    runtime_boxed_op_specs,
    runtime_export_name,
    wasi_errno_table,
    synthetic_errno_table,
    resolver_error_table,
    wasm_socket_constant_table,
)
from tools.wasm_abi_gen.paths import (  # noqa: E402
    BUILTIN_CALLABLES,
    OUT_ALLOWED_IMPORTS,
    OUT_JS_ABI,
    OUT_JS_EXECUTION_ABI,
    OUT_JS_WASI_ERRNO,
    OUT_PY,
    OUT_PYTHON_BUILTIN_CALLABLES_RS,
    OUT_RUNTIME_CALLABLES_RS,
    OUT_RUNTIME_CALLABLE_ABI_RS,
    OUT_RUNTIME_CALLABLE_KEYS_RS,
    OUT_RUNTIME_FN_RS,
    OUT_CLASS_SIGNATURES_RS,
    OUT_SYNTHETIC_ERRNO_RS,
    OUT_NATIVE_ERROR_NAMES_RS,
    OUT_JS_SYNTHETIC_ERRNO,
    OUT_WASM_SOCKET_ABI_RS,
    OUT_JS_SOCKET_ABI,
    OUT_WASM_FACTS_EXECUTION_MANIFEST_RS,
    REMOVED_GENERATED_FILES,
    ROOT,
    WASM_ABI_GEN_CACHE,
)


GENERATOR_CACHE_VERSION = "wasm-abi-render-v12"
OUT_DECLARATION_PY = ROOT / "src/molt/_compiled_declaration_generated.py"
OUT_DECLARATION_RS = (
    ROOT
    / "runtime/molt-runtime/src/builtins/functions/function_abi/declaration_wire_generated.rs"
)
OUT_COMPILER_DECLARATION_RS = (
    ROOT / "runtime/molt-ir/src/compiled_declaration_generated.rs"
)
OUT_OBJECT_LAYOUT_RS = ROOT / "runtime/molt-codegen-abi/src/object_layout_generated.rs"
OUT_INLINE_INT_RS = ROOT / "runtime/molt-codegen-abi/src/inline_int_generated.rs"
OUT_BOXING_LEAN = ROOT / "formal/lean/MoltTIR/Runtime/NanBoxFacts.lean"
OUT_SYS_STDLIB = ROOT / "src/molt/stdlib/sys.py"


def _attached_entry_output_paths() -> tuple[Path, ...]:
    from tools.wasm_abi_gen.attached_entries import typed_bodies

    paths = set()
    for path, _text, _function in typed_bodies(ROOT):
        crate = next(
            parent for parent in path.parents if (parent / "Cargo.toml").is_file()
        )
        paths.add(
            crate / "src/attached_exports_generated" / path.relative_to(crate / "src")
        )
    return tuple(sorted(paths))


# Every path this generator renders; the render cache holds exactly these.
OUTPUT_PATHS: tuple[Path, ...] = (
    OUT_OBJECT_LAYOUT_RS,
    OUT_SYS_STDLIB,
    OUT_INLINE_INT_RS,
    OUT_BOXING_LEAN,
    ROOT / "runtime/molt-codegen-abi/src/attached_context_generated.rs",
    *_attached_entry_output_paths(),
    ROOT / CALL_CENSUS_NAMES_RS,
    OUT_RUNTIME_CALLABLES_RS,
    OUT_RUNTIME_CALLABLE_ABI_RS,
    OUT_RUNTIME_CALLABLE_KEYS_RS,
    OUT_RUNTIME_FN_RS,
    OUT_PYTHON_BUILTIN_CALLABLES_RS,
    OUT_CLASS_SIGNATURES_RS,
    OUT_WASM_FACTS_EXECUTION_MANIFEST_RS,
    OUT_PY,
    OUT_JS_ABI,
    OUT_JS_EXECUTION_ABI,
    OUT_JS_WASI_ERRNO,
    OUT_SYNTHETIC_ERRNO_RS,
    OUT_NATIVE_ERROR_NAMES_RS,
    OUT_JS_SYNTHETIC_ERRNO,
    OUT_WASM_SOCKET_ABI_RS,
    OUT_JS_SOCKET_ABI,
    OUT_ALLOWED_IMPORTS,
    OUT_DECLARATION_PY,
    OUT_DECLARATION_RS,
    OUT_COMPILER_DECLARATION_RS,
)


def _header(comment: str) -> str:
    return (
        f"{comment} @generated by tools/gen_wasm_abi.py from\n"
        f"{comment} runtime/runtime_abi.toml\n"
        f"{comment} runtime/molt-runtime/src/intrinsics/manifest.pyi\n"
        f"{comment} DO NOT EDIT BY HAND.\n\n"
    )


def _runtime_callables_header(comment: str) -> str:
    return (
        f"{comment} @generated by tools/gen_wasm_abi.py from\n"
        f"{comment} runtime/runtime_abi.toml\n"
        f"{comment} runtime/molt-runtime/src/intrinsics/manifest.pyi\n"
        f"{comment} src/molt/builtin_callables.py\n"
        f"{comment} DO NOT EDIT BY HAND.\n\n"
    )


def _cache_input_files() -> tuple[Path, ...]:
    generator_pkg = Path(__file__).resolve().parent / "wasm_abi_gen"
    op_kinds_pkg = Path(__file__).resolve().parent / "op_kinds"
    files = {
        Path(__file__).resolve(),
        BUILTIN_CALLABLES.resolve(),
        ROOT / "tools/gen_runtime_names.py",
        ROOT / "runtime/molt-ir/src/tir/runtime_names.toml",
        ROOT / "include/molt/molt.h",
        *(path.resolve() for path in generator_pkg.glob("*.py")),
        *(path.resolve() for path in op_kinds_pkg.glob("*.py")),
        *(path.resolve() for path in generator_input_files()),
    }
    return tuple(sorted(files, key=lambda path: _cache_relative_path(path)))


def _cache_relative_path(path: Path) -> str:
    try:
        return path.relative_to(ROOT).as_posix()
    except ValueError:
        return str(path)


def _stdlib_wire_source_parts(path: Path, label: str) -> tuple[str, str]:
    begin = f"# BEGIN GENERATED {label}\n"
    end = f"# END GENERATED {label}\n"
    source = path.read_text(encoding="utf-8")
    if (
        source.count(begin) != 1
        or source.count(end) != 1
        or source.index(begin) >= source.index(end)
    ):
        raise WasmAbiManifestError(f"invalid generated {label} block in {path.name}")
    return source.split(begin, 1)[0] + begin, end + source.split(end, 1)[1]


def _render_cache_key(rustfmt_version: str) -> str:
    digest = hashlib.sha256()
    digest.update(f"{GENERATOR_CACHE_VERSION}\n".encode())
    digest.update(f"python={sys.version}\n".encode())
    digest.update(f"rustfmt={rustfmt_version}\n".encode())
    for path in _cache_input_files():
        rel = _cache_relative_path(path)
        digest.update(f"path={rel}\n".encode())
        data = path.read_bytes()
        digest.update(f"len={len(data)}\n".encode())
        digest.update(data)
        digest.update(b"\n")
    for path, label in ((OUT_SYS_STDLIB, "STRUCT SEQUENCE ABI"),):
        for part in _stdlib_wire_source_parts(path, label):
            digest.update(
                f"source={_cache_relative_path(path)} len={len(part)}\n".encode()
            )
            digest.update(part.encode())
    for name, params, result in generator_runtime_export_signature_rows():
        digest.update(
            json.dumps(
                {
                    "runtime_export": name,
                    "params": list(params),
                    "result": result,
                },
                sort_keys=True,
                separators=(",", ":"),
            ).encode()
        )
        digest.update(b"\n")
    from tools.wasm_abi_gen.attached_entries import typed_bodies, exported_macro_symbols

    for path, _text, function in typed_bodies(ROOT):
        digest.update(
            json.dumps(
                (
                    str(path.relative_to(ROOT)),
                    function.name,
                    function.params,
                    function.result,
                    function.unsafe,
                    function.attrs,
                ),
                separators=(",", ":"),
            ).encode()
        )
        digest.update(b"\n")
    digest.update(json.dumps(sorted(exported_macro_symbols(ROOT))).encode())
    for name, symbol_kind in generator_cpython_abi_link_import_kinds():
        digest.update(
            json.dumps(
                {
                    "cpython_abi_link_import": name,
                    "symbol_kind": symbol_kind,
                },
                sort_keys=True,
                separators=(",", ":"),
            ).encode()
        )
        digest.update(b"\n")
    return digest.hexdigest()


def _cache_path(cache_key: str) -> Path:
    return WASM_ABI_GEN_CACHE / f"{cache_key}.json"


def _validate_cached_outputs(raw: object, cache_key: str) -> dict[Path, str] | None:
    if not isinstance(raw, dict):
        return None
    if raw.get("version") != GENERATOR_CACHE_VERSION or raw.get("key") != cache_key:
        return None
    outputs = raw.get("outputs")
    if not isinstance(outputs, dict):
        return None
    expected = {_cache_relative_path(path): path for path in OUTPUT_PATHS}
    if set(outputs) != set(expected):
        return None
    if not all(isinstance(text, str) for text in outputs.values()):
        return None
    return {path: outputs[name] for name, path in expected.items()}


def _load_render_cache(cache_key: str) -> dict[Path, str] | None:
    path = _cache_path(cache_key)
    try:
        raw = json.loads(path.read_text(encoding="utf-8"))
    except (FileNotFoundError, json.JSONDecodeError, OSError):
        return None
    return _validate_cached_outputs(raw, cache_key)


def _store_render_cache(cache_key: str, outputs: Mapping[Path, str]) -> None:
    WASM_ABI_GEN_CACHE.mkdir(parents=True, exist_ok=True)
    path = _cache_path(cache_key)
    tmp_path = path.with_name(f".{path.name}.{os.getpid()}.tmp")
    payload = {
        "version": GENERATOR_CACHE_VERSION,
        "key": cache_key,
        "outputs": {
            _cache_relative_path(output): text for output, text in outputs.items()
        },
    }
    tmp_path.write_text(json.dumps(payload, sort_keys=True), encoding="utf-8")
    tmp_path.replace(path)


def _py_tuple(vals: list[str]) -> str:
    if not vals:
        return "()"
    if len(vals) == 1:
        return f'("{vals[0]}",)'
    return "(" + ", ".join(f'"{val}"' for val in vals) + ")"


def _py_string(value: str) -> str:
    return repr(value)


def _rust_string(value: str) -> str:
    return '"' + value.replace("\\", "\\\\").replace('"', '\\"') + '"'


def _rust_op_kind(kind: str) -> str:
    """Reference the closed wire vocabulary using its canonical variant authority."""
    return f"molt_ir::OpKind::{_wire_kind_variant(kind)}"


def _runtime_export_name(entry: dict) -> str:
    export_name = runtime_export_name(entry)
    if export_name is None:
        raise WasmAbiManifestError("runtime import entry must have a valid name")
    return export_name


def _split_runtime_external_export_name(name: str) -> str:
    return name if name.startswith("molt_") else f"molt_{name}"


def _render_rs_execution_manifest(data: dict) -> str:
    names = ", ".join(
        _rust_string(name)
        for name in data["deployment_manifest"]["launch_environment_required_names"]
    )
    return "".join(
        [
            _header("//"),
            "pub const WASM_EXECUTION_MANIFEST_VERSION: u32 = ",
            f"{data['deployment_manifest']['version']};\n",
            "pub const WASM_EXECUTION_MANIFEST_REQUIRED_ENVIRONMENT: &[&str] = ",
            f"&[{names}];\n",
        ]
    )


_RUNTIME_BOXED_RETURNS = {
    "owned_object": "OwnedValue",
    "borrowed_object": "BorrowedValue",
    "poll_result": "PollValue",
    "void": "Void",
}


def _callable_facts(
    callables: dict, keys: dict[str, int], polls: set[str], spec: dict
) -> str:
    symbol = spec["runtime_name"]
    callable = callables.get(symbol)
    if callable is None and symbol not in polls:
        return "None"
    if callable is not None and callable["arity"] != spec["params"]:
        raise ValueError(
            f"runtime callable {symbol} arity {callable['arity']} "
            f"differs from its RuntimeFn arity {spec['params']}"
        )
    if callable is None:
        trampoline = "None"
    else:
        variant = (
            "CallFrame" if callable["trampoline_abi"] == "call_frame" else "UnpackArgs"
        )
        trampoline = f"Some(RuntimeCallableTrampolineAbi::{variant})"
    return (
        f"Some(RuntimeCallableFacts {{ key: 0x{keys[symbol]:016X}, "
        f"trampoline: {trampoline} }})"
    )


def render_runtime_fn_rs(data: dict) -> str:
    specs = runtime_fn_specs(data)
    lines = [
        _header("//"),
        "//! Closed identities of the runtime entries compiled code calls.\n",
        "//! Every backend names a runtime entry by `RuntimeFn`, never by spelling its\n",
        "//! symbol. Each identity has one machine signature (`RuntimeMachineType`\n",
        "//! per parameter and result), one linker symbol, one execution context and\n",
        "//! one return contract; backends derive declarations from them and state none.\n",
        "//! Machine i64 signatures alone never authorize object semantics: only the\n",
        "//! `Boxed` form promises Python-value operands and results.\n\n",
        "use crate::runtime_callable_abi_generated::{\n",
        "    RuntimeCallableTrampolineAbi, RuntimeExecutionContext,\n",
        "};\n\n",
        "/// The machine class of one runtime parameter or result. `Word` is 64 bits on\n",
        "/// every target; `Address` is pointer width (wasm32 `i32`, the native pointer).\n",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n",
        "pub enum RuntimeMachineType { Word, Address, I32, F64 }\n\n",
        "/// What a runtime entry's result word means, from the manifest's one return authority.\n",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n",
        "pub enum RuntimeReturnContract {\n",
        *(f"    {variant},\n" for variant in RUNTIME_RETURN_CONTRACTS.values()),
        "}\n\n",
        "/// How a boxed call's result word is bound.\n",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n",
        "pub enum RuntimeBoxedReturn { OwnedValue, BorrowedValue, PollValue, Void }\n\n",
        "/// Who may call a runtime entry.\n",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n",
        "pub enum RuntimeCallForm {\n",
        "    /// A generic call target whose operands and result are Python values.\n",
        "    Boxed(RuntimeBoxedReturn),\n",
        "    /// A generic call target whose raw result is bound as-is, never released.\n",
        "    RawCall,\n",
        "    /// A machine helper that only a backend's own lowering calls.\n",
        "    Helper,\n",
        "}\n\n",
        "/// What a runtime entry may do, from the manifest's `effects` key.\n",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n",
        "pub enum RuntimeEffects {\n",
        "    /// May raise, call Python and write anything: the floor of every entry.\n",
        "    Impure,\n",
        "    /// May raise and write runtime state; never calls Python code; always returns.\n",
        "    MayRaise,\n",
        "    /// Cannot raise or call Python and writes nothing; its answer may change between calls.\n",
        "    NothrowRead,\n",
        "    /// Cannot raise or call Python; writes runtime state.\n",
        "    NothrowWrite,\n",
        "}\n\n",
        "/// How a runtime entry can make an object's release observable (design 79,\n",
        '/// "Facts this design needs", 1), from the manifest\'s `release-observer`.\n',
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n",
        "pub enum RuntimeReleaseObserver {\n",
        "    /// Weakly references the listed operands; none listed: its result\n",
        "    /// weakly references any object it is later given.\n",
        "    WeakReference(&'static [u8]),\n",
        "    /// Observes object lifetimes program-wide.\n",
        "    GlobalLifetimes,\n",
        "}\n\n",
        "/// A runtime callable's typed identity and its trampoline ABI (HF-881).\n",
        "/// `key` is the callable's `molt_codegen_abi::RuntimeCallable` key; a\n",
        "/// runtime poll has no trampoline.\n",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n",
        "pub struct RuntimeCallableFacts {\n",
        "    pub key: u64,\n",
        "    pub trampoline: Option<RuntimeCallableTrampolineAbi>,\n",
        "}\n\n",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n",
        "pub struct RuntimeFnAbi {\n",
        "    /// The logical export name: TIR serialization and diagnostics only.\n",
        "    pub symbol: &'static str,\n",
        "    /// The object-file symbol; the only producer of a runtime entry's link name.\n",
        "    pub linker_symbol: &'static str,\n",
        "    pub context: RuntimeExecutionContext,\n",
        "    pub params: u8,\n",
        "    pub param_types: &'static [RuntimeMachineType],\n",
        "    pub result_type: Option<RuntimeMachineType>,\n",
        "    /// The entry's runtime callable identity, when it is published as a\n",
        "    /// Python callable or is a runtime poll.\n",
        "    pub callable: Option<RuntimeCallableFacts>,\n",
        "    pub result: RuntimeReturnContract,\n",
        "    pub form: RuntimeCallForm,\n",
        "    pub effects: RuntimeEffects,\n",
        "    pub release_observer: Option<RuntimeReleaseObserver>,\n",
        "    /// What an allocation failure inside the entry does.\n",
        "    pub allocation_failure: crate::tir::op_kinds_generated::AllocationFailure,\n",
        "}\n\n",
        "/// A boxed call: a `RuntimeFn` whose form is `Boxed`, with its result binding.\n",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n",
        "pub struct RuntimeBoxedAbi {\n",
        "    pub function: RuntimeFn,\n",
        "    pub result: RuntimeBoxedReturn,\n",
        "}\n\n",
        "impl RuntimeBoxedAbi {\n",
        "    pub const fn symbol(self) -> &'static str { self.function.symbol() }\n",
        "    pub const fn arity(self) -> usize { self.function.params() }\n",
        "}\n\n",
        "/// Closed identities from the runtime-function ABI authority, in symbol order.\n",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]\n",
        "#[repr(u16)]\npub enum RuntimeFn {\n",
    ]
    # Implicit discriminants follow declaration order, which is the table's
    # symbol order: adding one entry adds lines instead of renumbering every
    # later variant (2,788 ids; 2026-11-09).
    variants = [
        _wire_kind_variant(spec["runtime_name"].removeprefix("molt_")) for spec in specs
    ]
    success_integers = [
        f"Self::{variant}"
        for variant, spec in zip(variants, specs, strict=True)
        if spec.get("python_success_type") == "int"
    ]
    threading_entries = [
        f"Self::{variant}"
        for variant, spec in zip(variants, specs, strict=True)
        if spec["runtime_name"].startswith("molt_thread")
    ]
    if len(set(variants)) != len(variants):
        raise ValueError("RuntimeFn variant spellings collide")
    lines.extend(f"    {variant},\n" for variant in variants)
    lines.extend(
        [
            "}\n\n",
            "impl RuntimeFn {\n",
            "    pub const ALL: &'static [Self] = &[\n",
            *(f"        Self::{variant},\n" for variant in variants),
            "    ];\n\n",
            "    /// The number of identities: the length of a dense side table.\n",
            f"    pub const COUNT: usize = {len(variants)};\n\n",
            "    pub const fn abi(self) -> &'static RuntimeFnAbi { &RUNTIME_FN_ABIS[self as usize] }\n",
            "    /// The dense index of this identity in `0..COUNT`.\n",
            "    pub const fn index(self) -> usize { self as usize }\n",
            "    pub const fn symbol(self) -> &'static str { self.abi().symbol }\n",
            "    /// The object-file symbol a declaration of this entry uses.\n",
            "    pub const fn linker_symbol(self) -> &'static str { self.abi().linker_symbol }\n",
            "    /// Whether a call passes the caller's execution context first.\n",
            "    pub const fn context(self) -> RuntimeExecutionContext { self.abi().context }\n",
            "    /// Logical parameters, excluding the execution context.\n",
            "    pub const fn params(self) -> usize { self.abi().params as usize }\n",
            "    pub const fn param_types(self) -> &'static [RuntimeMachineType] { self.abi().param_types }\n",
            "    pub const fn result_type(self) -> Option<RuntimeMachineType> { self.abi().result_type }\n",
            "    pub const fn result(self) -> RuntimeReturnContract { self.abi().result }\n",
            "    /// Whether successful return guarantees an exact, arbitrary-precision Python integer.\n",
            "    /// An exceptional return can carry a different boxed sentinel.\n",
            "    pub const fn returns_exact_int_on_success(self) -> bool {\n",
            (
                f"        matches!(self, {' | '.join(success_integers)})\n"
                if success_integers
                else "        false\n"
            ),
            "    }\n",
            "    /// A primitive of the runtime's threading facility.\n",
            "    pub const fn is_thread_entry(self) -> bool {\n",
            (
                f"        matches!(self, {' | '.join(threading_entries)})\n"
                if threading_entries
                else "        false\n"
            ),
            "    }\n",
            "    /// The entry's runtime callable identity and trampoline ABI; a\n",
            "    /// callable's arity is `params()`.\n",
            "    pub const fn callable(self) -> Option<RuntimeCallableFacts> {\n",
            "        self.abi().callable\n",
            "    }\n",
            "    /// A runtime poll's key, the identity a task stores (HF-881).\n",
            "    pub const fn poll_key(self) -> Option<u64> {\n",
            "        match (self.abi().result, self.abi().callable) {\n",
            "            (RuntimeReturnContract::PollResult, Some(callable)) => Some(callable.key),\n",
            "            _ => None,\n",
            "        }\n",
            "    }\n",
            "    /// Whether the entry returns one 64-bit word.\n",
            "    pub const fn returns_word(self) -> bool {\n",
            "        matches!(self.abi().result_type, Some(RuntimeMachineType::Word))\n",
            "    }\n",
            "    /// Every parameter and the result (if any) is a `Word`: the entries late\n",
            "    /// TIR may call through `CallRuntime`.\n",
            "    pub const fn is_word_signature(self) -> bool {\n",
            "        let params = self.abi().param_types;\n",
            "        let mut index = 0;\n",
            "        while index < params.len() {\n",
            "            if !matches!(params[index], RuntimeMachineType::Word) {\n",
            "                return false;\n",
            "            }\n",
            "            index += 1;\n",
            "        }\n",
            "        matches!(self.abi().result_type, None | Some(RuntimeMachineType::Word))\n",
            "    }\n",
            "    pub const fn form(self) -> RuntimeCallForm { self.abi().form }\n",
            "    pub const fn effects(self) -> RuntimeEffects { self.abi().effects }\n",
            "    pub const fn release_observer(self) -> Option<RuntimeReleaseObserver> {\n",
            "        self.abi().release_observer\n",
            "    }\n",
            "    /// What an allocation failure inside the entry does: `Fixed` ends\n",
            "    /// the process, `Sized` raises MemoryError.\n",
            "    pub const fn allocation_failure(\n",
            "        self,\n",
            "    ) -> crate::tir::op_kinds_generated::AllocationFailure {\n",
            "        self.abi().allocation_failure\n",
            "    }\n",
            "    pub const fn boxed_abi(self) -> Option<RuntimeBoxedAbi> {\n",
            "        match self.abi().form {\n",
            "            RuntimeCallForm::Boxed(result) => Some(RuntimeBoxedAbi { function: self, result }),\n",
            "            RuntimeCallForm::RawCall | RuntimeCallForm::Helper => None,\n",
            "        }\n",
            "    }\n",
            "    pub fn from_symbol(symbol: &str) -> Option<Self> {\n",
            "        RUNTIME_FN_ABIS\n",
            "            .binary_search_by_key(&symbol, |abi| abi.symbol)\n",
            "            .ok()\n",
            "            .map(|index| Self::ALL[index])\n",
            "    }\n",
            "\n    /// The entry whose callable has this `RuntimeCallable::key`.\n",
            "    pub fn from_callable_key(key: u64) -> Option<Self> {\n",
            "        RUNTIME_FN_ABIS\n",
            "            .iter()\n",
            "            .position(|abi| abi.callable.is_some_and(|facts| facts.key == key))\n",
            "            .map(|index| Self::ALL[index])\n",
            "    }\n",
            "\n    /// Admit a physical name supplied by the object linker.\n",
            "    pub fn from_linker_symbol(symbol: &str) -> Option<Self> {\n",
            "        let logical = symbol.strip_suffix(crate::runtime_callable_abi_generated::ATTACHED_EXECUTION_CONTEXT_ABI_SUFFIX).unwrap_or(symbol);\n",
            "        let entry = Self::from_symbol(logical)?;\n",
            "        (entry.linker_symbol() == symbol).then_some(entry)\n",
            "    }\n",
            "}\n\n",
            "/// Serialized by symbol, the identity the runtime exports, so a cached\n",
            "/// TIR function stays valid while table order changes.\n",
            "impl serde::Serialize for RuntimeFn {\n",
            "    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {\n",
            "        serializer.serialize_str(self.symbol())\n",
            "    }\n",
            "}\n\n",
            "impl<'de> serde::Deserialize<'de> for RuntimeFn {\n",
            "    fn deserialize<D: serde::Deserializer<'de>>(decoder: D) -> Result<Self, D::Error> {\n",
            "        let symbol = <std::borrow::Cow<'de, str> as serde::Deserialize>::deserialize(decoder)?;\n",
            "        Self::from_symbol(&symbol).ok_or_else(|| {\n",
            '            serde::de::Error::custom(format_args!("unknown runtime entry `{symbol}`"))\n',
            "        })\n",
            "    }\n",
            "}\n\n",
            "pub const RUNTIME_FN_ABIS: &[RuntimeFnAbi] = &[\n",
        ]
    )
    execution = {row["symbol"]: row for row in runtime_execution_specs(data)}
    callables = {spec["runtime_name"]: spec for spec in data["runtime_callable_abi"]}
    catalog = _runtime_callable_catalog(data)
    keys = {row.name: row.key for row in catalog}
    polls = {row.name for row in catalog if row.poll}
    machine = {"i64": "Word", "ptr": "Address", "i32": "I32", "f64": "F64"}
    letters = {"i64": "W", "ptr": "A", "i32": "I", "f64": "F"}
    signatures: dict[tuple[str, ...], str] = {}
    for spec in specs:
        key = tuple(spec["machine_params"])
        signatures.setdefault(
            key, "PARAMS_" + ("".join(letters[value] for value in key) or "NONE")
        )
    signature_lines = [
        f"const {name}: &[RuntimeMachineType] = &["
        + ", ".join(f"RuntimeMachineType::{machine[value]}" for value in key)
        + "];\n"
        for key, name in sorted(signatures.items(), key=lambda item: item[1])
    ]
    abi_start = len(lines)
    for spec in specs:
        result = RUNTIME_RETURN_CONTRACTS[spec["result"]]
        if spec["form"] == "boxed":
            form = f"RuntimeCallForm::Boxed(RuntimeBoxedReturn::{_RUNTIME_BOXED_RETURNS[spec['result']]})"
        elif spec["form"] == "raw_call":
            form = "RuntimeCallForm::RawCall"
        else:
            form = "RuntimeCallForm::Helper"
        row = execution.get(spec["runtime_name"])
        if row is None:
            raise ValueError(f"RuntimeFn {spec['runtime_name']} has no execution ABI")
        result_type = (
            "None"
            if spec["machine_result"] is None
            else f"Some(RuntimeMachineType::{machine[spec['machine_result']]})"
        )
        lines.append(
            "    RuntimeFnAbi { "
            f'symbol: "{spec["runtime_name"]}", '
            f'linker_symbol: "{row["physical_symbol"]}", '
            f"context: RuntimeExecutionContext::{row['context']}, "
            f"params: {spec['params']}, "
            f"param_types: {signatures[tuple(spec['machine_params'])]}, "
            f"result_type: {result_type}, "
            f"callable: {_callable_facts(callables, keys, polls, spec)}, "
            f"result: RuntimeReturnContract::{result}, form: {form}, "
            f"effects: RuntimeEffects::{RUNTIME_IMPORT_EFFECTS.get(spec['effects'], 'Impure')}, "
            f"release_observer: {_release_observer_literal(spec['release_observer'])}, "
            "allocation_failure: crate::tir::op_kinds_generated::AllocationFailure::"
            f"{RUNTIME_IMPORT_ALLOCATION_FAILURE[spec['allocation_failure']]}"
            " },\n"
        )
    lines.append("];\n\n")
    lines.extend(signature_lines)
    # Hash the generated rows and parameter types before host formatting.
    digest = hashlib.sha256("".join(lines[abi_start:]).encode()).hexdigest()
    lines.append(f'pub const RUNTIME_FN_ABI_SHA256: &str = "{digest}";\n')
    lines.extend(
        [
            "\n/// The boxed call `symbol` with exactly `arity` operands.\n",
            "pub fn runtime_boxed_abi(symbol: &str, arity: usize) -> Option<RuntimeBoxedAbi> {\n",
            "    let abi = RuntimeFn::from_symbol(symbol)?.boxed_abi()?;\n",
            "    (abi.arity() == arity).then_some(abi)\n",
            "}\n\n",
            "/// The raw direct call `symbol` with exactly `arity` operands.\n",
            "pub fn runtime_raw_abi(symbol: &str, arity: usize) -> Option<RuntimeFn> {\n",
            "    let function = RuntimeFn::from_symbol(symbol)?;\n",
            "    (function.form() == RuntimeCallForm::RawCall && function.params() == arity)\n",
            "        .then_some(function)\n",
            "}\n",
        ]
    )
    # The first operand of these helpers is a program coordinate. A
    # machine word here never grants the Python positional-call contract.
    lines.extend(
        [
            "/// The code-slot operand preceding a helper's borrowed objects.\n",
            "pub const fn code_slot_prefix(kind: molt_ir::OpKind) -> Option<crate::code_slots::CodeSlotPrefix> {\n",
            "    match kind {\n",
        ]
    )
    prefix_width = 0
    by_name = {row["runtime_name"]: row for row in specs}
    for entry in data["runtime_import"]:
        if "code_slot_prefix" not in entry:
            continue
        role = entry["code_slot_prefix"]
        symbol = _runtime_export_name(entry)
        spec = by_name[symbol]
        if (
            role not in {"slot", "count"}
            or spec["form"] != "helper"
            or spec["result"] != "owned_object"
            or execution[symbol]["context"] != "Attached"
            or not spec["params"]
            or spec["machine_params"] != ["i64"] * spec["params"]
            or (role == "count" and spec["params"] != 1)
        ):
            raise ValueError(f"{symbol}: incompatible code-slot helper")
        prefix_width = max(prefix_width, spec["params"])
        lines.append(
            f"        {_rust_op_kind(entry['name'])} => Some(crate::code_slots::CodeSlotPrefix::{role.title()}),\n"
        )
    lines.extend(["        _ => None,\n", "    }\n", "}\n\n"])
    lines.append(f"pub const CODE_SLOT_MAX_WORDS: usize = {prefix_width};\n\n")
    # A fixed sequence takes a borrowed range, not positional objects.
    # Carry preserved and first-class constructors on the same import.
    constructors: dict[str, str] = {}
    for entry in data["runtime_import"]:
        if "fixed_sequence_kinds" not in entry:
            continue
        symbol = _runtime_export_name(entry)
        spec = by_name[symbol]
        kinds = entry["fixed_sequence_kinds"]
        if (
            not isinstance(kinds, list)
            or not kinds
            or spec["machine_params"] != ["i64", "i64"]
            or spec["form"] != "helper"
            or spec["result"] != "owned_object"
            or execution[symbol]["context"] != "Attached"
        ):
            raise ValueError(f"{symbol}: invalid borrowed sequence ABI")
        for kind in kinds:
            if kind in constructors:
                raise ValueError(f"ambiguous sequence constructor for {kind}")
            constructors[kind] = _wire_kind_variant(symbol.removeprefix("molt_"))
    lines.extend(
        [
            "/// Fixed sequence constructors take a borrowed word range.\n",
            "pub const fn fixed_sequence_constructor(kind: molt_ir::OpKind) -> Option<RuntimeFn> {\n",
            "    match kind {\n",
            *(
                f"        {_rust_op_kind(kind)} => Some(RuntimeFn::{target}),\n"
                for kind, target in sorted(constructors.items())
            ),
            "        _ => None,\n    }\n}\n",
        ]
    )
    shared = runtime_boxed_op_specs(data)
    boxed = {spec["runtime_name"] for spec in specs if spec["form"] == "boxed"}
    lines.append(
        "\n/// Explicitly admitted positional op calls; every target consumes this mapping.\n"
    )
    lines.append("pub const RUNTIME_BOXED_OP_KINDS: &[molt_ir::OpKind] = &[\n")
    for entry in shared:
        lines.append(f"    {_rust_op_kind(entry['kind'])},\n")
    lines.extend(
        [
            "];\n\n",
            "pub const fn runtime_boxed_op_abi(kind: molt_ir::OpKind) -> Option<RuntimeBoxedAbi> {\n",
            "    match kind {\n",
        ]
    )
    for entry in shared:
        if entry["runtime_name"] not in boxed:
            raise ValueError(f"{entry['runtime_name']} has no boxed runtime ABI")
        variant = _wire_kind_variant(entry["runtime_name"].removeprefix("molt_"))
        lines.append(
            f"        {_rust_op_kind(entry['kind'])} => RuntimeFn::{variant}.boxed_abi(),\n"
        )
    lines.extend(["        _ => None,\n", "    }\n", "}\n"])
    imports = {entry["name"]: entry for entry in data["import"]}
    entries = {spec["runtime_name"] for spec in specs}
    lines.extend(
        [
            "\n/// The runtime entry that implements a numeric op on boxed operands: the\n",
            "/// slow path that backends and the late lowering stage of TIR call. Its one\n",
            "/// source is the manifest's numeric_runtime_selector rows.\n",
            "pub const fn numeric_runtime_fn(kind: molt_ir::OpKind) -> Option<RuntimeFn> {\n",
            "    match kind {\n",
        ]
    )
    for entry in data.get("numeric_runtime_selector", []):
        symbol = _runtime_export_name(imports[entry["import_name"]])
        if symbol not in entries:
            raise ValueError(
                f"numeric selector {entry['kind']!r}: {symbol} is not a RuntimeFn"
            )
        variant = _wire_kind_variant(symbol.removeprefix("molt_"))
        lines.append(
            f"        {_rust_op_kind(entry['kind'])} => Some(RuntimeFn::{variant}),\n"
        )
    lines.extend(["        _ => None,\n", "    }\n", "}\n"])
    from tools.op_kinds.registration import registered_simpleir_kinds
    from tools.op_kinds.runtime_calls import runtime_call_rows, runtime_call_wire_kinds
    from tools.wasm_abi_gen.paths import OP_KINDS_TABLE

    op_data = tomllib.loads(OP_KINDS_TABLE.read_text(encoding="utf-8"))
    lines.extend(
        [
            "\n/// The runtime entry that implements a preserved op of this kind, by the\n",
            "/// manifest's `molt_<kind>` export convention, decided here once. Backends\n",
            "/// check its form and arity; they never format a symbol from a kind.\n",
            "pub const fn preserved_op_runtime_fn(kind: molt_ir::OpKind) -> Option<RuntimeFn> {\n",
            "    match kind {\n",
        ]
    )
    # A named runtime contract already supplies both the function and
    # argument custody. A same-spelling export may be a different helper.
    contracted = {
        kind
        for row in runtime_call_rows(op_data)
        for kind in runtime_call_wire_kinds(op_data, row)
    }
    for kind in sorted(set(registered_simpleir_kinds(op_data)) - contracted):
        symbol = f"molt_{kind}"
        if symbol in entries:
            variant = _wire_kind_variant(symbol.removeprefix("molt_"))
            lines.append(
                f"        {_rust_op_kind(kind)} => Some(RuntimeFn::{variant}),\n"
            )
    lines.extend(["        _ => None,\n", "    }\n", "}\n"])
    lines.append("\n" + render_rust_spliced_home_key_space(data))
    return "".join(lines).replace("molt_ir::OpKind", "crate::OpKind")


def _runtime_poll_imports(data: dict) -> list[str]:
    """The runtime names of the runtime polls."""
    return sorted(
        _runtime_export_name(entry)
        for entry in data["runtime_import"]
        if entry.get("runtime_poll") is True
    )


def _release_observer_literal(observer: ReleaseObserver | None) -> str:
    """The Rust literal of one entry's release observer."""
    if observer is None:
        return "None"
    if observer.kind is ReleaseObserverKind.GLOBAL_LIFETIMES:
        return "Some(RuntimeReleaseObserver::GlobalLifetimes)"
    operands = ", ".join(str(index) for index in observer.operands)
    return f"Some(RuntimeReleaseObserver::WeakReference(&[{operands}]))"


def _runtime_poll_import_cfgs(data: dict) -> dict[str, str]:
    """The declared runtime cfg of each gated runtime poll, by runtime name."""
    return {
        _runtime_export_name(entry): entry["runtime_cfg"]
        for entry in data["runtime_import"]
        if entry.get("runtime_poll") is True
        and isinstance(entry.get("runtime_cfg"), str)
    }


def _runtime_callable_catalog(
    data: dict,
) -> tuple[_runtime_callables.RuntimeCallable, ...]:
    """One typed identity per runtime callable (HF-881).

    Members: every callable runtime import (explicit rows and the synthesized
    manifest intrinsics), every runtime poll and every `[[runtime_callable]]`
    row that molt-runtime names directly. A poll that no row names still gets
    its molt-runtime re-export, which the poll table reads.
    """
    references = [
        (row["name"], row["path"], row["cfg"])
        for row in data["runtime_callable"]
        if row["path"] is not None
    ]
    referenced = {name for name, _path, _cfg in references}
    poll_cfgs = _runtime_poll_import_cfgs(data)
    for name in _runtime_poll_imports(data):
        # A poll's import declares it, with the cfg its re-export needs.
        if name in referenced:
            raise _runtime_callables.RuntimeCallableCatalogError(
                f"runtime poll {name!r} is declared by its import; "
                "remove its [[runtime_callable]] row"
            )
        references.append((name, f"crate::{name}", poll_cfgs.get(name)))
    return _runtime_callables.build_catalog(
        declared_names=(
            *(
                entry["runtime_name"]
                for entry in data["runtime_import"]
                if "callable_arity" in entry
            ),
            *(row["name"] for row in data["runtime_callable"] if row["path"] is None),
        ),
        references=references,
        polls=_runtime_poll_imports(data),
    )


def render_runtime_callable_abi_rs(data: dict) -> str:
    lines = [
        _header("//"),
        "//! Target-neutral ABI for runtime functions exposed as Python callables.\n",
        "//! Arguments and results use the boxed i64 machine carrier.\n",
        "//! Ownership and poll-result refinements remain in runtime_fn_generated.\n",
        "//! Raw i64 entrypoints are not Python callables.\n\n",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n",
        "pub enum RuntimeCallableTrampolineAbi { UnpackArgs, CallFrame }\n\n",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n",
        "pub struct RuntimeCallableAbi {\n",
        "    pub symbol: &'static str,\n",
        "    pub arity: usize,\n",
        "    pub trampoline_abi: RuntimeCallableTrampolineAbi,\n",
        "}\n\n",
        "pub const RUNTIME_CALLABLE_ABIS: &[RuntimeCallableAbi] = &[\n",
    ]
    for spec in data["runtime_callable_abi"]:
        trampoline = (
            "CallFrame" if spec["trampoline_abi"] == "call_frame" else "UnpackArgs"
        )
        lines.append(
            "    RuntimeCallableAbi { "
            f'symbol: "{spec["runtime_name"]}", arity: {spec["arity"]}, '
            f"trampoline_abi: RuntimeCallableTrampolineAbi::{trampoline}"
            " },\n"
        )
    lines.extend(
        [
            "];\n\n",
            "pub fn runtime_callable_abi(symbol: &str) -> Option<&'static RuntimeCallableAbi> {\n",
            "    let index = RUNTIME_CALLABLE_ABIS.binary_search_by_key(&symbol, |abi| abi.symbol).ok()?;\n",
            "    Some(&RUNTIME_CALLABLE_ABIS[index])\n",
            "}\n",
        ]
    )
    return "".join(lines) + render_rust_context_abi(data)


def _builtin_default_enum(visibility: str) -> list[str]:
    return [
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n",
        f"{visibility} enum GeneratedBuiltinDefaultValue {{\n",
        "    Missing,\n",
        "    EmptyTuple,\n",
        "    None,\n",
        "    Bool(bool),\n",
        "    Int(i64),\n",
        "    Str(&'static str),\n",
        "}\n\n",
    ]


def render_python_builtin_callables_rs(data: dict) -> str:
    from molt.compiler_analysis.python_identity_catalog_generated import (  # noqa: PLC0415
        BUILTIN_IDENTITIES,
        PythonIdentity,
    )

    lines = [_runtime_callables_header("//")]
    # The runtime metadata and the compiler's late-bound lookup roots must be
    # projections of the same Python-name/ABI authority. These are possible
    # dependencies, never proof that a mutable global names a fixed callable.
    lines.extend(
        [
            "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n",
            "pub struct PythonBuiltinCallableSpec {\n",
            "    pub python_name: &'static str,\n",
            "    pub since_minor: i64,\n",
            "    pub python_module: &'static str,\n",
            "    pub runtime: crate::runtime_fn_generated::RuntimeFn,\n",
            "}\n\n",
            "pub const PYTHON_BUILTIN_CALLABLES: &[PythonBuiltinCallableSpec] = &[\n",
        ]
    )
    variants = {
        spec["runtime_name"]: _wire_kind_variant(
            spec["runtime_name"].removeprefix("molt_")
        )
        for spec in runtime_fn_specs(data)
    }
    identities: dict[PythonIdentity, tuple[str, str]] = {}
    for entry in sorted(
        _python_builtin_global_callables(data), key=lambda entry: entry["python_name"]
    ):
        runtime = variants[entry["runtime_name"]]
        # Only names admitted by the closed-world identity catalog can be
        # stamped. The public callable table also serves ordinary lookup.
        binding = BUILTIN_IDENTITIES.get(entry["python_name"])
        if entry["python_module"] == "builtins" and binding is not None:
            identity, _ = binding
            if identity in identities:
                raise ValueError(
                    f"multiple builtin callables share identity {identity.name}"
                )
            # A positional call can supply the fixed prefix, a packed tuple
            # and all keyword-only defaults. A required keyword or **kwargs
            # still needs the complete Python binder.
            if entry["varkw"] or len(entry["kwonly_params"]) != len(
                entry["kw_defaults"]
            ):
                layout = "None"
            else:
                fixed = len(entry["posonly_params"]) + len(entry["pos_or_kw_params"])
                packed = _rust_bool_lit(entry["vararg"] is not None)
                defaults = _rust_builtin_default_slice(
                    [expr for _, expr in entry["kw_defaults"]]
                )
                layout = f"Some(PositionalLayout {{ fixed: {fixed}, packed: {packed}, defaults: {defaults} }})"
            identities[identity] = (runtime, layout)
        lines.extend(
            [
                "    PythonBuiltinCallableSpec {\n",
                f'        python_name: "{entry["python_name"]}",\n',
                f"        since_minor: {entry['since_minor']},\n",
                f"        python_module: {_rust_str_lit(entry['python_module'])},\n",
                f"        runtime: crate::runtime_fn_generated::RuntimeFn::{runtime},\n",
                "    },\n",
            ]
        )
    lines.extend(
        [
            "];\n\n",
            "pub fn python_builtin_callable(name: &str) -> Option<&'static PythonBuiltinCallableSpec> {\n",
            "    PYTHON_BUILTIN_CALLABLES.binary_search_by_key(&name, |spec| spec.python_name)\n",
            "        .ok().map(|index| &PYTHON_BUILTIN_CALLABLES[index])\n",
            "}\n\n",
            "use crate::runtime_fn_generated::RuntimeFn;\n",
            "use molt_python_identity::PythonIdentity;\n\n",
            *_builtin_default_enum("pub"),
            "#[derive(Clone, Copy)]\n",
            "pub struct PositionalLayout {\n",
            "    pub fixed: usize,\n",
            "    pub packed: bool,\n",
            "    pub defaults: &'static [GeneratedBuiltinDefaultValue],\n",
            "}\n\n",
            "pub(crate) const fn builtin_callable_entry(identity: PythonIdentity) -> Option<(RuntimeFn, Option<PositionalLayout>)> {\n",
            "    Some(match identity {\n",
        ]
    )
    lines.extend(
        f"        PythonIdentity::{identity.name} => "
        f"(RuntimeFn::{runtime}, {positional}),\n"
        for identity, (runtime, positional) in identities.items()
    )
    lines.extend(
        [
            "        _ => return None,\n",
            "    })\n",
            "}\n\n",
            *render_class_signatures_ir(_builtin_class_signatures()),
            "\n",
            "/// The boxed physical entry for a supplied positional argument vector.\n",
            "pub fn positional_builtin_entry(identity: PythonIdentity, arity: usize) -> Option<(RuntimeFn, PositionalLayout)> {\n",
            "    let (runtime, layout) = builtin_callable_entry(identity)?;\n",
            "    let layout = layout?;\n",
            "    if arity < layout.fixed || (!layout.packed && arity != layout.fixed) { return None; }\n",
            "    let slots = layout.fixed + usize::from(layout.packed) + layout.defaults.len();\n",
            "    crate::tir::call_targets::positional_runtime_candidate(runtime, slots + 1)?;\n",
            "    Some((runtime, layout))\n",
            "}\n",
        ]
    )
    return "".join(lines)


def _builtin_class_signatures() -> list:
    """The class rows of ``BUILTIN_CLASS_SIGNATURES``, checked once.

    Arities are contiguous; each overload names every call argument exactly
    once, in call order; one operation keeps one operand count."""
    from molt.builtin_callables import (  # noqa: PLC0415
        BUILTIN_CLASS_SIGNATURES,
        BUILTIN_FUNC_SPECS,
        OverloadArgument,
    )
    from molt.compiler_analysis.python_identity_catalog_generated import (  # noqa: PLC0415
        BUILTIN_IDENTITIES,
    )

    operand_counts: dict[str, int] = {}
    for signature in BUILTIN_CLASS_SIGNATURES:
        name = signature.python_name
        if name not in BUILTIN_IDENTITIES or name in BUILTIN_FUNC_SPECS:
            raise ValueError(
                f"class signature {name!r} needs an identity and no function row"
            )
        arities = [overload.arity for overload in signature.overloads]
        if not arities or arities != list(range(arities[0], arities[0] + len(arities))):
            raise ValueError(f"class signature {name!r}: arities must be contiguous")
        for overload in signature.overloads:
            positions = [
                operand.index
                for operand in overload.operands
                if isinstance(operand, OverloadArgument)
            ]
            if positions != list(range(overload.arity)):
                raise ValueError(
                    f"class signature {name!r} arity {overload.arity}: every "
                    "argument once, in call order"
                )
            count = operand_counts.setdefault(
                overload.operation, len(overload.operands)
            )
            if count != len(overload.operands):
                raise ValueError(
                    f"operation {overload.operation!r} has two operand counts"
                )
    return list(BUILTIN_CLASS_SIGNATURES)


def _camel(name: str) -> str:
    return "".join(part.title() for part in name.split("_"))


def _call_builtin_kinds() -> frozenset[str]:
    """Every op kind, canonical or alias, whose opcode is ``CallBuiltin``,
    read from the op-kind table (``gen_op_kinds``), never its projections."""
    from tools.gen_op_kinds import load_table  # noqa: PLC0415

    return frozenset(
        name
        for row in load_table()["kind"]
        if row.get("mapper_opcode") == "CallBuiltin"
        for name in (row["canonical"], *row.get("aliases", ()))
    )


def render_class_signatures_ir(signatures: list) -> list[str]:
    """The binder's view: bound rows only, keyed on identity."""
    from molt.builtin_callables import OverloadArgument  # noqa: PLC0415
    from molt.compiler_analysis.python_identity_catalog_generated import (  # noqa: PLC0415
        BUILTIN_IDENTITIES,
    )

    lines = [
        "/// One operand of a class overload's operation.\n",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n",
        "pub enum ClassOperand {\n",
        "    /// The call's argument; `index` converts it through `operator.index`.\n",
        "    Argument { position: usize, index: bool },\n",
        "    Int(i64),\n",
        "    None,\n",
        "}\n\n",
        "#[derive(Clone, Copy, Debug)]\n",
        "pub struct ClassOverload {\n",
        "    pub operation: crate::OpKind,\n",
        "    pub operands: &'static [ClassOperand],\n",
        "}\n\n",
        "#[derive(Clone, Copy, Debug)]\n",
        "pub struct ClassSignature {\n",
        "    pub min_arity: usize,\n",
        "    pub overloads: &'static [ClassOverload],\n",
        "}\n\n",
        "impl ClassSignature {\n",
        "    pub fn overload(&self, arity: usize) -> Option<&'static ClassOverload> {\n",
        "        self.overloads.get(arity.checked_sub(self.min_arity)?)\n",
        "    }\n",
        "}\n\n",
    ]
    arms = []
    binders = _call_builtin_kinds()
    for signature in signatures:
        # A row binds when its operation is a `call_builtin` kind in the
        # op-kind table: the binder rewrites the call to that opcode.
        if not all(overload.operation in binders for overload in signature.overloads):
            continue
        identity, _ = BUILTIN_IDENTITIES[signature.python_name]
        const = f"{signature.python_name.upper()}_SIGNATURE"
        lines.append(f"const {const}: ClassSignature = ClassSignature {{\n")
        lines.append(f"    min_arity: {signature.overloads[0].arity},\n")
        lines.append("    overloads: &[\n")
        for overload in signature.overloads:
            operands = []
            for operand in overload.operands:
                if isinstance(operand, OverloadArgument):
                    convert = _rust_bool_lit(operand.conversion == "index")
                    operands.append(
                        f"ClassOperand::Argument {{ position: {operand.index}, index: {convert} }}"
                    )
                elif operand.value is None:
                    operands.append("ClassOperand::None")
                else:
                    operands.append(f"ClassOperand::Int({operand.value})")
            lines.append(
                f"        ClassOverload {{ operation: crate::OpKind::{_wire_kind_variant(overload.operation)}, "
                f"operands: &[{', '.join(operands)}] }},\n"
            )
        lines.append("    ],\n};\n\n")
        # rustc holds the table's fact: each operation lowers to `CallBuiltin`.
        for overload in signature.overloads:
            lines.append(
                "const _: () = assert!(matches!(\n"
                f"    crate::tir::op_kinds_generated::kind_to_opcode_table(crate::OpKind::{_wire_kind_variant(overload.operation)}),\n"
                "    Some(crate::tir::ops::OpCode::CallBuiltin)\n"
                "));\n"
            )
        lines.append("\n")
        arms.append(f"        PythonIdentity::{identity.name} => &{const},\n")
    lines.extend(
        [
            "/// The bound class signature of a proven builtin class.\n",
            "pub const fn builtin_class_signature(identity: PythonIdentity) -> Option<&'static ClassSignature> {\n",
            "    Some(match identity {\n",
            *arms,
            "        _ => return None,\n",
            "    })\n",
            "}\n\n",
            "/// A proven load of this identity has a binder: a function entry or a class signature.\n",
            "pub const fn builtin_binds(identity: PythonIdentity) -> bool {\n",
            "    builtin_callable_entry(identity).is_some() || builtin_class_signature(identity).is_some()\n",
            "}\n",
        ]
    )
    return lines


def render_class_signatures_runtime(signatures: list) -> str:
    """The runtime's only positional dispatch of a cataloged builtin class,
    and its one arity error, keyed on the class's signature."""
    from molt.builtin_callables import OverloadArgument  # noqa: PLC0415

    lines = [
        "// @generated by tools/gen_wasm_abi.py from src/molt/builtin_callables.py\n",
        "// DO NOT EDIT BY HAND.\n\n",
        "use crate::*;\n",
        "use crate::{BuiltinExc, PyToken};\n\n",
        "#[derive(Clone, Copy)]\n",
        "enum ClassSignatureId {\n",
    ]
    lines.extend(f"    {_camel(sig.python_name)},\n" for sig in signatures)
    lines.append("}\n\n")
    lines.append(
        "fn class_signature_of(py: &PyToken<'_>, class_bits: u64) -> Option<ClassSignatureId> {\n"
        "    let builtins = builtin_classes(py);\n"
    )
    for sig in signatures:
        lines.append(
            f"    if class_bits == builtins.{sig.python_name} {{ return Some(ClassSignatureId::{_camel(sig.python_name)}); }}\n"
        )
    lines.append("    None\n}\n\n")
    lines.append(
        "/// Construct a cataloged builtin class from positional arguments, or\n"
        "/// None for any other class.\n"
        "pub(crate) fn class_signature_call(py: &PyToken<'_>, class_bits: u64, args: &[u64]) -> Option<u64> {\n"
        "    let signature = class_signature_of(py, class_bits)?;\n"
        "    Some(match (signature, args.len()) {\n"
    )
    for sig in signatures:
        for overload in sig.overloads:
            # Each operand as (value, converts): the row's "index" conversion
            # runs here, in operand order, so the operation's body receives
            # exact ints from this producer as from every compiled one.
            operands = []
            for operand in overload.operands:
                if isinstance(operand, OverloadArgument):
                    converts = "true" if operand.conversion == "index" else "false"
                    operands.append(f"(args[{operand.index}], {converts})")
                elif operand.value is None:
                    operands.append("(MoltObject::none().bits(), false)")
                else:
                    operands.append(
                        f"(MoltObject::from_int({operand.value}).bits(), false)"
                    )
            parameters = ", ".join(f"o[{slot}]" for slot in range(len(operands)))
            lines.append(
                f"        (ClassSignatureId::{_camel(sig.python_name)}, {overload.arity}) => "
                f"call_converted(py, [{', '.join(operands)}], |o| "
                f"molt_{overload.operation}_attached_body(py, {parameters})),\n"
            )
    lines.append(
        "        (signature, count) => class_signature_error(py, signature, count),\n"
    )
    lines.append("    })\n}\n\n")
    lines.append(
        "/// Apply each operand's declared conversion (`operator.index` where it\n"
        "/// converts), in operand order, then call the operation with the\n"
        "/// converted values. The first failed conversion releases the values\n"
        "/// already converted and leaves its error pending.\n"
        "fn call_converted<const N: usize>(\n"
        "    py: &PyToken<'_>,\n"
        "    operands: [(u64, bool); N],\n"
        "    operation: impl FnOnce([u64; N]) -> u64,\n"
        ") -> u64 {\n"
        "    let mut values = [0u64; N];\n"
        "    for (slot, (bits, converts)) in operands.into_iter().enumerate() {\n"
        "        if !converts {\n"
        "            values[slot] = bits;\n"
        "            continue;\n"
        "        }\n"
        "        let converted = molt_operator_index_attached_body(py, bits);\n"
        "        if exception_pending(py) {\n"
        "            release_converted(py, &operands[..slot], &values[..slot]);\n"
        "            return MoltObject::none().bits();\n"
        "        }\n"
        "        values[slot] = converted;\n"
        "    }\n"
        "    let result = operation(values);\n"
        "    release_converted(py, &operands, &values);\n"
        "    result\n"
        "}\n\n"
        "fn release_converted(py: &PyToken<'_>, operands: &[(u64, bool)], values: &[u64]) {\n"
        "    for (&(_, converts), &value) in operands.iter().zip(values) {\n"
        "        if converts {\n"
        "            dec_ref_bits(py, value);\n"
        "        }\n"
        "    }\n"
        "}\n\n"
    )
    lines.append(
        "/// CPython's arity error for a cataloged class: `<name> expected at\n"
        "/// least <min> argument[s], got <n>` or `at most <max> ...`.\n"
        "fn class_signature_error(py: &PyToken<'_>, signature: ClassSignatureId, count: usize) -> u64 {\n"
        "    let (name, min, max) = match signature {\n"
    )
    for sig in signatures:
        lines.append(
            f'        ClassSignatureId::{_camel(sig.python_name)} => ("{sig.python_name}", {sig.overloads[0].arity}usize, {sig.overloads[-1].arity}usize),\n'
        )
    lines.append(
        "    };\n"
        '    let (bound, limit) = if count < min { ("least", min) } else { ("most", max) };\n'
        '    let plural = if limit == 1 { "" } else { "s" };\n'
        '    let message = format!("{name} expected at {bound} {limit} argument{plural}, got {count}");\n'
        "    raise_exception::<_>(py, BuiltinExc::TypeError, &message)\n"
        "}\n"
    )
    return "".join(lines)


def _python_builtin_global_callables(data: dict) -> list[dict]:
    from tools.public_objects import load_public_objects
    from molt.builtin_callables import (  # noqa: PLC0415
        BUILTIN_FUNC_SPECS,
        BuiltinBindingPolicy,
        builtin_func_declared_arity,
    )

    callable_imports = {
        entry["runtime_name"]: entry
        for entry in data["runtime_import"]
        if "runtime_name" in entry and "callable_arity" in entry
    }
    entries: list[dict] = []
    identities = load_public_objects()
    for python_name, spec in BUILTIN_FUNC_SPECS.items():
        if spec.bind_kind is not None and not isinstance(
            spec.bind_kind, BuiltinBindingPolicy
        ):
            raise ValueError(f"builtin {python_name!r} has unknown binding policy")
        if spec.bind_kind == BuiltinBindingPolicy.POSITIONAL_RANGE and (
            spec.pos_or_kw_params
            or spec.vararg
            or spec.varkw
            or spec.kwonly_params
            or spec.kw_defaults
            or len(spec.defaults) > len(spec.params)
        ):
            raise ValueError(
                f"builtin {python_name!r} has invalid fixed positional metadata"
            )
        if spec.bind_kind == BuiltinBindingPolicy.CLINIC_NAMED and (
            spec.vararg
            or spec.varkw
            or spec.kwonly_params
            or spec.kw_defaults
            or len(spec.defaults) > len(spec.params) + len(spec.pos_or_kw_params)
        ):
            raise ValueError(
                f"builtin {python_name!r} has invalid fixed named Clinic metadata"
            )
        if (
            python_name.startswith("_")
            and python_name not in {"__import__", "__lazy_import__", "__build_class__"}
        ) or python_name.startswith("molt_"):
            raise ValueError(
                f"private runtime spelling {python_name!r} is not a Python builtin; "
                "bind intrinsics through the runtime resolver"
            )
        if spec.added_keyword is not None and (
            spec.text_signature_312 is not None
            or dict(zip(spec.kwonly_params, spec.kw_defaults)).get(
                spec.added_keyword.name
            )
            is None
        ):
            raise ValueError(
                f"builtin {python_name!r}: an added keyword needs a default and "
                "one signature text before its version"
            )
        arity = builtin_func_declared_arity(spec)
        import_entry = callable_imports.get(spec.runtime)
        if import_entry is None:
            raise ValueError(
                f"builtin function {python_name!r} runtime {spec.runtime!r} "
                "is not backed by the WASM ABI callable authority"
            )
        manifest_arity = import_entry["callable_arity"]
        if manifest_arity != arity:
            raise ValueError(
                f"builtin function {python_name!r} arity drift: frontend={arity} "
                f"manifest={manifest_arity}"
            )
        if import_entry.get("runtime_cfg") is not None:
            # A builtin is reached by a global name lookup, which reachability
            # does not map to a feature; only an always-defined builtin keeps
            # a missing feature out of run time (HF-487).
            raise ValueError(
                f"builtin function {python_name!r} runtime {spec.runtime!r} is "
                f"gated by `{import_entry['runtime_cfg']}`; Python builtins must "
                "be defined in every runtime"
            )
        entries.append(
            {
                "index": len(entries),
                "python_name": python_name,
                "python_module": spec.module,
                "text_signature": spec.text_signature,
                "text_signature_312": spec.text_signature_312,
                "added_keyword": spec.added_keyword,
                "keyword_parser": spec.keyword_parser,
                "runtime_name": spec.runtime,
                "arity": arity,
                "posonly_params": list(spec.params),
                "since_minor": identities[spec.runtime].min_python_minor,
                "pos_or_kw_params": list(spec.pos_or_kw_params),
                "kwonly_params": list(spec.kwonly_params),
                "vararg": spec.vararg,
                "varkw": spec.varkw,
                "defaults": list(spec.defaults),
                "kw_defaults": [
                    (name, expr)
                    for name, expr in zip(spec.kwonly_params, spec.kw_defaults)
                    if expr is not None
                ],
                "bind_kind": spec.bind_kind,
                "runtime_cfg": import_entry.get("runtime_cfg"),
            }
        )
    return entries


def _rust_str_lit(value: str) -> str:
    return json.dumps(value)


def _rust_bool_lit(value: bool) -> str:
    return "true" if value else "false"


def _rust_added_keyword(entry: dict) -> str:
    added = entry["added_keyword"]
    if added is None:
        return "None"
    return (
        f"Some(AddedKeyword {{ index: {entry['kwonly_params'].index(added.name)}, "
        f"since_minor: {added.since_minor}, "
        f"text_signature_before: {_rust_str_lit(added.text_signature_before)} }})"
    )


def _rust_optional_str(value: str | None) -> str:
    if value is None:
        return "None"
    return f"Some({_rust_str_lit(value)})"


def _rust_builtin_default_value(expr: ast.expr) -> str:
    if isinstance(expr, ast.Tuple) and not expr.elts:
        return "GeneratedBuiltinDefaultValue::EmptyTuple"
    if isinstance(expr, ast.Name) and expr.id == "__molt_missing__":
        return "GeneratedBuiltinDefaultValue::Missing"
    if isinstance(expr, ast.Constant):
        value = expr.value
        if value is None:
            return "GeneratedBuiltinDefaultValue::None"
        if isinstance(value, bool):
            return f"GeneratedBuiltinDefaultValue::Bool({_rust_bool_lit(value)})"
        if isinstance(value, int):
            return f"GeneratedBuiltinDefaultValue::Int({value})"
        if isinstance(value, str):
            return f"GeneratedBuiltinDefaultValue::Str({_rust_str_lit(value)})"
    raise ValueError(
        "unsupported builtin default expression for WASM runtime callable "
        f"authority: {ast.dump(expr, include_attributes=False)}"
    )


def _rust_builtin_default_slice(exprs: list[ast.expr]) -> str:
    if not exprs:
        return "&[]"
    rendered = ", ".join(_rust_builtin_default_value(expr) for expr in exprs)
    return f"&[{rendered}]"


def _rust_builtin_kw_default_slice(pairs: list[tuple[str, ast.expr]]) -> str:
    if not pairs:
        return "&[]"
    rendered = ", ".join(
        f"({_rust_str_lit(name)}, {_rust_builtin_default_value(expr)})"
        for name, expr in pairs
    )
    return f"&[{rendered}]"


def _rust_str_slice(values: list[str]) -> str:
    if not values:
        return "&[]"
    rendered = ", ".join(_rust_str_lit(value) for value in values)
    return f"&[{rendered}]"


def _builtin_binding_policy_rs() -> list[str]:
    from molt.builtin_callables import BuiltinBindingPolicy

    lines = [
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n",
        "#[repr(i64)]\n",
        "pub(crate) enum BuiltinBindingPolicy {\n",
    ]
    for policy in BuiltinBindingPolicy:
        variant = policy.name.title().replace("_", "")
        lines.append(f"    {variant} = {int(policy)},\n")
    lines.extend(
        [
            "}\n\n",
            "impl BuiltinBindingPolicy {\n",
            "    pub fn from_abi(value: i64) -> Option<Self> {\n",
            "        match value {\n",
        ]
    )
    for policy in BuiltinBindingPolicy:
        variant = policy.name.title().replace("_", "")
        lines.append(f"            {int(policy)} => Some(Self::{variant}),\n")
    lines.extend(
        [
            "            _ => None,\n",
            "        }\n",
            "    }\n",
            "    pub fn requires_custom_binding(self) -> bool {\n",
            "        match self {\n",
        ]
    )
    for policy in BuiltinBindingPolicy:
        variant = policy.name.title().replace("_", "")
        required = str(policy.requires_custom_binding).lower()
        lines.append(f"            Self::{variant} => {required},\n")
    lines.extend(["        }\n", "    }\n", "}\n\n"])
    return lines


def _attached_boxed_invocations(data: dict) -> list[str]:
    """Link boxed calls and typed machine helpers in the test image."""
    frame_polls = set(_runtime_poll_imports(data))
    helpers = {
        _runtime_export_name(row): row
        for row in data["runtime_import"]
        if "word_params" in row
    }
    execution = {row["symbol"]: row for row in runtime_execution_specs(data)}
    prefixed = {
        _runtime_export_name(row)
        for row in data["runtime_import"]
        if "code_slot_prefix" in row
    }
    cfgs = {
        _runtime_export_name(row): row.get("runtime_cfg")
        for row in data["runtime_import"]
    }
    lines = [
        "/// Only object arguments and typed code-slot prefixes enter these calls.\n",
        "/// A task poll takes a frame address. A boxed call may return pending.\n",
        "#[cfg(test)]\n",
        "macro_rules! attached_word_targets {\n",
        "    ($visit:ident) => { $visit! {\n",
    ]
    for spec in runtime_fn_specs(data):
        name = spec["runtime_name"]
        entry = execution[name]
        if (
            (spec["form"] != "boxed" and name not in prefixed)
            or name in frame_polls
            or entry["context"] != "Attached"
        ):
            continue
        result = "()" if spec["result"] == "void" else "u64"
        if spec["machine_params"] != ["i64"] * spec["params"] or spec[
            "machine_result"
        ] != (None if result == "()" else "i64"):
            raise ValueError(f"{name} has a non-word boxed ABI")
        if cfg := cfgs.get(name):
            lines.append(f"        #[cfg({cfg})]\n")
        variant = _wire_kind_variant(name.removeprefix("molt_"))
        args = ", ".join(f"a{i}" for i in range(spec["params"]))
        symbol = entry["physical_symbol"]
        lines.append(f'        {variant}({args}) -> {result} = "{symbol}",\n')
    lines.append("        ; helpers {\n")
    for name, row in sorted(helpers.items()):
        operands = row["word_params"]
        contract = row.get("raw_result", row["return_contract"])
        entry = execution[name]
        if entry["context"] != "Attached":
            raise ValueError(f"{name} needs attached execution for a word helper")
        if cfg := cfgs.get(name):
            lines.append(f"            #[cfg({cfg})]\n")
        variant = _wire_kind_variant(name.removeprefix("molt_"))
        args = ", ".join(f"a{i}: {kind}" for i, kind in enumerate(operands))
        symbol = entry["physical_symbol"]
        lines.append(f'            {variant}({args}) -> {contract} = "{symbol}",\n')
    lines.append("        }\n")
    lines.extend(
        [
            "    } };\n",
            "}\n",
            "#[cfg(test)]\n",
            "pub(crate) use attached_word_targets;\n\n",
        ]
    )
    return lines


def render_runtime_callables_rs(data: dict) -> str:
    """molt-runtime's projection of the runtime callable catalog (HF-881).

    `targets` re-exports each callable molt-runtime names directly under its
    `RuntimeCallable` variant, so `fn_ref!(Variant)` names the executable
    target and its key together; the poll table maps a poll key to its poll.
    """
    catalog = _runtime_callable_catalog(data)
    variants = {row.name: row.variant for row in catalog}
    lines: list[str] = [_runtime_callables_header("//")]
    lines.extend(
        [
            "pub(crate) use molt_codegen_abi::{RuntimeCallable, RuntimeCallableRef};\n\n",
        ]
    )
    lines.extend(_builtin_binding_policy_rs())
    python_builtin_callables = _python_builtin_global_callables(data)
    lines.extend(
        [
            "/// The executable target of every runtime callable molt-runtime names\n",
            "/// directly, under its `RuntimeCallable` variant (`fn_ref!`).\n",
            "pub(crate) mod targets {\n",
        ]
    )
    for row in catalog:
        if row.path is None:
            continue
        if row.cfg is not None:
            lines.append(f"    #[cfg({row.cfg})]\n")
        lines.append(f"    pub(crate) use {row.path} as {row.variant};\n")
    lines.extend(
        [
            "}\n\n",
            *_attached_boxed_invocations(data),
            "/// The one key table of runtime polls: every target resolves a poll\n",
            "/// key here (HF-699 K1, K4).\n",
            "#[inline]\n",
            "pub(crate) fn runtime_poll_callable_target_ptr(key: u64) -> Option<*const ()> {\n",
        ]
    )
    poll_rows = [row for row in catalog if row.poll]
    for row in poll_rows:
        if row.cfg is not None:
            lines.append(f"    #[cfg({row.cfg})]\n")
        lines.append(
            f"    const {row.name.upper()}: u64 = RuntimeCallable::{row.variant}.key();\n"
        )
    lines.append("    match key {\n")
    for row in poll_rows:
        if row.cfg is not None:
            lines.append(f"        #[cfg({row.cfg})]\n")
        lines.append(
            f"        {row.name.upper()} => Some(targets::{row.variant} as *const ()),\n"
        )
    lines.extend(
        [
            "        _ => None,\n",
            "    }\n",
            "}\n\n",
            *_builtin_default_enum("pub(crate)"),
            "/// A keyword-only parameter that CPython added after 3.12.\n",
            "#[derive(Clone, Copy)]\n",
            "pub(crate) struct AddedKeyword {\n",
            "    /// Its place in `kwonly_params`.\n",
            "    pub(crate) index: usize,\n",
            "    pub(crate) since_minor: i64,\n",
            "    pub(crate) text_signature_before: &'static str,\n",
            "}\n\n",
            "#[derive(Clone, Copy)]\n",
            "pub(crate) struct PythonBuiltinFunctionInfo {\n",
            "    pub(crate) public: crate::intrinsics::public_objects_generated::PublicObjectId,\n",
            "    pub(crate) callable: RuntimeCallable,\n",
            "    pub(crate) text_signature: Option<&'static str>,\n",
            "    /// Set when every positional parameter is positional-only before 3.13.\n",
            "    pub(crate) text_signature_312: Option<&'static str>,\n",
            "    pub(crate) added_keyword: Option<AddedKeyword>,\n",
            "    /// The function that parses the keywords, if this one passes them on.\n",
            "    pub(crate) keyword_parser: Option<&'static str>,\n",
            "    pub(crate) runtime_name: &'static str,\n",
            "    pub(crate) arity: u64,\n",
            "    pub(crate) since_minor: i64,\n",
            "    pub(crate) posonly_params: &'static [&'static str],\n",
            "    pub(crate) pos_or_kw_params: &'static [&'static str],\n",
            "    pub(crate) kwonly_params: &'static [&'static str],\n",
            "    pub(crate) vararg: Option<&'static str>,\n",
            "    pub(crate) varkw: Option<&'static str>,\n",
            "    pub(crate) defaults: &'static [GeneratedBuiltinDefaultValue],\n",
            "    pub(crate) kw_defaults: &'static [(&'static str, GeneratedBuiltinDefaultValue)],\n",
            "    pub(crate) bind_kind: Option<BuiltinBindingPolicy>,\n",
            "}\n\n",
            "#[rustfmt::skip]\n",
            "pub(crate) const PYTHON_BUILTIN_FUNCTIONS: &[PythonBuiltinFunctionInfo] = &[\n",
        ]
    )
    from tools.public_objects import public_object_id

    for entry in sorted(
        python_builtin_callables, key=lambda entry: entry["python_name"]
    ):
        lines.extend(
            [
                "        PythonBuiltinFunctionInfo {\n",
                "            public: crate::intrinsics::public_objects_generated::PublicObjectId::"
                + public_object_id(entry["runtime_name"])
                + ",\n",
                f"            callable: RuntimeCallable::{variants[entry['runtime_name']]},\n",
                f"            text_signature: {_rust_optional_str(entry['text_signature'])},\n",
                f"            text_signature_312: {_rust_optional_str(entry['text_signature_312'])},\n",
                f"            added_keyword: {_rust_added_keyword(entry)},\n",
                f"            keyword_parser: {_rust_optional_str(entry['keyword_parser'])},\n",
                f'            runtime_name: "{entry["runtime_name"]}",\n',
                f"            arity: {entry['arity']},\n",
                f"            since_minor: {entry['since_minor']},\n",
                f"            posonly_params: {_rust_str_slice(entry['posonly_params'])},\n",
                f"            pos_or_kw_params: {_rust_str_slice(entry['pos_or_kw_params'])},\n",
                f"            kwonly_params: {_rust_str_slice(entry['kwonly_params'])},\n",
                f"            vararg: {_rust_optional_str(entry['vararg'])},\n",
                f"            varkw: {_rust_optional_str(entry['varkw'])},\n",
                f"            defaults: {_rust_builtin_default_slice(entry['defaults'])},\n",
                f"            kw_defaults: {_rust_builtin_kw_default_slice(entry['kw_defaults'])},\n",
                "            bind_kind: "
                + (
                    "None"
                    if entry["bind_kind"] is None
                    else "Some(BuiltinBindingPolicy::"
                    + entry["bind_kind"].name.title().replace("_", "")
                    + ")"
                )
                + ",\n",
                "        },\n",
            ]
        )
    lines.extend(
        [
            "];\n\n",
            "#[inline]\n",
            "pub(crate) fn python_builtin_function_info(\n",
            "    python_name: &str,\n",
            ") -> Option<PythonBuiltinFunctionInfo> {\n",
            "    PYTHON_BUILTIN_FUNCTIONS\n",
            "        .binary_search_by_key(&python_name, |info| info.public.identity().name.as_str())\n",
            "        .ok().map(|index| PYTHON_BUILTIN_FUNCTIONS[index])\n",
            "}\n\n",
            "#[cfg(test)]\n",
            "#[rustfmt::skip]\n",
            "pub(crate) fn resolve_test_python_builtin_symbol(symbol: &str) -> Option<*const ()> {\n",
            "    let target = match symbol {\n",
        ]
    )
    runtime_cfgs = {
        entry["runtime_name"]: entry.get("runtime_cfg")
        for entry in python_builtin_callables
    }
    for runtime_name, runtime_cfg in sorted(runtime_cfgs.items()):
        if isinstance(runtime_cfg, str):
            lines.append(f"        #[cfg({runtime_cfg})]\n")
        lines.append(
            f'        "{runtime_name}" => crate::{runtime_name} as *const (),\n'
        )
    lines.extend(
        [
            "        _ => return None,\n",
            "    };\n",
            "    Some(target)\n",
            "}\n",
        ]
    )
    return rustfmt_source("".join(lines), label="runtime_callables_generated.rs")


def render_runtime_callable_keys_rs(data: dict) -> str:
    """molt-codegen-abi's closed runtime callable identity (HF-881).

    One variant per runtime callable; its discriminant is its stable key. Two
    callables with one key are refused twice: by the catalog builder and by
    rustc's duplicate-discriminant check. A const block re-derives every key
    from its name with the Rust hash, so the Python and Rust key functions
    cannot drift apart.
    """
    catalog = _runtime_callable_catalog(data)
    base = _runtime_callables.KEY_BASE
    lines = [
        _header("//"),
        "//! Typed runtime callable identity (HF-881). A runtime callable's\n",
        "//! identity is its key, never its code address: rustc's merge-functions\n",
        "//! pass gives byte-identical functions one address.\n\n",
        f"pub const RUNTIME_CALLABLE_KEY_BASE: u64 = 0x{base:016X};\n\n",
        "const fn fnv1a64(bytes: &[u8]) -> u64 {\n",
        "    let mut value: u64 = 0xCBF2_9CE4_8422_2325;\n",
        "    let mut index = 0;\n",
        "    while index < bytes.len() {\n",
        "        value ^= bytes[index] as u64;\n",
        "        value = value.wrapping_mul(0x0000_0100_0000_01B3);\n",
        "        index += 1;\n",
        "    }\n",
        "    value\n",
        "}\n\n",
        "const fn fmix64(mut value: u64) -> u64 {\n",
        "    value ^= value >> 33;\n",
        "    value = value.wrapping_mul(0xFF51_AFD7_ED55_8CCD);\n",
        "    value ^= value >> 33;\n",
        "    value = value.wrapping_mul(0xC4CE_B9FE_1A85_EC53);\n",
        "    value ^= value >> 33;\n",
        "    value\n",
        "}\n\n",
        "/// The stable key of the runtime callable named `name`:\n",
        "/// `RUNTIME_CALLABLE_KEY_BASE | (fmix64(fnv1a64(name)) >> 24)`.\n",
        "pub const fn runtime_callable_key(name: &str) -> u64 {\n",
        "    RUNTIME_CALLABLE_KEY_BASE | (fmix64(fnv1a64(name.as_bytes())) >> 24)\n",
        "}\n\n",
        "/// Whether `word` is a runtime callable key. Keys sit above every native\n",
        "/// code address and every wasm32 table index.\n",
        "#[inline(always)]\n",
        "pub const fn is_runtime_callable_key(word: u64) -> bool {\n",
        "    word >= RUNTIME_CALLABLE_KEY_BASE\n",
        "}\n\n",
        "/// Every runtime callable. The discriminant is the callable's key; the\n",
        "/// variant spells the callable as its Rust item and link symbol do.\n",
        "#[rustfmt::skip]\n",
        "#[allow(non_camel_case_types)]\n",
        "#[repr(u64)]\n",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]\n",
        "pub enum RuntimeCallable {\n",
    ]
    for row in catalog:
        lines.append(f"    {row.variant} = 0x{row.key:016X},\n")
    lines.extend(
        [
            "}\n\n",
            "impl RuntimeCallable {\n",
            "    #[inline(always)]\n",
            "    pub const fn key(self) -> u64 {\n",
            "        self as u64\n",
            "    }\n",
            "}\n\n",
            "/// A runtime callable's identity and executable target, produced together\n",
            "/// by the one site that names the callable.\n",
            "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n",
            "pub struct RuntimeCallableRef {\n",
            "    pub key: u64,\n",
            "    pub target: *const (),\n",
            "}\n\n",
            "#[rustfmt::skip]\n",
            "const _: () = {\n",
        ]
    )
    for row in catalog:
        lines.append(
            f'    assert!(RuntimeCallable::{row.variant}.key() == runtime_callable_key("{row.name}"));\n'
        )
    lines.append("};\n")
    return rustfmt_source(
        "".join(lines), label="molt-codegen-abi runtime_callables_generated.rs"
    )


def render_py(data: dict) -> str:
    return _render_python.render_py(
        data,
        _header=_header,
        _py_string=_py_string,
        _py_tuple=_py_tuple,
        _runtime_export_name=_runtime_export_name,
        _split_runtime_external_export_name=_split_runtime_external_export_name,
    )


def render_allowed_imports(data: dict) -> str:
    lines = [_header("#")]
    physical = {
        row["symbol"]: row["physical_symbol"] for row in runtime_execution_specs(data)
    }
    for entry in data.get("link_allowed_import", []):
        lines.append(f"{physical.get(entry['name'], entry['name'])}\n")
    return "".join(lines)


def render_js_abi(data: dict) -> str:
    runtime_export_by_import: dict[str, str] = {
        entry["name"]: _runtime_export_name(entry) for entry in data["import"]
    }
    external_native_link_imports = {
        entry["name"]: entry["primitive_class"]
        for entry in data.get("link_allowed_import", [])
    }
    external_native_link_import_symbol_kinds = {
        name: kind for name, kind in generator_cpython_abi_link_import_kinds()
    }
    for entry in data.get("external_native_link_import", []):
        external_native_link_imports[entry["name"]] = entry["primitive_class"]
        symbol_kind = entry.get("symbol_kind")
        if isinstance(symbol_kind, str):
            external_native_link_import_symbol_kinds[entry["name"]] = symbol_kind
    for name in data["runtime_export_policy"]["host_exports"]:
        runtime_export_by_import.setdefault(name, name)
    for name in generator_cpython_abi_link_import_names():
        split_export_name = _split_runtime_external_export_name(name)
        runtime_export_by_import.setdefault(name, split_export_name)
        runtime_export_by_import.setdefault(split_export_name, split_export_name)

    execution_abis = {
        row["symbol"]: {
            "context": row["context"],
            "physical_symbol": row["physical_symbol"],
        }
        for row in runtime_execution_specs(data)
    }
    runtime_export_by_import = {
        name: execution_abis.get(symbol, {}).get("physical_symbol", symbol)
        for name, symbol in runtime_export_by_import.items()
    }
    from tools.wasm_abi_gen.manifest import _public_c_api_signatures

    runtime_export_by_import.update({name: name for name in _public_c_api_signatures()})
    runtime_export_by_import.update(
        {
            row["physical_symbol"]: row["physical_symbol"]
            for row in runtime_execution_specs(data)
        }
    )
    payload = {
        "execution_context_abi": context_json(data),
        "runtime_execution_abis": execution_abis,
        "execution_manifest_version": data["deployment_manifest"]["version"],
        "execution_manifest_required_environment": data["deployment_manifest"][
            "launch_environment_required_names"
        ],
        "generated_by": "tools/gen_wasm_abi.py",
        "synthetic_errno": synthetic_errno_table(data),
        "wasi_preview1_errno": wasi_errno_table(data),
        "runtime_export_by_import": runtime_export_by_import,
        "external_native_link_imports": {
            "primitive_classes": external_native_link_imports,
            "symbol_kinds": external_native_link_import_symbol_kinds,
        },
    }
    return json.dumps(payload, indent=2, sort_keys=True) + "\n"


def render_js_execution_abi(data: dict, boxing: BoxedWord) -> str:
    payload = json.dumps(
        {
            "execution_manifest_version": data["deployment_manifest"]["version"],
            "execution_manifest_required_environment": data["deployment_manifest"][
                "launch_environment_required_names"
            ],
            "execution_context_abi": context_json(data),
            "runtime_execution_abis": {
                row["symbol"]: {
                    "context": row["context"],
                    "physical_symbol": row["physical_symbol"],
                }
                for row in runtime_execution_specs(data)
            },
        },
        sort_keys=True,
    )
    return "".join(
        [
            _header("//"),
            "(function publishMoltExecutionAbi(root, factory) {\n",
            "  const authority = Object.freeze(factory());\n",
            "  if (typeof module === 'object' && module && module.exports) {\n",
            "    module.exports = authority;\n",
            "  }\n",
            "  root.MoltExecutionAbiGenerated = authority;\n",
            "})(typeof globalThis !== 'undefined' ? globalThis : this, () => ({\n",
            render_js_boxing(boxing),
            payload.removeprefix("{"),
            "));\n",
        ]
    )


def render_js_wasi_errno(data: dict) -> str:
    """Raw preview1 errno for actual WASI callbacks; separate from Molt env."""
    payload = json.dumps(wasi_errno_table(data), sort_keys=True)
    return "".join(
        [
            _header("//"),
            "(function publishMoltWasiErrno(root, factory) {\n",
            "  const authority = Object.freeze(factory());\n",
            "  if (typeof module === 'object' && module && module.exports) {\n",
            "    module.exports = authority;\n",
            "  }\n",
            "  root.MoltWasiErrno = authority;\n",
            "})(typeof globalThis !== 'undefined' ? globalThis : this, () => (",
            payload,
            "));\n",
        ]
    )


def render_js_synthetic_errno(data: dict) -> str:
    errno = synthetic_errno_table(data)
    resolver = resolver_error_table(data)
    resolver_codes = [
        resolver[row["name"]]
        for row in data["resolver_error"]
        if row["role"] == "resolver"
    ]

    def cases(values):
        return " ".join(f"case {value}:" for value in dict.fromkeys(values))

    payload = json.dumps({"errno": errno, "resolver": resolver})
    return (
        _header("//") + "(function publishMoltSyntheticErrno(root, payload) {\n"
        "  Object.freeze(payload.errno); Object.freeze(payload.resolver);\n"
        "  payload.encodeSystemError = code => { switch (code) { "
        + cases(errno.values())
        + " return -code; default: throw new RangeError('invalid system errno'); } };\n"
        "  payload.encodeResolverError = code => { switch (code) { "
        + cases(resolver_codes)
        + " return code; default: throw new RangeError('invalid resolver error or system sentinel'); } };\n"
        "  const authority = Object.freeze(payload);\n"
        "  if (typeof module === 'object' && module && module.exports) module.exports = authority;\n"
        "  root.MoltSyntheticErrno = authority;\n"
        "})(typeof globalThis !== 'undefined' ? globalThis : this, " + payload + ");\n"
    )


def render_synthetic_errno_rs(data: dict) -> str:
    table = synthetic_errno_table(data)
    resolver = resolver_error_table(data)
    failures = {
        row["name"]: resolver[row["name"]]
        for row in data["resolver_error"]
        if row["role"] == "resolver"
    }
    lines = [_header("//")]
    for name, value in {**table, **resolver}.items():
        lines.append(f"pub const {name}: i32 = {value};\n")
    for collection, values in (
        ("ERRNO_CONSTANTS", table),
        ("RESOLVER_ERROR_CONSTANTS", resolver),
    ):
        lines.append(f"pub const {collection}: &[(&str, i64)] = &[\n")
        lines.extend(f'    ("{name}", {name} as i64),\n' for name in values)
        lines.append("];\n")
    for typename, values, zero in (
        ("GuestErrno", table, False),
        ("GuestResolverError", failures, False),
    ):
        canonical = {
            value: name
            for name, value in values.items()
            if not any(
                row["name"] == name and "alias" in row
                for row in data["synthetic_errno"]
            )
        }
        lines.append(
            f"#[allow(non_camel_case_types)]\n#[derive(Clone, Copy, Debug, PartialEq, Eq)]\n#[repr(i32)]\npub enum {typename} {{\n"
        )
        if zero:
            lines.append("    Success = 0,\n")
        lines.extend(f"    {name} = {value},\n" for value, name in canonical.items())
        lines.append(
            f"}}\nimpl {typename} {{\n    pub const fn code(self) -> i32 {{ self as i32 }}\n"
        )
        for name, value in values.items():
            if canonical[value] != name:
                lines.append(
                    f"    pub const {name}: Self = Self::{canonical[value]};\n"
                )
        lines.append(
            "    pub fn from_code(code: i32) -> Option<Self> {\n        match code {\n"
        )
        lines.extend(
            f"            {value} => Some(Self::{name}),\n"
            for value, name in canonical.items()
        )
        lines.append("            _ => None,\n        }\n    }\n")
        if typename == "GuestErrno":
            lines.append(
                f"}}\nimpl core::ops::Neg for {typename} {{\n    type Output = i32;\n    fn neg(self) -> i32 {{ -self.code() }}\n}}\n"
            )
        else:
            lines.append("}\n")
    raw = data["wasi_errno"]
    lines.append(
        "#[allow(non_camel_case_types)]\n#[derive(Clone, Copy, Debug, PartialEq, Eq)]\n#[repr(i32)]\npub enum RawWasiErrno {\n"
    )
    lines.extend(f"    {name} = {value},\n" for name, value in raw.items())
    lines.append(
        "}\nimpl RawWasiErrno {\n    pub const fn code(self) -> i32 { self as i32 }\n    pub fn from_code(code: i32) -> Option<Self> {\n        match code {\n"
    )
    lines.extend(
        f"            {value} => Some(Self::{name}),\n" for name, value in raw.items()
    )
    lines.append(
        "            _ => None,\n        }\n    }\n    pub const fn to_guest(self) -> GuestErrno {\n        match self {\n"
    )
    for name in raw:
        guest_name = data["wasi_errno_disposition"].get(name, name)
        lines.append(f"            Self::{name} => GuestErrno::{guest_name},\n")
    lines.append(
        '        }\n    }\n    #[cfg(all(target_arch = "wasm32", target_os = "wasi"))]\n    pub fn from_sdk(code: i32) -> Option<Self> {\n'
    )
    for name in raw:
        lines.append(
            f"        if code == ::libc::{name} {{ return Some(Self::{name}); }}\n"
        )
    lines.append("        None\n    }\n}\n")
    lines.append(
        '#[cfg(not(target_arch = "wasm32"))]\npub fn from_native_errno(code: i32) -> GuestErrno {\n'
    )
    for row in data["synthetic_errno"]:
        name = row["name"]
        lines.append(
            f"    if crate::native_error_codes::{name} == Some(code) {{ return GuestErrno::{name}; }}\n"
        )
        if symbol := row.get("windows_socket_name"):
            lines.append(
                f"    #[cfg(windows)]\n    if crate::native_error_codes::{symbol} == Some(code) {{ return GuestErrno::{name}; }}\n"
            )
    fallback = data["errno_adoption"]["unknown"]
    lines.append(f"    GuestErrno::{fallback}\n}}\n")
    lines.append(
        f'#[cfg(all(target_arch = "wasm32", target_os = "wasi"))]\npub fn from_wasi_errno(code: i32) -> GuestErrno {{\n    RawWasiErrno::from_sdk(code).map(RawWasiErrno::to_guest).unwrap_or(GuestErrno::{fallback})\n}}\n'
    )
    lines.append("""#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeResolverCode(core::num::NonZeroI32);
#[cfg(not(target_arch = "wasm32"))]
impl NativeResolverCode { pub const fn code(self) -> i32 { self.0.get() } }
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeResolverError { System, Resolver(NativeResolverCode) }
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidNativeResolverStatus(pub i32);
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnknownNativeResolverError(pub i32);
#[cfg(not(target_arch = "wasm32"))]
pub fn from_native_resolver_error(code: i32) -> Result<NativeResolverError, InvalidNativeResolverStatus> {
    let code = core::num::NonZeroI32::new(code).ok_or(InvalidNativeResolverStatus(code))?;
    if crate::native_error_codes::__SYSTEM_SENTINEL__ == Some(code.get()) { return Ok(NativeResolverError::System); }
    Ok(NativeResolverError::Resolver(NativeResolverCode(code)))
}
#[cfg(not(target_arch = "wasm32"))]
pub fn project_guest_resolver_error(code: NativeResolverCode) -> Result<GuestResolverError, UnknownNativeResolverError> {
""")
    lines[-1] = lines[-1].replace(
        "__SYSTEM_SENTINEL__",
        next(
            row["name"]
            for row in data["resolver_error"]
            if row["role"] == "system_sentinel"
        ),
    )
    for row in data["resolver_error"]:
        if row["role"] != "resolver":
            continue
        name = row["name"]
        condition = f"crate::native_error_codes::{name} == Some(code.code())"
        if preferred := row.get("native_alias_prefer"):
            condition += (
                f" && crate::native_error_codes::{preferred} != Some(code.code())"
            )
        lines.append(
            f"    if {condition} {{ return Ok(GuestResolverError::{name}); }}\n"
        )
    lines.append("    Err(UnknownNativeResolverError(code.code()))\n}\n")
    lines.append("""#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolverFailure { System(GuestErrno), Resolver(GuestResolverError) }
impl ResolverFailure {
    pub const fn encode(self) -> i32 {
        match self { Self::System(error) => -error.code(), Self::Resolver(error) => error.code() }
    }
}
impl From<GuestErrno> for ResolverFailure { fn from(error: GuestErrno) -> Self { Self::System(error) } }
impl From<GuestResolverError> for ResolverFailure { fn from(error: GuestResolverError) -> Self { Self::Resolver(error) } }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolverStatus { Success, System(GuestErrno), Resolver(GuestResolverError) }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidResolverStatus(pub i32);
pub fn decode_resolver_status(status: i32) -> Result<ResolverStatus, InvalidResolverStatus> {
    if status == 0 { return Ok(ResolverStatus::Success); }
    if status < 0 {
        let code = status.checked_neg().ok_or(InvalidResolverStatus(status))?;
        return GuestErrno::from_code(code).map(ResolverStatus::System).ok_or(InvalidResolverStatus(status));
    }
    GuestResolverError::from_code(status).map(ResolverStatus::Resolver).ok_or(InvalidResolverStatus(status))
}
""")
    return "".join(lines)


def socket_address_geometry(
    data: dict,
) -> tuple[dict[str, int], dict[str, tuple[int, int]]]:
    layout = data["wasm_socket_address_layout"]
    if set(layout) != {"prefix", "ipv4", "ipv6"}:
        raise WasmAbiManifestError("socket address wire requires prefix, ipv4 and ipv6")
    sizes = {}
    offsets = {}
    for group, stem in (("prefix", "PREFIX"), ("ipv4", "V4"), ("ipv6", "V6")):
        extent = 0 if group == "prefix" else sizes["PREFIX_BYTES"]
        for name, width in layout[group]:
            if not re.fullmatch(r"[a-z][a-z_]*", name) or width not in (2, 4, 16):
                raise WasmAbiManifestError(f"invalid socket address field: {name}")
            key = name.upper() if group == "prefix" else f"{stem}_{name.upper()}"
            if key in offsets:
                raise WasmAbiManifestError(f"duplicate socket address field: {key}")
            offsets[key] = (extent, width)
            extent += width
        sizes[f"{stem}_BYTES"] = extent
    return sizes, offsets


def render_wasm_socket_abi_rs(data: dict) -> str:
    table = wasm_socket_constant_table(data)
    lines = [_header("//")]
    lines.extend(f"pub const {name}: i32 = {value};\n" for name, value in table.items())
    lines.append("pub const SOCKET_CONSTANTS: &[(&str, i64)] = &[\n")
    lines.extend(f'    ("{name}", {name} as i64),\n' for name in table)
    lines.extend(
        f'    ("{name}", crate::synthetic_errno::{name} as i64),\n'
        for name in resolver_error_table(data)
    )
    lines.append("];\n")
    options = [row for row in data["wasm_socket_constant"] if "option_level" in row]
    lines.append(
        "#[allow(non_camel_case_types)]\n#[derive(Clone, Copy, Debug, PartialEq, Eq)]\npub enum GuestSocketOption {\n"
    )
    lines.extend(f"    {row['name']},\n" for row in options)
    lines.append(
        "}\nimpl GuestSocketOption {\n    pub fn from_wire(level: i32, name: i32) -> Option<Self> {\n        match (level, name) {\n"
    )
    lines.extend(
        f"            ({row['option_level']}, {row['name']}) => Some(Self::{row['name']}),\n"
        for row in options
    )
    lines.append("            _ => None,\n        }\n    }\n}\n")
    for kind, typename, flags in (
        ("address_family", "GuestAddressFamily", False),
        ("socket_type", "GuestSocketType", False),
        ("protocol", "GuestProtocol", False),
        ("shutdown", "GuestShutdown", False),
        ("message_flag", "GuestMessageFlag", True),
        ("message_result_flag", "GuestMessageResultFlag", True),
        ("resolver_flag", "GuestResolverFlag", True),
    ):
        rows = [row for row in data["wasm_socket_constant"] if row["kind"] == kind]
        lines.append(
            f"#[allow(non_camel_case_types)]\n#[derive(Clone, Copy, Debug, PartialEq, Eq)]\n#[repr(i32)]\npub enum {typename} {{\n"
        )
        lines.extend(f"    {row['name']} = {row['value']},\n" for row in rows)
        lines.append(
            f"}}\nimpl {typename} {{\n    pub const fn code(self) -> i32 {{ self as i32 }}\n"
        )
        if not flags or kind == "message_result_flag":
            variants = ", ".join(f"Self::{row['name']}" for row in rows)
            lines.append(f"    pub const ALL: [Self; {len(rows)}] = [{variants}];\n")
        if flags:
            known = 0
            for row in rows:
                known |= row["value"]
            variants = ", ".join(f"Self::{row['name']}" for row in rows)
            lines.append(
                f"    pub fn from_bits(bits: i32) -> Option<impl Iterator<Item=Self>> {{\n        if bits & !{known} != 0 {{ return None; }}\n        Some([{variants}].into_iter().filter(move |flag| bits & flag.code() != 0))\n    }}\n"
            )
        else:
            lines.append(
                "    pub fn from_wire(value: i32) -> Option<Self> {\n        match value {\n"
            )
            lines.extend(
                f"            {row['name']} => Some(Self::{row['name']}),\n"
                for row in rows
            )
            lines.append("            _ => None,\n        }\n    }\n")
        lines.append("}\n")
    sizes, offsets = socket_address_geometry(data)
    lines.append("mod wire {\n")
    for name, value in sizes.items():
        lines.append(f"    pub(super) const {name}: usize = {value};\n")
    for name, (offset, width) in offsets.items():
        lines.append(
            f"    pub(super) const {name}: super::WireField<{width}> = super::WireField({offset});\n"
        )
    lines.append("}\n")
    return "".join(lines)


def render_js_socket_abi(data: dict) -> str:
    table = wasm_socket_constant_table(data)
    sizes, offsets = socket_address_geometry(data)
    layout = sizes | {name: offset for name, (offset, _) in offsets.items()}
    payload = json.dumps({**table, "ADDRESS_LAYOUT": layout})
    options = [row for row in data["wasm_socket_constant"] if row["kind"] == "option"]
    condition = " || ".join(
        f"(level === {table[row['option_level']]} && name === {row['value']})"
        for row in options
    )
    return (
        _header("//") + "(function publishMoltSocketAbi(root, payload) {\n"
        "  Object.freeze(payload.ADDRESS_LAYOUT);\n"
        "  payload.isKnownOption = (level, name) => " + condition + ";\n"
        "  const authority = Object.freeze(payload);\n"
        "  if (typeof module === 'object' && module && module.exports) module.exports = authority;\n"
        "  root.MoltSocketAbi = authority;\n"
        "})(typeof globalThis !== 'undefined' ? globalThis : this, " + payload + ");\n"
    )


def render_outputs(data: dict) -> dict[Path, str]:
    """Render every output from a loaded manifest, bypassing the render cache."""
    outputs: dict[Path, str] = {}
    before, after = _stdlib_wire_source_parts(OUT_SYS_STDLIB, "STRUCT SEQUENCE ABI")
    struct_sequence = data["class_shaped_storage"]["struct_sequence"]
    struct_sequence_constants = [
        "# From runtime/runtime_abi.toml. Regenerate with tools/generators.py.",
        *(
            f"_STRUCTSEQ_{name.upper()} = {value}"
            for value, name in enumerate(struct_sequence["constructors"])
            if name != "stat"
        ),
        f"_STRUCT_TIME_VISIBLE = {len(struct_sequence['time_visible'])}",
        "_STRUCT_TIME_FIELDS = (",
        *(
            f'    "tm_{name}",'
            for name in struct_sequence["time_visible"] + struct_sequence["time_hidden"]
        ),
        ")",
    ]
    outputs[OUT_SYS_STDLIB] = (
        before + "\n".join(struct_sequence_constants) + "\n" + after
    )
    boxing = BoxedWord.from_manifest(data)
    outputs[OUT_INLINE_INT_RS] = render_rust_inline_int(boxing)
    outputs[OUT_BOXING_LEAN] = render_lean_boxing(boxing, lean_header_facts(data))
    outputs[OUT_OBJECT_LAYOUT_RS] = rustfmt_source(
        "// @generated by tools/gen_wasm_abi.py from runtime/runtime_abi.toml.\n\n"
        + render_rust_boxing(boxing)
        + "\n"
        + render_rust_header(data)
        + "\n"
        + render_rust_sequence_storage(data)
        + "\n"
        + render_rust_cell_storage(data)
        + "\n"
        + render_rust_inline_byte_storage(data)
        + "\n"
        + render_rust_complex_storage(data)
        + render_rust_marshal_wire(data)
        + "\n"
        + render_rust_memoryview_storage(data)
        + "\n"
        + render_rust_type_expression_storage(data)
        + "\n"
        + render_rust_context_trie_storage(data)
        + "\n"
        + render_rust_context_payload_storage(data)
        + "\n"
        + render_rust_dictionary_storage(data)
        + "\n"
        + render_rust_iterator_storage(data)
        + "\n"
        + render_rust_cached_iterator_storage(data)
        + "\n"
        + render_rust_namespace_storage(data)
        + "\n"
        + render_rust_class_shaped_storage(data)
        + "\n"
        + render_rust_native_descriptor_storage(data)
        + "\n"
        + render_rust_wrapper_storage(data)
        + "\n"
        + render_rust_buffer2d_layout(data)
        + "\n"
        + render_rust_registry_records(data)
        + "\n"
        + render_rust_registry_policy(data)
        + "\n"
        + render_rust_class_storage(data)
        + "\n"
        + render_rust_class_layout_policy(data)
        + "\n"
        + render_rust_builtin_type_tags(data)
        + "\n"
        + render_rust_type_parameter_kinds(data)
        + "\n"
        + render_rust_method_site_storage(data)
        + "\n"
        + render_rust_allocation_layout(data)
        + "\n"
        + render_rust_gc_layout(data)
        + "\n"
        + render_rust_thread_record(data)
        + "\n"
        + render_rust_frame_record(data)
        + "\n"
        + render_rust_frame_bindings(data)
        + "\n"
        + render_rust_activation_layout(data)
        + "\n"
        + render_rust_function_payload(data)
        + "\n"
        + render_rust_code_payload(data)
        + "\n"
        + render_rust_c_heap_header(data)
        + "\n"
        + render_rust_cpython_refcount(data)
        + "\n"
        + render_rust_cpython_long(data)
        + "\n"
        + render_rust_tee_storage(data)
        + "\n"
        + render_rust_traceback_payload(data)
        + "\n"
        + render_rust_object_identity(data),
        label=OUT_OBJECT_LAYOUT_RS.name,
    )
    declaration = compiled_declaration.declaration_schema(data)
    outputs[OUT_DECLARATION_PY] = ruff_format_source(
        compiled_declaration.render_python(declaration), path=OUT_DECLARATION_PY
    )
    outputs[OUT_DECLARATION_RS] = rustfmt_source(
        compiled_declaration.render_rust(declaration), label=OUT_DECLARATION_RS.name
    )
    outputs[OUT_COMPILER_DECLARATION_RS] = rustfmt_source(
        compiled_declaration.render_rust_producer(declaration),
        label=OUT_COMPILER_DECLARATION_RS.name,
    )
    outputs[OUT_RUNTIME_CALLABLES_RS] = render_runtime_callables_rs(data)
    outputs[OUT_RUNTIME_CALLABLE_KEYS_RS] = render_runtime_callable_keys_rs(data)
    outputs[OUT_RUNTIME_CALLABLE_ABI_RS] = rustfmt_source(
        render_runtime_callable_abi_rs(data), label="runtime_callable_abi_generated.rs"
    )
    outputs[OUT_RUNTIME_FN_RS] = rustfmt_source(
        render_runtime_fn_rs(data), label="runtime_fn_generated.rs"
    )
    outputs[OUT_PYTHON_BUILTIN_CALLABLES_RS] = rustfmt_source(
        render_python_builtin_callables_rs(data),
        label="python_builtin_callables_generated.rs",
    )
    outputs[OUT_CLASS_SIGNATURES_RS] = rustfmt_source(
        render_class_signatures_runtime(_builtin_class_signatures()),
        label="class_signatures_generated.rs",
    )
    outputs[OUT_WASM_FACTS_EXECUTION_MANIFEST_RS] = rustfmt_source(
        _render_rs_execution_manifest(data),
        label="execution_manifest_generated.rs",
    )
    outputs[ROOT / "runtime/molt-codegen-abi/src/attached_context_generated.rs"] = (
        rustfmt_source(
            render_context_storage(data) + render_physical_symbol_macro(data),
            label="attached_context_generated.rs",
        )
    )
    outputs.update(
        rustfmt_sources(
            render_attached_entries(data, ROOT), label="attached runtime entries"
        )
    )
    outputs[OUT_PY] = (
        render_py(data)
        + render_python_context_abi(data)
        + render_python_builtin_type_tags(data)
        + render_python_generator_control(data)
        + render_python_registry_policy(data)
        + render_python_object_identity(data)
    )
    outputs[OUT_JS_ABI] = render_js_abi(data)
    outputs[OUT_JS_EXECUTION_ABI] = render_js_execution_abi(data, boxing)
    outputs[OUT_JS_WASI_ERRNO] = render_js_wasi_errno(data)
    outputs[OUT_SYNTHETIC_ERRNO_RS] = rustfmt_source(
        render_synthetic_errno_rs(data), label="synthetic_errno_generated.rs"
    )
    outputs[OUT_JS_SYNTHETIC_ERRNO] = render_js_synthetic_errno(data)
    native_names = list(
        dict.fromkeys(
            [row["name"] for row in data["synthetic_errno"]]
            + [
                row["windows_socket_name"]
                for row in data["synthetic_errno"]
                if "windows_socket_name" in row
            ]
            + [row["name"] for row in data["resolver_error"]]
        )
    )
    outputs[OUT_NATIVE_ERROR_NAMES_RS] = rustfmt_source(
        _header("//")
        + "pub const NATIVE_ERROR_NAMES: &[&str] = &[\n"
        + "".join(f'    "{name}",\n' for name in native_names)
        + "];\n",
        label="native_error_names_generated.rs",
    )
    outputs[OUT_WASM_SOCKET_ABI_RS] = rustfmt_source(
        render_wasm_socket_abi_rs(data), label="wasm_socket_abi_generated.rs"
    )
    outputs[OUT_JS_SOCKET_ABI] = render_js_socket_abi(data)
    outputs[OUT_ALLOWED_IMPORTS] = render_allowed_imports(data)
    return outputs


def _stale_generated_files() -> list[Path]:
    """Retired outputs that still exist: removed includes and attached
    entries the renderer no longer produces."""
    stale = [path for path in REMOVED_GENERATED_FILES if path.exists()]
    expected_attached = set(_attached_entry_output_paths())
    stale.extend(
        path
        for path in ROOT.glob("runtime/*/src/attached_exports_generated/**/*.rs")
        if path not in expected_attached
    )
    return stale


def generated_outputs() -> dict[Path, str]:
    """Each output path mapped to its exact generated text.

    Rendering is memoized in a cache keyed by the content of every generator
    input plus the Python and rustfmt versions, so an unchanged tree renders
    without re-deriving the projections. A retired output is part of the
    authority: rendering raises while one exists, so ``--check`` and
    ``--write`` both fail closed naming the files to delete.
    """
    stale = _stale_generated_files()
    if stale:
        raise RuntimeError(
            "delete generated files that tools/gen_wasm_abi.py no longer "
            "renders: " + ", ".join(display_path(path) for path in stale)
        )
    cache_key = _render_cache_key(rustfmt_version())
    outputs = _load_render_cache(cache_key)
    if outputs is None:
        outputs = render_outputs(load_manifest())
        _store_render_cache(cache_key, outputs)
    return outputs


def main(argv: list[str] | None = None) -> int:
    return generator_main(generated_outputs, argv, description=__doc__)


if __name__ == "__main__":
    raise SystemExit(main())
