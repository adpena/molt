#!/usr/bin/env python3
"""Project the shared Python 3.15 C and Rust layouts.

Python's records and the target facts shared by the C shim live in
`runtime/runtime_abi.toml`. Each migrated family emits both declarations and
geometry checks. Both C transports include the same generated layouts.

For families still declared in `runtime/molt-cpython-abi/src/abi_types.rs`, parse
the Rust repr(C) fields and emit assertions checked by the C compiler. Layout
models account for ILP32, LP64 and LLP64 pointer widths, alignment and C long.

Run through `tools/generators.py check` or `tools/generators.py write`.
"""

from __future__ import annotations

from hashlib import sha256
import re
import tomllib
from dataclasses import dataclass
from pathlib import Path
import json

import sys

_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)

from tools.generator_io import generator_main, rustfmt_source  # noqa: E402
from tools.gen_exception_kinds import load_table as load_exception_table  # noqa: E402
from tools.wasm_abi_gen.object_layout import (  # noqa: E402
    render_c_heap_header,
    render_c_cpython_long,
    render_c_cpython_refcount,
)

REPO_ROOT = Path(__file__).resolve().parents[1]
AUTHORITY_RS = REPO_ROOT / "runtime/molt-cpython-abi/src/abi_types.rs"
C_HEADER = REPO_ROOT / "runtime/molt-cpython-abi/include/Python.h"
GENERATED_H = (
    REPO_ROOT / "runtime/molt-cpython-abi/include/_molt_abi_layout.generated.h"
)

TYPE_LAYOUT_H = REPO_ROOT / "include/molt/shared/_molt_type_layout.generated.h"
C_TYPE_ABI_H = REPO_ROOT / "include/molt/shared/_type_abi.h"
RUST_TYPE_ABI_LAYOUT = (
    REPO_ROOT / "runtime/molt-cpython-abi/src/type_layout_generated.rs"
)
C_HEAP_LAYOUT_H = REPO_ROOT / "include/molt/shared/_molt_c_heap.generated.h"
C_VIEW_LAYOUT_H = REPO_ROOT / "include/molt/shared/_molt_cpython_refcount.generated.h"
C_LONG_LAYOUT_H = REPO_ROOT / "include/molt/shared/_molt_cpython_long.generated.h"
C_SCALAR_LAYOUT_H = REPO_ROOT / "include/molt/shared/_numeric_scalar_abi.h"
C_SOURCE_RECORDS_H = (
    REPO_ROOT / "include/molt/shared/_molt_cpython_source_records.generated.h"
)
C_GIL_STATE_H = REPO_ROOT / "include/molt/shared/_gil_state_abi.h"
RUST_SCALAR_LAYOUT = (
    REPO_ROOT / "runtime/molt-cpython-abi/src/scalar_layout_generated.rs"
)
RUST_HOOK_LAYOUT = (
    REPO_ROOT / "runtime/molt-cpython-abi/src/runtime_hooks_layout_generated.rs"
)
RUST_RICH_COMPARE = REPO_ROOT / "runtime/molt-scalar/src/rich_compare_generated.rs"
C_INSPECTION_LAYOUT_H = (
    REPO_ROOT / "include/molt/shared/_molt_cpython_inspection.generated.h"
)
RUST_INSPECTION_LAYOUT = (
    REPO_ROOT / "runtime/molt-cpython-abi/src/inspection_layout_generated.rs"
)
C_UNICODE_LAYOUT_H = REPO_ROOT / "include/molt/shared/_molt_cpython_unicode.generated.h"
RUST_UNICODE_LAYOUT = (
    REPO_ROOT / "runtime/molt-cpython-abi/src/unicode_layout_generated.rs"
)
C_SEQUENCE_LAYOUT_H = REPO_ROOT / "include/molt/shared/_sequence_abi.h"
RUST_SEQUENCE_LAYOUT = (
    REPO_ROOT / "runtime/molt-cpython-abi/src/sequence_layout_generated.rs"
)
C_CALLABLE_LAYOUT_H = REPO_ROOT / "include/molt/shared/_cfunction_abi.h"
RUST_CALLABLE_LAYOUT = (
    REPO_ROOT / "runtime/molt-cpython-abi/src/callable_layout_generated.rs"
)
C_BYTEARRAY_LAYOUT_H = (
    REPO_ROOT / "include/molt/shared/_molt_cpython_bytearray.generated.h"
)
RUST_BYTEARRAY_LAYOUT = (
    REPO_ROOT / "runtime/molt-cpython-abi/src/bytearray_layout_generated.rs"
)
C_DICTIONARY_LAYOUT_H = REPO_ROOT / "include/molt/shared/_molt_cpython_dict.generated.h"
RUST_DICTIONARY_LAYOUT = (
    REPO_ROOT / "runtime/molt-cpython-abi/src/dict_layout_generated.rs"
)
C_EXCEPTION_LAYOUT_H = (
    REPO_ROOT / "include/molt/shared/_molt_cpython_exceptions.generated.h"
)
RUST_EXCEPTION_LAYOUT = (
    REPO_ROOT / "runtime/molt-cpython-abi/src/exception_layout_generated.rs"
)
C_DESCRIPTOR_LAYOUT_H = REPO_ROOT / "include/molt/shared/_descriptor_abi.h"
RUST_DESCRIPTOR_LAYOUT = (
    REPO_ROOT / "runtime/molt-cpython-abi/src/descriptor_layout_generated.rs"
)
C_MODULE_LAYOUT_H = REPO_ROOT / "include/molt/shared/_module_definition_abi.h"
RUST_MODULE_LAYOUT = (
    REPO_ROOT / "runtime/molt-cpython-abi/src/module_layout_generated.rs"
)
C_TYPE_SPEC_LAYOUT_H = REPO_ROOT / "include/molt/shared/_type_spec_abi.h"
RUST_TYPE_SPEC_LAYOUT = (
    REPO_ROOT / "runtime/molt-cpython-abi/src/type_spec_layout_generated.rs"
)
RUST_BRIDGE_KINDS = REPO_ROOT / "runtime/molt-cpython-abi/src/bridge_kind_generated.rs"
C_BUFFER_LAYOUT_H = REPO_ROOT / "include/molt/shared/_buffer_abi.h"
C_MOLT_BUFFER_LAYOUT_H = REPO_ROOT / "include/molt/shared/_molt_buffer_view.generated.h"
RUST_BUFFER_LAYOUT = (
    REPO_ROOT / "runtime/molt-cpython-abi/src/buffer_layout_generated.rs"
)
C_CAPSULE_LAYOUT_H = REPO_ROOT / "include/molt/shared/_molt_capsule_abi.generated.h"
C_DATETIME_LAYOUT_H = REPO_ROOT / "include/molt/shared/_molt_datetime_abi.generated.h"
RUST_CAPSULE_LAYOUT = (
    REPO_ROOT / "runtime/molt-cpython-abi/src/capsule_layout_generated.rs"
)
PYTHON_C_API_IMPORTS = REPO_ROOT / "src/molt/c_api_imports_generated.py"
C_THREAD_STATE_H = (
    REPO_ROOT / "include/molt/shared/_molt_cpython_thread_state.generated.h"
)
RUST_THREAD_STATE = (
    REPO_ROOT / "runtime/molt-cpython-abi/src/thread_state_layout_generated.rs"
)
ABI_MANIFEST = REPO_ROOT / "runtime/runtime_abi.toml"

# Complete type shell and its by-value protocol allocation dependencies.
TYPE_LAYOUT_STRUCTS = (
    "PyObjectIndexPair",
    "PyTypeObject",
    "PyHeapTypeObject",
    "PyNumberMethods",
    "PySequenceMethods",
    "PyMappingMethods",
    "PyAsyncMethods",
    "PyBufferProcs",
    "SpecializationCache",
)

GENERATED_BANNER = "GENERATED by tools/gen_cpython_abi_layout.py — DO NOT EDIT."


# ─────────────────────────────────────────────────────────────────────────────
# Field-category lattice
# ─────────────────────────────────────────────────────────────────────────────
PTR = "ptr8"
WORD = "word8"
LONG = "long"
I32 = "i32"
I16 = "i16"
I64 = "i64"
BYTE = "byte1"
F64 = "f64"


@dataclass(frozen=True)
class Field:
    name: str
    category: str  # one of the scalars above, or "embed:<Name>", or "arr:<n>x<cat>"
    cfg: str | None = None


@dataclass(frozen=True)
class Struct:
    name: str
    fields: tuple[Field, ...]


class LayoutError(RuntimeError):
    pass


# ─────────────────────────────────────────────────────────────────────────────
# Rust #[repr(C)] authority parser (brace-aware, multi-line-field safe)
# ─────────────────────────────────────────────────────────────────────────────
def _rust_field_category(ty: str) -> str:
    ty = ty.strip().rstrip(",").strip()
    # Pointers and Option<fn> / fn pointers follow the selected target width.
    if (
        ty.startswith("*mut")
        or ty.startswith("*const")
        or ty.startswith("Option<")
        or 'extern "C" fn' in ty
        or ty.endswith("Func")
        or ty in {"getter", "setter", "PyWrapperCallback", "ModuleSlotValue"}
    ):
        return PTR
    if ty in {
        "Py_ssize_t",
        "Py_hash_t",
        "Py_uhash_t",
        "isize",
        "usize",
        "CObjectRefcount",
        "CLongTag",
        "AtomicIsize",
        "AtomicUsize",
    }:
        return WORD
    if ty in {"c_long", "c_ulong"}:
        return LONG
    if ty in {
        "c_int",
        "c_uint",
        "i32",
        "u32",
        "CLongDigit",
        "CThreadAttachment",
        "CUnicodeState",
        "MemberType",
        "MemberFlags",
        "ModuleSlotCode",
        "TypeSlotCode",
    }:
        return I32
    if ty in {"i16", "u16"}:
        return I16
    if ty in {"i64", "u64"}:
        return I64
    if ty in {"c_char", "u8", "i8", "bool"}:
        return BYTE
    if ty in {"c_double", "f64"}:
        return F64
    # Fixed array: [u8; 10], [c_char; 1], [u32; 1]
    m = re.match(r"\[\s*(.+?)\s*;\s*(\d+)\s*\]", ty)
    if m:
        inner = _rust_field_category(m.group(1))
        return f"arr:{m.group(2)}x{inner}"
    # Bare identifier -> embedded struct value (e.g. PyObject, PyVarObject, Py_complex).
    if re.match(r"^[A-Za-z_][A-Za-z0-9_]*$", ty):
        return f"embed:{ty}"
    raise LayoutError(f"unclassifiable Rust field type: {ty!r}")


def parse_rust_authority(text: str) -> dict[str, Struct]:
    out: dict[str, Struct] = {}
    lines = text.splitlines()
    record_start = re.compile(r"\s*pub(?:\(crate\))? struct (\w+)\s*\{")
    i = 0
    n = len(lines)
    while i < n:
        line = lines[i]
        if line.strip() == "#[repr(C)]":
            # Skip any intervening attributes / doc lines to the struct header.
            j = i + 1
            while j < n and not record_start.match(lines[j]):
                # Stop if we hit something that isn't an attribute/comment (e.g. a
                # repr(u8) enum, which we do not treat as a layout struct).
                s = lines[j].strip()
                if s and not (s.startswith("#[") or s.startswith("//")):
                    break
                j += 1
            if j < n:
                m = record_start.match(lines[j])
                if m:
                    name = m.group(1)
                    fields, end = _parse_rust_struct_body(lines, j)
                    out[name] = Struct(name, tuple(fields))
                    i = end + 1
                    continue
        i += 1
    return out


def _parse_rust_struct_body(
    lines: list[str], header_idx: int
) -> tuple[list[Field], int]:
    """Parse a ``pub struct Name {`` body starting at ``header_idx`` (the line with
    the opening brace). Returns (fields, index_of_closing_brace_line)."""
    depth = 0
    fields: list[Field] = []
    buf = ""
    i = header_idx
    started = False
    while i < len(lines):
        # Strip a whole-line comment / doc-comment before scanning, so a `///`
        # line inside the body never contaminates the accumulated field buffer.
        raw = lines[i]
        stripped = raw.lstrip()
        line = "" if stripped.startswith("//") else _strip_trailing_line_comment(raw)
        for ch in line:
            if ch == "{":
                depth += 1
                started = True
                continue
            if ch == "}":
                depth -= 1
                if depth == 0:
                    _flush_rust_field(buf, fields)
                    return fields, i
                continue
            if depth == 1:
                if ch == ",":
                    _flush_rust_field(buf, fields)
                    buf = ""
                else:
                    buf += ch
        if started and depth == 1:
            buf += " "  # newline within a multi-line field type
        i += 1
    raise LayoutError(f"unterminated struct body at line {header_idx}")


def _strip_trailing_line_comment(line: str) -> str:
    """Remove a `// ...` trailing comment but keep code before it. Naive but the
    abi_types.rs authority contains no `//` inside string/char literals in struct
    bodies, so a plain split is safe here."""
    idx = line.find("//")
    return line if idx < 0 else line[:idx]


def _flush_rust_field(buf: str, fields: list[Field]) -> None:
    frag = buf.strip()
    if not frag:
        return
    # Strip inline comments and retain target-conditional fields. The only
    # layout-affecting conditional in the CPython 3.12 authority is
    # PyOSErrorObject.winerror on Windows.
    frag = re.sub(r"//.*$", "", frag).strip()
    cfg = None
    cfg_match = re.match(r"#\[cfg\((\w+)\)\]\s*(.*)$", frag)
    if cfg_match:
        cfg, frag = cfg_match.groups()
        frag = frag.strip()
    if not frag or frag.startswith("#["):
        return
    m = re.match(r"pub(?:\(crate\))?\s+(\w+)\s*:\s*(.+)$", frag)
    if not m:
        return
    name, ty = m.group(1), m.group(2).strip()
    fields.append(Field(name, _rust_field_category(ty), cfg))


# ─────────────────────────────────────────────────────────────────────────────
# C header struct parser (for the SAME structs) — used to detect field-count /
# category drift at generation time and to know which structs to assert.
# ─────────────────────────────────────────────────────────────────────────────
# Maps the C struct definition name -> the Rust authority struct name. The C
# header spells several via `typedef struct { ... } Name;` or `struct _tag {..}`.
C_TO_RUST: dict[str, str] = {
    "_object": "PyObject",
    "PyVarObject": "PyVarObject",
    "_typeobject": "PyTypeObject",
    "PyMethodDef": "PyMethodDef",
    "PyGetSetDef": "PyGetSetDef",
    "PyMemberDef": "PyMemberDef",
    "PyModuleDef": "PyModuleDef",
    "PyModuleDef_Slot": "PyModuleDef_Slot",
    "Py_buffer": "Py_buffer",
    "PyMemoryViewObject": "PyMemoryViewObject",
    "PyDescrObject": "PyDescrObject",
    "PyMethodDescrObject": "PyMethodDescrObject",
    "PyGetSetDescrObject": "PyGetSetDescrObject",
    "PyMemberDescrObject": "PyMemberDescrObject",
    "wrapperbase": "PyWrapperBase",
    "PyWrapperDescrObject": "PyWrapperDescrObject",
    "PyMethodWrapperObject": "PyMethodWrapperObject",
    "PyTupleObject": "PyTupleObject",
    "PyStructSequence_Field": "PyStructSequence_Field",
    "PyStructSequence_Desc": "PyStructSequence_Desc",
    "PyListObject": "PyListObject",
    "PyBytesObject": "PyBytesObject",
    "PyByteArrayObject": "PyByteArrayObject",
    "PyFloatObject": "PyFloatObject",
    "PyComplexObject": "PyComplexObject",
    "PySliceObject": "PySliceObject",
    "PyCFunctionObject": "PyCFunctionObject",
    "PyMethodObject": "PyMethodObject",
    "Py_complex": "Py_complex",
    "PyLongObject": "PyLongObject",
    "PyBaseExceptionObject": "PyBaseExceptionObject",
    "PyBaseExceptionGroupObject": "PyBaseExceptionGroupObject",
    "PySyntaxErrorObject": "PySyntaxErrorObject",
    "PyImportErrorObject": "PyImportErrorObject",
    "PyUnicodeErrorObject": "PyUnicodeErrorObject",
    "PySystemExitObject": "PySystemExitObject",
    "PyOSErrorObject": "PyOSErrorObject",
    "PyStopIterationObject": "PyStopIterationObject",
    "PyNameErrorObject": "PyNameErrorObject",
    "PyAttributeErrorObject": "PyAttributeErrorObject",
}


# The set of Rust authority structs whose layout the C header depends on and that
# we emit _Static_assert parity for. These are the structs a standalone-linked C
# extension can allocate, index into, or embed — i.e. the memory-safety surface.
ASSERTED_STRUCTS: tuple[str, ...] = (
    "PyObject",
    "PyVarObject",
    "PyTypeObject",
    "PyGetSetDef",
    "PyMemberDef",
    "PyModuleDef",
    "PyModuleDef_Slot",
    "PyModuleDef_Base",
    "Py_buffer",
    "PyMemoryViewObject",
    "PyFloatObject",
    "PyComplexObject",
    "Py_complex",
    "PyLongObject",
    "PyLongValue",
    "PyCapsuleObject",
    "PyDescrObject",
    "PyMethodDescrObject",
    "PyGetSetDescrObject",
    "PyMemberDescrObject",
    "PyWrapperBase",
    "PyWrapperDescrObject",
    "PyMethodWrapperObject",
    "PySlice_Object" if False else "PyType_Slot",
    "PyType_Spec",
    "PyDateTime_Delta",
    "PyDateTime_Date",
    "PyDateTime_Time",
    "PyDateTime_DateTime",
    "PyBaseExceptionObject",
    "PyBaseExceptionGroupObject",
    "PySyntaxErrorObject",
    "PyImportErrorObject",
    "PyUnicodeErrorObject",
    "PySystemExitObject",
    "PyOSErrorObject",
    "PyStopIterationObject",
    "PyNameErrorObject",
    "PyAttributeErrorObject",
)


# ─────────────────────────────────────────────────────────────────────────────
# Emit
# ─────────────────────────────────────────────────────────────────────────────
def emit_header(
    authority: dict[str, Struct],
    *,
    type_shell: bool = False,
) -> str:
    out: list[str] = []
    ap = out.append
    ap("/*")
    ap(f" * {GENERATED_BANNER}")
    ap(" *")
    ap(" * CPython-ABI struct-layout parity assertions.")
    ap(" *")
    ap(" * The C compiler checks the sizes and field offsets computed from the")
    ap(" * generated Python 3.15 records in runtime/runtime_abi.toml and the remaining")
    ap(" * Rust repr(C) records in runtime/molt-cpython-abi/src/abi_types.rs.")
    ap(" * Regenerate through tools/generators.py write.")
    ap(" */")
    guard = (
        "MOLT_TYPE_LAYOUT_GENERATED_H" if type_shell else "MOLT_ABI_LAYOUT_GENERATED_H"
    )
    ap(f"#ifndef {guard}")
    ap(f"#define {guard}")
    ap("")
    ap("/* This file is included by <Python.h> AFTER the struct definitions. It uses")
    ap(" * the shared target C data model, stddef.h (offsetof) and the C11")
    ap(" * _Static_assert facility. */")
    ap("#include <stddef.h>")
    ap('#include "_c_data_model.h"' if type_shell else "#include <_c_data_model.h>")
    ap("")
    ap("#if defined(__STDC_VERSION__) && __STDC_VERSION__ >= 201112L")
    ap("#define _MOLT_ABI_SASSERT(cond, msg) _Static_assert((cond), msg)")
    ap("#else")
    ap("/* Pre-C11 fallback: negative-size array trick. */")
    ap("#define _MOLT_ABI_SASSERT(cond, msg) \\")
    ap("    typedef char _molt_abi_sassert_##__LINE__[(cond) ? 1 : -1]")
    ap("#endif")
    ap("")
    ap("/* Rust repr(C) is the struct authority; SIZEOF_VOID_P and SIZEOF_LONG")
    ap(" * select its ILP32, LLP64 or LP64 projection from the target C data model.")
    ap(" * Windows conditional fields are independent of scalar width. */")
    ap("")

    for rust_name in TYPE_LAYOUT_STRUCTS if type_shell else ASSERTED_STRUCTS:
        st = authority.get(rust_name)
        if st is None:
            raise LayoutError(
                f"ASSERTED_STRUCTS names {rust_name!r} but the Rust authority "
                f"{AUTHORITY_RS} has no #[repr(C)] struct by that name"
            )
        c_type = _c_type_expr(rust_name)
        if c_type is None:
            continue  # struct exists in Rust authority but has no C spelling to assert
        ap(f"/* {rust_name} */")

        def _emit_block(ptr_size: int, long_size: int, windows: bool) -> None:
            size, offsets = _compute_layout(
                rust_name, authority, ptr_size, windows, long_size
            )
            ap(
                f"_MOLT_ABI_SASSERT(sizeof({c_type}) == {size}u,"
                f' "layout drift: sizeof({c_type}) != {size} '
                f'(regenerate CPython ABI layouts)");'
            )
            for fname, off in offsets:
                if rust_name == "PyObject" and fname == "refcount":
                    for field, member in (
                        ("COUNT", "ob_refcnt"),
                        ("OVERFLOW", "ob_overflow"),
                        ("FLAGS", "ob_flags"),
                    ):
                        if ptr_size == 4 and field != "COUNT":
                            continue
                        ap(
                            f"_MOLT_ABI_SASSERT(offsetof(PyObject, {member})"
                            f" == {off}u + _MOLT_CPYTHON_{field}_OFFSET,"
                            f' "layout drift: offsetof(PyObject, {member})");'
                        )
                        ap(
                            f"_MOLT_ABI_SASSERT(sizeof(((PyObject *)0)->{member})"
                            f" == _MOLT_CPYTHON_{field}_WIDTH,"
                            f' "layout drift: width of PyObject.{member}");'
                        )
                    continue
                c_field = _c_field_name(rust_name, fname)
                if c_field is None:
                    continue
                ap(
                    f"_MOLT_ABI_SASSERT(offsetof({c_type}, {c_field}) == {off}u,"
                    f' "layout drift: offsetof({c_type}, {c_field}) != {off}");'
                )
            # Offsets alone can hide a wrong scalar type in alignment padding
            # (e.g. a 64-bit tp_version_tag before an 8-aligned pointer).
            for field in st.fields:
                if field.category not in (LONG, I32, I16):
                    continue
                c_field = _c_field_name(rust_name, field.name)
                if c_field is None:
                    continue
                width, _ = _cat_size_align(
                    field.category, authority, ptr_size, windows, long_size
                )
                ap(
                    f"_MOLT_ABI_SASSERT(sizeof((({c_type} *)0)->{c_field}) == {width}u,"
                    f' "layout drift: width of {c_type}.{c_field} != {width}");'
                )

        def _emit_target_model(windows: bool) -> None:
            ap("#if SIZEOF_VOID_P == 4")
            _emit_block(4, 4, windows)
            ap("#elif SIZEOF_LONG == 4")
            _emit_block(8, 4, windows)
            ap("#else")
            _emit_block(8, 8, windows)
            ap("#endif")

        has_windows_field = any(field.cfg == "windows" for field in st.fields)
        if has_windows_field:
            ap("#if defined(_WIN32) || defined(MS_WINDOWS)")
            _emit_target_model(True)
            ap("#else")
            _emit_target_model(False)
            ap("#endif")
        else:
            _emit_target_model(False)
        ap("")

    ap("#undef _MOLT_ABI_SASSERT")
    ap(f"#endif /* {guard} */")
    ap("")
    return "\n".join(out)


# repr(C) rules for supported native LP64/LLP64 and wasm32 ILP32 targets.
# C long is not a pointer-sized word. Both widths come from the shared target
# C data model at compile time; Windows only controls cfg(windows) fields.
_PTR_SIZE_LP64 = 8
_PTR_SIZE_ILP32 = 4


def _cat_size_align(
    cat: str,
    authority: dict[str, Struct],
    ptr_size: int,
    windows: bool = False,
    long_size: int | None = None,
) -> tuple[int, int]:
    if cat in (PTR, WORD):
        return ptr_size, ptr_size
    if cat == LONG:
        if long_size is None:
            raise LayoutError("C long layout requires an explicit target long width")
        return long_size, long_size
    if cat in (F64, I64):
        return 8, 8
    if cat == I32:
        return 4, 4
    if cat == I16:
        return 2, 2
    if cat == BYTE:
        return 1, 1
    if cat.startswith("embed:"):
        name = cat.split(":", 1)[1]
        sz, _ = _compute_layout(name, authority, ptr_size, windows, long_size)
        al = _struct_align(name, authority, ptr_size, windows, long_size)
        return sz, al
    if cat.startswith("arr:"):
        # arr:<n>x<innercat>
        m = re.match(r"arr:(\d+)x(.+)", cat)
        assert m, cat
        n = int(m.group(1))
        isz, ial = _cat_size_align(m.group(2), authority, ptr_size, windows, long_size)
        return isz * n, ial
    if cat == "Py_complex":
        return 16, 8
    raise LayoutError(f"no size for category {cat!r}")


def _struct_align(
    name: str,
    authority: dict[str, Struct],
    ptr_size: int,
    windows: bool = False,
    long_size: int | None = None,
) -> int:
    st = authority[name]
    al = 1
    for f in st.fields:
        if f.cfg == "windows" and not windows:
            continue
        _, fa = _cat_size_align(f.category, authority, ptr_size, windows, long_size)
        al = max(al, fa)
    return al


def _compute_layout(
    name: str,
    authority: dict[str, Struct],
    ptr_size: int,
    windows: bool = False,
    long_size: int | None = None,
) -> tuple[int, list[tuple[str, int]]]:
    """Return (sizeof, [(field, offset)]) for a repr(C) struct under the given
    pointer-width model, flattening embedded struct fields so offsets are relative
    to the outer struct (matching C offsetof of the flattened field name where the
    C header flattens, e.g. ob_base)."""
    st = authority[name]
    offset = 0
    struct_align = 1
    out: list[tuple[str, int]] = []
    for f in st.fields:
        if f.cfg == "windows" and not windows:
            continue
        fsz, fal = _cat_size_align(f.category, authority, ptr_size, windows, long_size)
        struct_align = max(struct_align, fal)
        # align
        if offset % fal != 0:
            offset += fal - (offset % fal)
        out.append((f.name, offset))
        offset += fsz
    # tail padding to struct alignment
    if struct_align and offset % struct_align != 0:
        offset += struct_align - (offset % struct_align)
    return offset, out


# ─────────────────────────────────────────────────────────────────────────────
# Rust struct name -> C type expression / field name used in offsetof.
# The C header flattens ob_base (PyObject/PyVarObject) into inline fields via the
# PyObject_HEAD macro, so we only assert the FLAT scalar fields that have a stable
# C spelling. Embedded-struct fields are asserted through their own struct's block.
# ─────────────────────────────────────────────────────────────────────────────
_C_TYPE_EXPR: dict[str, str | None] = {
    "PyObjectIndexPair": "_PyObjectIndexPair",
    "PyObject": "PyObject",
    "PyVarObject": "PyVarObject",
    "PyTypeObject": "PyTypeObject",
    "PyHeapTypeObject": "PyHeapTypeObject",
    "PyNumberMethods": "PyNumberMethods",
    "PySequenceMethods": "PySequenceMethods",
    "PyMappingMethods": "PyMappingMethods",
    "PyAsyncMethods": "PyAsyncMethods",
    "PyBufferProcs": "PyBufferProcs",
    "SpecializationCache": "struct _specialization_cache",
    "PyMethodDef": "PyMethodDef",
    "PyGetSetDef": "PyGetSetDef",
    "PyMemberDef": "PyMemberDef",
    "PyModuleDef": "PyModuleDef",
    "PyModuleDef_Slot": "PyModuleDef_Slot",
    "PyModuleDef_Base": "PyModuleDef_Base",
    "Py_buffer": "Py_buffer",
    "PyMemoryViewObject": "PyMemoryViewObject",
    "PyTupleObject": "PyTupleObject",
    "PyStructSequence_Field": "PyStructSequence_Field",
    "PyStructSequence_Desc": "PyStructSequence_Desc",
    "PyListObject": "PyListObject",
    "PyBytesObject": "PyBytesObject",
    "PyByteArrayObject": "PyByteArrayObject",
    "PyFloatObject": "PyFloatObject",
    "PyComplexObject": "PyComplexObject",
    "Py_complex": "Py_complex",
    "PySliceObject": "PySliceObject",
    "PyCFunctionObject": "PyCFunctionObject",
    "PyMethodObject": "PyMethodObject",
    "PyLongObject": "PyLongObject",
    "PyLongValue": "_PyLongValue",
    "PyCapsuleObject": None,  # asserted only if C spelling present; see resolve
    "PyDescrObject": "PyDescrObject",
    "PyMethodDescrObject": "PyMethodDescrObject",
    "PyGetSetDescrObject": "PyGetSetDescrObject",
    "PyMemberDescrObject": "PyMemberDescrObject",
    "PyWrapperBase": "struct wrapperbase",
    "PyWrapperDescrObject": "PyWrapperDescrObject",
    "PyMethodWrapperObject": "PyMethodWrapperObject",
    "PyType_Slot": "PyType_Slot",
    "PyType_Spec": "PyType_Spec",
    "PyDateTime_Delta": None,
    "PyDateTime_Date": None,
    "PyDateTime_Time": None,
    "PyDateTime_DateTime": None,
    "PyBaseExceptionObject": "PyBaseExceptionObject",
    "PyBaseExceptionGroupObject": "PyBaseExceptionGroupObject",
    "PySyntaxErrorObject": "PySyntaxErrorObject",
    "PyImportErrorObject": "PyImportErrorObject",
    "PyUnicodeErrorObject": "PyUnicodeErrorObject",
    "PySystemExitObject": "PySystemExitObject",
    "PyOSErrorObject": "PyOSErrorObject",
    "PyStopIterationObject": "PyStopIterationObject",
    "PyNameErrorObject": "PyNameErrorObject",
    "PyAttributeErrorObject": "PyAttributeErrorObject",
}


def _c_type_expr(rust_name: str) -> str | None:
    return _C_TYPE_EXPR.get(rust_name)


# For flattened heads, the Rust `ob_base` field name has no direct C offsetof
# target (C flattens it). We assert the leading scalar of the flattened head
# (ob_refcnt at offset 0) implicitly via sizeof + the first real field. To keep
# offsets meaningful and stable, we suppress offsetof on embedded-struct fields
# and on fields whose C name differs; sizeof parity + scalar-field offsets give
# the byte-layout proof.
_SUPPRESS_OFFSETOF_FIELDS: dict[str, set[str]] = {
    # ob_base is flattened in C (PyObject_HEAD / PyObject_VAR_HEAD) — no such field.
    "*": {"ob_base", "d_common", "m_base", "func"},
    "PyBaseExceptionGroupObject": {"base"},
    "PySyntaxErrorObject": {"base"},
    "PyImportErrorObject": {"base"},
    "PyUnicodeErrorObject": {"base"},
    "PySystemExitObject": {"base"},
    "PyOSErrorObject": {"base"},
    "PyStopIterationObject": {"base"},
    "PyNameErrorObject": {"base"},
    "PyAttributeErrorObject": {"base"},
}


def _c_field_name(rust_name: str, field: str) -> str | None:
    if field in _SUPPRESS_OFFSETOF_FIELDS.get("*", set()):
        return None
    if field in _SUPPRESS_OFFSETOF_FIELDS.get(rust_name, set()):
        return None
    # Rust uses `type_` for the C `type` keyword clash in PyMemberDef.
    if rust_name == "PyMemberDef" and field == "type_":
        return "type"
    # Rust `_co_firsttraceable` etc. match the C names verbatim otherwise.
    return field


# ─────────────────────────────────────────────────────────────────────────────
# CLI
# ─────────────────────────────────────────────────────────────────────────────
def _render_scalar_layout(data: dict) -> tuple[str, str]:
    layout = data["cpython_scalar"]
    records = layout["records"]
    carriers = {
        "c_refcount": ("CObjectRefcount", "_MOLT_CPYTHON_REFCNT_PREFIX"),
        "type_pointer": ("*mut PyTypeObject", "PyTypeObject *{name};"),
        "object_head": ("PyObject", "PyObject_HEAD"),
        "ssize": ("Py_ssize_t", "Py_ssize_t {name};"),
        "long_tag": ("CLongTag", "uintptr_t {name};"),
        "digit_tail": ("[CLongDigit; 1]", "digit {name}[1];"),
        "long_value": ("PyLongValue", "_PyLongValue {name};"),
        "double": ("c_double", "double {name};"),
        "complex_pair": ("Py_complex", "Py_complex {name};"),
    }
    c = [
        f"/* {GENERATED_BANNER} Source: runtime/runtime_abi.toml. */",
        "#ifndef MOLT_NUMERIC_SCALAR_ABI_H",
        "#define MOLT_NUMERIC_SCALAR_ABI_H",
        "",
        "#ifdef Py_GIL_DISABLED",
        '#error "Molt C headers do not support the CPython free-threaded object layout (Py_GIL_DISABLED)"',
        "#endif",
        "#ifdef Py_TRACE_REFS",
        '#error "Molt C headers do not support the CPython trace-reference object layout (Py_TRACE_REFS)"',
        "#endif",
        "",
        "typedef struct _object PyObject;",
        "typedef struct _typeobject PyTypeObject;",
        "typedef struct _longobject PyLongObject;",
        "",
        '#include "_molt_cpython_refcount.generated.h"',
        '#include "_molt_cpython_long.generated.h"',
    ]
    rust = [f"// {GENERATED_BANNER} Source: runtime/runtime_abi.toml."]
    for field, rust_name, c_name in (
        ("module_api_version", "C_PYTHON_MODULE_API_VERSION", "PYTHON_API_VERSION"),
        ("converter_cleanup", "C_PARSE_CONVERTER_CLEANUP", "Py_CLEANUP_SUPPORTED"),
        ("print_raw", "C_PRINT_RAW", "Py_PRINT_RAW"),
    ):
        value = layout[field]
        c.append(f"#define {c_name} {value}")
        rust.append(f"pub const {rust_name}: c_int = {value};")
    for _, name, code in layout["comparison_codes"]:
        c.append(f"#define {name} {code}")
    heads = {"PyObject": "PyObject_HEAD", "PyVarObject": "PyObject_VAR_HEAD"}
    c_tags = {"PyObject": "_object", "PyLongObject": "_longobject"}
    for name, fields in records.items():
        rust.extend(["", "#[repr(C)]"])
        if name == "Py_complex":
            rust.extend(
                [
                    "#[allow(non_camel_case_types)]",
                    "#[derive(Clone, Copy, Debug, PartialEq)]",
                ]
            )
        rust.append(f"pub struct {name} {{")
        declarations = []
        for field, carrier in fields:
            rust_type, c_field = carriers[carrier]
            rust.append(f"    pub {field}: {rust_type},")
            declarations.append(c_field.format(name=field))
        rust.append("}")
        if head := heads.get(name):
            c.extend(
                [
                    "",
                    f"#ifndef {head}",
                    f"#define {head} " + " ".join(declarations),
                    "#endif",
                ]
            )
            declarations = [head]
        if tag := c_tags.get(name):
            opening, closing = f"struct {tag} {{", "};"
        else:
            alias = "_PyLongValue" if name == "PyLongValue" else name
            opening, closing = "typedef struct {", f"}} {alias};"
        c.extend(["", opening, *("    " + field for field in declarations), closing])
    c.extend(["", "#endif /* MOLT_NUMERIC_SCALAR_ABI_H */", ""])
    rust.extend(_render_native_gc_edge(layout["gc_edge"]))
    return "\n".join(rust) + "\n", "\n".join(c)


def _render_native_gc_edge(layout: dict) -> list[str]:
    tags = layout["tags"]
    if (
        set(tags) != {"ManagedHandle", "NativePointer"}
        or any(not 0 <= code < 256 for code in tags.values())
        or len(set(tags.values())) != len(tags)
    ):
        raise LayoutError("invalid native GC edge tags")
    tag_bytes = layout["tag_bytes"]
    reserved_bytes = layout["reserved_bytes"]
    payload_bytes = layout["payload_bytes"]
    payload_offset = tag_bytes + reserved_bytes
    if tag_bytes != 1 or payload_bytes != 8 or payload_offset % payload_bytes:
        raise LayoutError("invalid native GC edge carrier")
    return [
        "",
        "#[repr(u8)]",
        "enum NativeGcEdgeTag {",
        *(f"    {name} = {code}," for name, code in tags.items()),
        "}",
        "",
        "/// Rust-owned mixed collector edge with its payload in the admitted domain.",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "pub enum NativeGcEdge {",
        "    ManagedHandle(u64),",
        "    NativePointer(std::ptr::NonNull<PyObject>),",
        "}",
        "",
        "/// Physical carrier used only at the mixed collector callback boundary.",
        "#[repr(C)]",
        "#[derive(Clone, Copy)]",
        "pub struct NativeGcEdgeWire {",
        "    tag: u8,",
        f"    reserved: [u8; {reserved_bytes}],",
        "    payload: u64,",
        "}",
        "",
        "const _: () = {",
        f"    assert!(std::mem::size_of::<NativeGcEdgeWire>() == {payload_offset + payload_bytes});",
        f"    assert!(std::mem::offset_of!(NativeGcEdgeWire, payload) == {payload_offset});",
        "};",
        "",
        "impl NativeGcEdgeWire {",
        "    pub fn encode(edge: NativeGcEdge) -> Self {",
        "        let (tag, payload) = match edge {",
        "            NativeGcEdge::ManagedHandle(bits) => (NativeGcEdgeTag::ManagedHandle, bits),",
        "            NativeGcEdge::NativePointer(ptr) => (",
        "                NativeGcEdgeTag::NativePointer, ptr.as_ptr().expose_provenance() as u64,",
        "            ),",
        "        };",
        f"        Self {{ tag: tag as u8, reserved: [0; {reserved_bytes}], payload }}",
        "    }",
        "",
        "    pub fn decode(self) -> Option<NativeGcEdge> {",
        "        match self.tag {",
        "            tag if tag == NativeGcEdgeTag::ManagedHandle as u8 => {",
        "                Some(NativeGcEdge::ManagedHandle(self.payload))",
        "            }",
        "            tag if tag == NativeGcEdgeTag::NativePointer as u8 => {",
        "                let addr = usize::try_from(self.payload).ok()?;",
        "                std::ptr::NonNull::new(std::ptr::with_exposed_provenance_mut(addr))",
        "                    .map(NativeGcEdge::NativePointer)",
        "            }",
        "            _ => None,",
        "        }",
        "    }",
        "}",
    ]


def _render_rich_compare(data: dict) -> str:
    rows = data["cpython_scalar"]["comparison_codes"]
    if len({code for _, _, code in rows}) != len(rows):
        raise LayoutError("duplicate CPython rich-compare opcode")
    return "\n".join(
        [
            "// @generated by tools/gen_cpython_abi_layout.py from runtime/runtime_abi.toml.",
            "",
            "#[repr(i32)]",
            "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
            "pub enum RichCompareOp {",
            *(f"    {variant} = {code}," for variant, _, code in rows),
            "}",
            "",
            "impl RichCompareOp {",
            "    pub const fn from_i32(value: i32) -> Option<Self> {",
            "        match value {",
            *(
                f"            code if code == Self::{variant} as i32 => Some(Self::{variant}),"
                for variant, _, _ in rows
            ),
            "            _ => None,",
            "        }",
            "    }",
            "}",
            "",
        ]
    )


def _render_type_layout(data: dict) -> tuple[str, str]:
    layout = data["cpython_type"]
    types = {
        "object": ("*mut PyObject", "PyObject *"),
        "object_out": ("*mut *mut PyObject", "PyObject **"),
        "type_pointer": ("*mut PyTypeObject", "PyTypeObject *"),
        "buffer_pointer": ("*mut Py_buffer", "Py_buffer *"),
        "number_pointer": ("*mut PyNumberMethods", "PyNumberMethods *"),
        "sequence_pointer": ("*mut PySequenceMethods", "PySequenceMethods *"),
        "mapping_pointer": ("*mut PyMappingMethods", "PyMappingMethods *"),
        "async_pointer": ("*mut PyAsyncMethods", "PyAsyncMethods *"),
        "buffer_procs_pointer": ("*mut PyBufferProcs", "PyBufferProcs *"),
        "method_def_pointer": ("*mut PyMethodDef", "struct PyMethodDef *"),
        "member_def_pointer": ("*mut PyMemberDef", "struct PyMemberDef *"),
        "getset_def_pointer": ("*mut PyGetSetDef", "struct PyGetSetDef *"),
        "dict_keys_pointer": ("*mut c_void", "struct _dictkeysobject *"),
        "text": ("*mut c_char", "char *"),
        "const_text": ("*const c_char", "const char *"),
        "legacy_text": ("*const c_char", "char *"),
        "opaque": ("*mut c_void", "void *"),
        "void": ("()", "void"),
        "int": ("c_int", "int"),
        "ssize": ("Py_ssize_t", "Py_ssize_t"),
        "hash": ("Py_hash_t", "Py_hash_t"),
        "send_result": ("c_int", "PySendResult"),
        "visitproc": ("Option<PyGcVisitProc>", "visitproc"),
        "var_head": ("PyVarObject", "PyObject_VAR_HEAD"),
        "index_pair": ("PyObjectIndexPair", "_PyObjectIndexPair"),
        "vectorcall": ("Option<PyVectorcallFunc>", "vectorcallfunc"),
        "ulong": ("c_ulong", "unsigned long"),
        "uint": ("c_uint", "unsigned int"),
        "byte": ("u8", "unsigned char"),
        "u16": ("u16", "uint16_t"),
        "u32": ("u32", "uint32_t"),
        "type_object": ("PyTypeObject", "PyTypeObject"),
        "async": ("PyAsyncMethods", "PyAsyncMethods"),
        "number": ("PyNumberMethods", "PyNumberMethods"),
        "mapping": ("PyMappingMethods", "PyMappingMethods"),
        "sequence": ("PySequenceMethods", "PySequenceMethods"),
        "buffer_procs": ("PyBufferProcs", "PyBufferProcs"),
        "specialization_cache": ("SpecializationCache", "struct _specialization_cache"),
    }
    c = [
        f"/* {GENERATED_BANNER} Source: runtime/runtime_abi.toml. */",
        "#ifndef MOLT_TYPE_ABI_H",
        "#define MOLT_TYPE_ABI_H",
        "",
        '#include "_buffer_abi.h"',
        '#include "_sequence_abi.h"',
        '#include "_sequence_exports.h"',
        '#include "_cfunction_abi.h"',
        "",
        "struct _dictkeysobject;",
    ]
    rust = [f"// {GENERATED_BANNER} Source: runtime/runtime_abi.toml."]
    rust_callback_names = {
        "unaryfunc": "UnaryFunc",
        "binaryfunc": "BinaryFunc",
        "ternaryfunc": "TernaryFunc",
        "inquiry": "Inquiry",
        "lenfunc": "LenFunc",
        "ssizeargfunc": "SsizeArgFunc",
        "ssizeobjargproc": "SsizeObjArgProc",
        "objobjargproc": "ObjObjArgProc",
        "objobjproc": "ObjObjProc",
        "getter": "getter",
        "setter": "setter",
        "descrgetfunc": "PyDescrGetFunc",
        "descrsetfunc": "PyDescrSetFunc",
        "visitproc": "PyGcVisitProc",
        "traverseproc": "PyGcTraverseProc",
        "getbufferproc": "BfGetBuffer",
        "releasebufferproc": "BfReleaseBuffer",
        "_Py_iteritemfunc": "PyIterItemFunc",
    }
    callbacks = {}
    c_callbacks = {}
    for name, (result, *parameters) in layout["signatures"].items():
        rust_result, c_result = types[result]
        signature = ", ".join(types[param][0] for param in parameters)
        rust_result = "" if rust_result == "()" else f" -> {rust_result}"
        callback = f'unsafe extern "C" fn({signature}){rust_result}'
        if alias := rust_callback_names.get(name):
            rust.append(f"pub type {alias} = {callback};")
            callback = alias
        callbacks[name] = f"Option<{callback}>"
        c_parameters = ", ".join(types[param][1] for param in parameters)
        c_callbacks[name] = f"typedef {c_result} (*{name})({c_parameters});"
    c.extend(value for name, value in c_callbacks.items() if name != "_Py_iteritemfunc")
    c_tags = {
        "PyTypeObject": ("struct _typeobject {", "};"),
        "SpecializationCache": ("struct _specialization_cache {", "};"),
        "PyObjectIndexPair": ("typedef struct {", "} _PyObjectIndexPair;"),
        "PyAsyncMethods": ("typedef struct {", "} PyAsyncMethods;"),
        "PyHeapTypeObject": ("typedef struct _heaptypeobject {", "} PyHeapTypeObject;"),
    }
    if set(layout["records"]) != set(TYPE_LAYOUT_STRUCTS):
        raise LayoutError("invalid CPython type shell record set")
    for name, fields in layout["records"].items():
        rust.extend(["", "#[repr(C)]", f"pub struct {name} {{"])
        opening, closing = c_tags.get(
            name, (f"typedef struct {name} {{", f"}} {name};")
        )
        c.extend(["", opening])
        for field, carrier in fields:
            if carrier in callbacks:
                rust_type = callbacks[carrier]
                c_type = carrier
            else:
                rust_type, c_type = types[carrier]
            rust.append(f"    pub {field}: {rust_type},")
            c.append(
                f"    {c_type}" if carrier == "var_head" else f"    {c_type} {field};"
            )
        rust.append("}")
        c.append(closing)
        if name == "PyObjectIndexPair":
            c.append(c_callbacks["_Py_iteritemfunc"])
    c.extend(["", '#include "_molt_type_layout.generated.h"', "", "#endif", ""])
    return "\n".join(rust) + "\n", "\n".join(c)


def _thread_state_records(
    data: dict,
) -> tuple[list[tuple[str, str]], int, int, list[str]]:
    layout = data["cpython_thread_state"]
    fields = [tuple(field) for field in layout["fields"]]
    path_size = layout["debugger_path_bytes"]
    mutex_bytes = layout["mutex_bytes"]
    flags = layout["status_flags"]
    if (
        len({name for name, _ in fields}) != len(fields)
        or not all(re.fullmatch(r"[a-z_][a-z_0-9]*", name) for name, _ in fields)
        or len(set(flags)) != len(flags)
        or not all(re.fullmatch(r"[a-z_][a-z_0-9]*", flag) for flag in flags)
        or not 0 < len(flags) < 32
        or not 0 < path_size <= 4096
        or mutex_bytes != 1
        or layout["attachment_states"] != ["detached", "attached"]
    ):
        raise LayoutError("invalid CPython thread-state schema")
    return fields, path_size, mutex_bytes, flags


_THREAD_STATE_CARRIERS = {
    "thread": ("*mut PyThreadState", "PyThreadState *"),
    "interpreter": ("*mut PyInterpreterState", "PyInterpreterState *"),
    "uintptr": ("usize", "uintptr_t"),
    "status": ("u32", "PyThreadStateStatus"),
    "int": ("c_int", "int"),
    "attachment": ("CThreadAttachment", "int"),
    "interpreter_frame": ("*mut c_void", "struct _PyInterpreterFrame *"),
    "trace": ("Option<PyTraceFunc>", "Py_tracefunc"),
    "object": ("*mut PyObject", "PyObject *"),
    "error_stack_pointer": ("*mut _PyErr_StackItem", "_PyErr_StackItem *"),
    "ulong": ("c_ulong", "unsigned long"),
    "u64": ("u64", "uint64_t"),
    "chunk": ("*mut c_void", "struct _stack_chunk *"),
    "object_pointer": ("*mut *mut PyObject", "PyObject **"),
    "error_stack": ("_PyErr_StackItem", "_PyErr_StackItem"),
    "jit_exit": ("*mut c_void", "struct _PyExitData *"),
    "debugger": ("PyRemoteDebuggerSupport", "_PyRemoteDebuggerSupport"),
    "ensure": ("PyThreadStateEnsure", "PyThreadStateEnsure"),
}

_THREAD_STATE_ENTRIES = (
    ("PyThreadState_Get", "PyThreadState *", "void"),
    ("PyThreadState_GetDict", "PyObject *", "void"),
    ("PyThreadState_GetInterpreter", "PyInterpreterState *", "PyThreadState *"),
    ("PyThreadState_GetID", "uint64_t", "PyThreadState *"),
    ("PyInterpreterState_Get", "PyInterpreterState *", "void"),
    ("PyInterpreterState_Main", "PyInterpreterState *", "void"),
    ("PyInterpreterState_GetID", "int64_t", "PyInterpreterState *"),
    ("PyEval_SaveThread", "PyThreadState *", "void"),
    ("PyEval_RestoreThread", "void", "PyThreadState *"),
    ("PyMutex_Lock", "void", "PyMutex *"),
    ("PyMutex_Unlock", "void", "PyMutex *"),
    ("PyMutex_IsLocked", "int", "PyMutex *"),
    ("PyThread_allocate_lock", "PyThread_type_lock", "void"),
    ("PyThread_acquire_lock", "int", "PyThread_type_lock, int"),
    ("PyThread_release_lock", "void", "PyThread_type_lock"),
    ("PyThread_free_lock", "void", "PyThread_type_lock"),
    ("PyThread_tss_alloc", "Py_tss_t *", "void"),
    ("PyThread_tss_free", "void", "Py_tss_t *"),
    ("PyThread_tss_create", "int", "Py_tss_t *"),
    ("PyThread_tss_delete", "void", "Py_tss_t *"),
    ("PyThread_tss_is_created", "int", "Py_tss_t *"),
    ("PyThread_tss_set", "int", "Py_tss_t *, void *"),
    ("PyThread_tss_get", "void *", "Py_tss_t *"),
)


def _render_thread_state(data: dict) -> tuple[str, str]:
    fields, path_size, mutex_bytes, flags = _thread_state_records(data)
    layout = data["cpython_thread_state"]
    attachment_states = layout["attachment_states"]
    gil_states = layout["gil_states"]
    rust = [
        "// @generated by tools/gen_cpython_abi_layout.py from runtime/runtime_abi.toml.",
        "",
        f"pub(crate) const CPYTHON_MUTEX_BYTES: usize = {mutex_bytes};",
        "#[repr(transparent)]",
        "pub struct PyMutex { pub(crate) raw: parking_lot::RawMutex }",
        "#[repr(C)]",
        "pub struct PyInterpreterState { _opaque: [u8; 0] }",
        "",
        "#[repr(transparent)]",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "pub struct CGilState(c_int);",
        "impl CGilState {",
        *(
            f"    pub const {name}: Self = Self({value});"
            for value, name in enumerate(gil_states)
        ),
        "    pub const fn as_abi(self) -> c_int { self.0 }",
        "    pub(crate) const fn is_valid(self) -> bool {",
        "        matches!(self, "
        + " | ".join(f"Self::{name}" for name in gil_states)
        + ")",
        "    }",
        "}",
        "",
        '#[cfg(all(unix, not(target_arch = "wasm32")))]',
        "pub(crate) type TssPlatformKey = libc::pthread_key_t;",
        "#[cfg(windows)]",
        "pub(crate) type TssPlatformKey = c_ulong;",
        '#[cfg(target_arch = "wasm32")]',
        "pub(crate) type TssPlatformKey = u32;",
        "#[repr(transparent)]",
        "#[derive(Clone, Copy, Eq, Hash, PartialEq)]",
        "pub(crate) struct CTssKey(pub(crate) TssPlatformKey);",
        "#[repr(transparent)]",
        "pub(crate) struct CTssState(c_int);",
        "impl CTssState {",
        f"pub(crate) const INITIALIZED: Self = Self({layout['tss_initialized']});",
        f"pub(crate) const UNINITIALIZED: Self = Self({layout['tss_uninitialized']});",
        "pub(crate) const fn is_initialized(&self) -> bool { self.0 != Self::UNINITIALIZED.0 }",
        "}",
        "#[repr(C)]",
        "pub struct Py_tss_t {",
        "    pub(crate) _is_initialized: CTssState,",
        "    pub(crate) _key: CTssKey,",
        "}",
        "#[repr(transparent)]",
        "#[derive(Clone, Copy)]",
        "pub struct CThreadWaitMode(c_int);",
        "impl CThreadWaitMode {",
        f"pub const NONBLOCKING: Self = Self({layout['lock_nonblocking']});",
        f"pub const BLOCKING: Self = Self({layout['lock_blocking']});",
        "pub(crate) const fn waits(self) -> bool { self.0 != Self::NONBLOCKING.0 }",
        "}",
        "",
        "#[repr(i32)]",
        "pub(crate) enum CThreadAttachmentKind {",
        *(
            f"    {name.capitalize()} = {value},"
            for value, name in enumerate(attachment_states)
        ),
        "}",
        "",
        "#[repr(transparent)]",
        "pub struct CThreadAttachment(::core::sync::atomic::AtomicI32);",
        "",
        "impl CThreadAttachment {",
        "    pub(crate) fn publish(&self, state: CThreadAttachmentKind) {",
        "        self.0.store(state as i32, ::core::sync::atomic::Ordering::Relaxed);",
        "    }",
        "",
        "    pub(crate) fn is_attached(&self) -> bool {",
        "        self.0.load(::core::sync::atomic::Ordering::Relaxed) == CThreadAttachmentKind::Attached as i32",
        "    }",
        "}",
        "",
        'pub type PyTraceFunc = unsafe extern "C" fn(*mut PyObject, *mut PyFrameObject, c_int, *mut PyObject) -> c_int;',
        "",
        "#[allow(non_camel_case_types)]",
        "#[repr(C)]",
        "pub struct _PyErr_StackItem {",
        "    pub exc_value: *mut PyObject,",
        "    pub previous_item: *mut _PyErr_StackItem,",
        "}",
        "",
        "#[repr(C)]",
        "pub struct PyRemoteDebuggerSupport {",
        "    pub debugger_pending_call: i32,",
        f"    pub debugger_script_path: [c_char; {path_size}],",
        "}",
        "",
        "#[repr(C)]",
        "pub struct PyThreadStateEnsure {",
        "    pub counter: Py_ssize_t,",
        "    pub delete_on_release: c_int,",
        "    pub owned_guard: *mut c_void,",
        "}",
        "",
        "#[repr(C)]",
        "pub struct PyThreadState {",
        *(
            f"    pub {name}: {_THREAD_STATE_CARRIERS[carrier][0]},"
            for name, carrier in fields
        ),
        "}",
        "",
    ]
    # Only the CPython state bits Molt publishes are surfaced as Rust facts.
    for flag in ("initialized", "bound", "active"):
        index = flags.index(flag)
        rust.extend(
            [
                '#[cfg(target_endian = "little")]',
                f"pub(crate) const THREAD_STATUS_{flag.upper()}: u32 = 1 << {index};",
                '#[cfg(target_endian = "big")]',
                f"pub(crate) const THREAD_STATUS_{flag.upper()}: u32 = 1 << {31 - index};",
            ]
        )
    c = [
        "/* @generated by tools/gen_cpython_abi_layout.py from runtime/runtime_abi.toml. */",
        "#ifndef MOLT_CPYTHON_THREAD_STATE_H",
        "#define MOLT_CPYTHON_THREAD_STATE_H",
        "",
        "#ifdef Py_STATS",
        '#error "Molt C thread state uses the CPython 3.15 GIL layout without Py_STATS"',
        "#endif",
        "",
        "typedef struct _ts PyThreadState;",
        "typedef struct _is PyInterpreterState;",
        "typedef struct _frame PyFrameObject;",
        "struct _PyInterpreterFrame;",
        "struct _PyExitData;",
        "struct _stack_chunk;",
        "struct _PyInterpreterGuard;",
        "",
        "typedef int (*Py_tracefunc)(PyObject *, PyFrameObject *, int, PyObject *);",
        "",
        "typedef struct PyMutex {",
        f"    uint{8 * mutex_bytes}_t _bits;",
        "} PyMutex;",
        "",
        "typedef void *PyThread_type_lock;",
        f"#define NOWAIT_LOCK {layout['lock_nonblocking']}",
        f"#define WAIT_LOCK {layout['lock_blocking']}",
        "#if defined(_WIN32)",
        "typedef unsigned long _MoltTssKey;",
        "#elif defined(__wasm__)",
        "typedef uint32_t _MoltTssKey;",
        "#else",
        "#include <pthread.h>",
        "typedef pthread_key_t _MoltTssKey;",
        "#endif",
        "typedef struct _Py_tss_t {",
        "    int _is_initialized;",
        "    _MoltTssKey _key;",
        "} Py_tss_t;",
        f"#define Py_tss_NEEDS_INIT {{{layout['tss_uninitialized']}}}",
        "",
        "typedef struct _err_stackitem {",
        "    PyObject *exc_value;",
        "    struct _err_stackitem *previous_item;",
        "} _PyErr_StackItem;",
        "",
        "typedef struct {",
        "    int32_t debugger_pending_call;",
        f"    char debugger_script_path[{path_size}];",
        "} _PyRemoteDebuggerSupport;",
        "",
        "typedef struct {",
        "    Py_ssize_t counter;",
        "    int delete_on_release;",
        "    struct _PyInterpreterGuard *owned_guard;",
        "} PyThreadStateEnsure;",
        "",
        "typedef struct {",
        *(f"    unsigned int {flag}:1;" for flag in flags),
        f"    unsigned int :{32 - len(flags)};",
        "} PyThreadStateStatus;",
        "",
        "struct _ts {",
        *(
            f"    {_THREAD_STATE_CARRIERS[carrier][1]} {name};"
            for name, carrier in fields
        ),
        "};",
        "",
        *(
            f"extern {result} {name}({params});"
            for name, result, params in _THREAD_STATE_ENTRIES
        ),
        "",
        "#ifdef MOLT_EXTENSION_HOST_ABI",
        *(
            f'#define {name} (({result} (*)({params}))_molt_host_abi_symbol("{name}"))'
            for name, result, params in _THREAD_STATE_ENTRIES
        ),
        "#endif",
        "",
    ]
    critical_carriers = {
        "uintptr": "uintptr_t {name};",
        "mutex": "PyMutex *{name};",
        "critical_section": "PyCriticalSection {name};",
    }
    for key, name in (
        ("critical_section", "PyCriticalSection"),
        ("critical_section2", "PyCriticalSection2"),
    ):
        c.extend(
            [
                f"typedef struct {name} {{",
                *(
                    "    " + critical_carriers[carrier].format(name=field)
                    for field, carrier in layout[key]
                ),
                f"}} {name};",
                "",
            ]
        )
    c.extend(
        [
            "/* Critical sections are inert under the admitted GIL layout. */",
            "static inline void PyCriticalSection_Begin(PyCriticalSection *c, PyObject *op) {",
            "    (void)c; (void)op;",
            "}",
            "static inline void PyCriticalSection_End(PyCriticalSection *c) { (void)c; }",
            "static inline void PyCriticalSection2_Begin(PyCriticalSection2 *c, PyObject *a, PyObject *b) {",
            "    (void)c; (void)a; (void)b;",
            "}",
            "static inline void PyCriticalSection2_End(PyCriticalSection2 *c) { (void)c; }",
            "#define Py_BEGIN_CRITICAL_SECTION(op) {",
            "#define Py_BEGIN_CRITICAL_SECTION_MUTEX(mutex) {",
            "#define Py_END_CRITICAL_SECTION() }",
            "#define Py_BEGIN_CRITICAL_SECTION2(a, b) {",
            "#define Py_BEGIN_CRITICAL_SECTION2_MUTEX(m1, m2) {",
            "#define Py_END_CRITICAL_SECTION2() }",
            "",
        ]
    )
    rust_source = "\n".join(rust) + "\n"
    authority = parse_rust_authority(rust_source)
    c += [
        "#if defined(__cplusplus)",
        "#define _MOLT_THREAD_STATE_ASSERT static_assert",
        "#else",
        "#define _MOLT_THREAD_STATE_ASSERT _Static_assert",
        "#endif",
        f'_MOLT_THREAD_STATE_ASSERT(sizeof(PyMutex) == {mutex_bytes}u, "PyMutex size");',
    ]
    for statement, pointer, long_size in (
        ("#if SIZEOF_VOID_P == 4", 4, 4),
        ("#elif SIZEOF_LONG == 4", 8, 4),
        ("#else", 8, 8),
    ):
        c.append(statement)
        for rust_name, c_name in (
            ("_PyErr_StackItem", "_PyErr_StackItem"),
            ("PyRemoteDebuggerSupport", "_PyRemoteDebuggerSupport"),
            ("PyThreadStateEnsure", "PyThreadStateEnsure"),
            ("PyThreadState", "PyThreadState"),
        ):
            size, offsets = _compute_layout(
                rust_name, authority, pointer, long_size=long_size
            )
            c.append(
                f'_MOLT_THREAD_STATE_ASSERT(sizeof({c_name}) == {size}u, "{c_name} size");'
            )
            for member, offset in offsets:
                c.append(
                    f"_MOLT_THREAD_STATE_ASSERT(offsetof({c_name}, {member}) == {offset}u,"
                    f' "{c_name}.{member} offset");'
                )
    c += [
        "#endif",
        "#undef _MOLT_THREAD_STATE_ASSERT",
        "",
        "#endif /* MOLT_CPYTHON_THREAD_STATE_H */",
        "",
    ]
    return rust_source, "\n".join(c)


_INSPECTION_CARRIERS = {
    "var_head": ("PyVarObject", "PyObject_VAR_HEAD"),
    "object_head": ("PyObject", "PyObject_HEAD"),
    "object": ("*mut PyObject", "PyObject *{name};"),
    "int": ("c_int", "int {name};"),
    "uint32": ("u32", "uint32_t {name};"),
    "uintptr": ("usize", "uintptr_t {name};"),
    "ssize": ("Py_ssize_t", "Py_ssize_t {name};"),
    "executors": ("*mut c_void", "struct _PyExecutorArray *{name};"),
    "code_cache": ("*mut PyCoCached", "_PyCoCached *{name};"),
    "code_monitoring": ("*mut c_void", "struct _PyCoMonitoringData *{name};"),
    "void_pointer": ("*mut c_void", "void *{name};"),
    "frame": ("*mut PyFrameObject", "PyFrameObject *{name};"),
    "traceback": ("*mut PyTracebackObject", "PyTracebackObject *{name};"),
    "byte_tail": ("[c_char; 1]", "char {name}[1];"),
}

_INSPECTION_ENTRIES = (
    ("PyCode_NewEmpty", "PyCodeObject *", "const char *, const char *, int"),
    (
        "PyUnstable_Code_NewWithPosOnlyArgs",
        "PyCodeObject *",
        "int, int, int, int, int, int, PyObject *, PyObject *, PyObject *, PyObject *, "
        "PyObject *, PyObject *, PyObject *, PyObject *, PyObject *, int, PyObject *, PyObject *",
    ),
    ("PyCode_Check", "int", "PyObject *"),
    ("PyCode_GetCode", "PyObject *", "PyCodeObject *"),
    ("PyCode_GetVarnames", "PyObject *", "PyCodeObject *"),
    ("PyCode_GetCellvars", "PyObject *", "PyCodeObject *"),
    ("PyCode_GetFreevars", "PyObject *", "PyCodeObject *"),
    ("PyCode_GetFileName", "PyObject *", "PyCodeObject *"),
    (
        "PyFrame_New",
        "PyFrameObject *",
        "struct _ts *, PyCodeObject *, PyObject *, PyObject *",
    ),
    ("PyFrame_Check", "int", "PyObject *"),
    ("PyFrame_GetCode", "PyCodeObject *", "PyFrameObject *"),
    ("PyFrame_GetBack", "PyFrameObject *", "PyFrameObject *"),
    ("PyFrame_GetBuiltins", "PyObject *", "PyFrameObject *"),
    ("PyFrame_GetGlobals", "PyObject *", "PyFrameObject *"),
    ("PyFrame_GetLocals", "PyObject *", "PyFrameObject *"),
    ("PyFrame_GetGenerator", "PyObject *", "PyFrameObject *"),
    ("PyFrame_GetLineNumber", "int", "PyFrameObject *"),
    ("PyFrame_GetLasti", "int", "PyFrameObject *"),
    ("PyFrame_GetVar", "PyObject *", "PyFrameObject *, PyObject *"),
    ("PyFrame_GetVarString", "PyObject *", "PyFrameObject *, const char *"),
    ("PyThreadState_GetFrame", "PyFrameObject *", "struct _ts *"),
    ("PyEval_GetFrame", "PyFrameObject *", "void"),
    ("PyTraceBack_Here", "int", "PyFrameObject *"),
    ("PyTraceBack_Print", "int", "PyObject *, PyObject *"),
)


def _render_inspection_layout(
    data: dict, authority: dict[str, Struct]
) -> tuple[str, str]:
    records = data["cpython_inspection"]
    if set(records) != {
        "code_cache",
        "code",
        "traceback",
        "localsplus_flags",
        "code_unit_bytes",
    }:
        raise LayoutError("incomplete CPython inspection layout")
    rust = [
        "// @generated by tools/gen_cpython_abi_layout.py from runtime/runtime_abi.toml.",
        "",
        "/// The public 3.15 frame pointer has no accessible fields.",
        "#[repr(C)]",
        "pub struct PyFrameObject {",
        "    _private: [u8; 0],",
        "}",
        "",
    ]
    c = [
        "/* @generated by tools/gen_cpython_abi_layout.py from runtime/runtime_abi.toml. */",
        "#ifndef MOLT_CPYTHON_INSPECTION_LAYOUT_H",
        "#define MOLT_CPYTHON_INSPECTION_LAYOUT_H",
        "",
        "typedef struct PyCodeObject PyCodeObject;",
        "typedef struct _traceback PyTracebackObject;",
        "typedef struct _frame PyFrameObject;",
        "struct _ts;",
        "struct _PyExecutorArray;",
        "struct _PyCoMonitoringData;",
        "",
    ]
    flags = dict(records["localsplus_flags"])
    if flags.keys() != {
        "arg_pos",
        "arg_kw",
        "arg_var",
        "hidden",
        "local",
        "cell",
        "free",
    }:
        raise LayoutError("incomplete CPython localsplus flags")
    if set(flags.values()) != {1 << bit for bit in range(1, 8)}:
        raise LayoutError("overlapping or invalid CPython localsplus flags")
    unit_bytes = records["code_unit_bytes"]
    if unit_bytes != 2:
        raise LayoutError("invalid CPython code unit width")
    rust.append(f"pub const C_CODE_UNIT_BYTES: usize = {unit_bytes};")
    rust.extend(
        f"pub const C_CODE_FAST_{name.upper()}: u8 = {value};"
        for name, value in flags.items()
    )
    rust.append("")
    names = (
        (
            "code_cache",
            "PyCoCached",
            "_PyCoCached",
            "typedef struct {",
            "} _PyCoCached;",
        ),
        ("code", "PyCodeObject", "PyCodeObject", "struct PyCodeObject {", "};"),
        (
            "traceback",
            "PyTracebackObject",
            "PyTracebackObject",
            "struct _traceback {",
            "};",
        ),
    )
    for key, rust_name, _, c_header, c_footer in names:
        fields = records[key]
        if (
            len({name for name, _ in fields}) != len(fields)
            or not all(re.fullmatch(r"[a-z_][a-z_0-9]*", name) for name, _ in fields)
            or any(carrier not in _INSPECTION_CARRIERS for _, carrier in fields)
        ):
            raise LayoutError(f"invalid CPython inspection fields in {key}")
        rust.extend(
            [
                "#[repr(C)]",
                f"pub struct {rust_name} {{",
                *(
                    f"    pub {name}: {_INSPECTION_CARRIERS[carrier][0]},"
                    for name, carrier in fields
                ),
                "}",
                "",
            ]
        )
        c.extend(
            [
                c_header,
                *(
                    "    " + _INSPECTION_CARRIERS[carrier][1].format(name=name)
                    for name, carrier in fields
                ),
                c_footer,
                "",
            ]
        )
    rust_source = "\n".join(rust)
    geometry = authority | parse_rust_authority(rust_source)
    c.extend(
        [
            "#if defined(__cplusplus)",
            "#define _MOLT_CPYTHON_INSPECTION_ASSERT static_assert",
            "#else",
            "#define _MOLT_CPYTHON_INSPECTION_ASSERT _Static_assert",
            "#endif",
        ]
    )
    for condition, width in (("#if SIZEOF_VOID_P == 4", 4), ("#else", 8)):
        c.append(condition)
        for _, rust_name, c_name, _, _ in names:
            size, offsets = _compute_layout(rust_name, geometry, width)
            c.append(
                f'_MOLT_CPYTHON_INSPECTION_ASSERT(sizeof({c_name}) == {size}u, "{c_name} size");'
            )
            for field, offset in offsets:
                if field != "ob_base":
                    c.append(
                        f"_MOLT_CPYTHON_INSPECTION_ASSERT(offsetof({c_name}, {field}) == {offset}u,"
                        f' "{c_name}.{field} offset");'
                    )
    c.extend(
        [
            "#endif",
            "#undef _MOLT_CPYTHON_INSPECTION_ASSERT",
            "",
            *(
                f"extern {result} {name}({params});"
                for name, result, params in _INSPECTION_ENTRIES
            ),
            "",
            "#ifdef MOLT_EXTENSION_HOST_ABI",
            *(
                f'#define {name} (({result} (*)({params}))_molt_host_abi_symbol("{name}"))'
                for name, result, params in _INSPECTION_ENTRIES
            ),
            "#endif",
            "",
            "#endif /* MOLT_CPYTHON_INSPECTION_LAYOUT_H */",
            "",
        ]
    )
    return rust_source, "\n".join(c)


def _render_unicode_layout(data: dict, authority: dict[str, Struct]) -> tuple[str, str]:
    layout = data["cpython_unicode"]
    kinds = layout["kind"]
    fields = layout["state"]
    interning = layout["interning"]
    hash_unset = layout["hash_unset"]
    if (
        list(kinds) != ["one_byte", "two_byte", "four_byte"]
        or set(kinds.values()) != {1, 2, 4}
        or list(fields)
        != ["interned", "kind", "compact", "ascii", "statically_allocated"]
        or sum(fields.values()) != 8
        or any(type(width) is not int or width <= 0 for width in fields.values())
        or max(kinds.values()) >= 1 << fields["kind"]
        or list(interning)
        != [
            "not_interned",
            "interned_mortal",
            "interned_immortal",
            "interned_immortal_static",
        ]
        or list(interning.values()) != list(range(1 << fields["interned"]))
    ):
        raise LayoutError("invalid CPython Unicode layout")
    shifts = {}
    shift = 0
    for name, width in fields.items():
        shifts[name] = shift
        shift += width
    rust_kinds = {"one_byte": "OneByte", "two_byte": "TwoByte", "four_byte": "FourByte"}
    c_kinds = {"one_byte": "1BYTE", "two_byte": "2BYTE", "four_byte": "4BYTE"}

    def rust_state(name: str) -> str:
        return "".join(part.capitalize() for part in name.split("_"))

    rust = "\n".join(
        [
            "// @generated by tools/gen_cpython_abi_layout.py from runtime/runtime_abi.toml.",
            "",
            f"pub const C_UNICODE_HASH_UNSET: Py_hash_t = {hash_unset};",
            "#[repr(u8)]",
            "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
            "pub enum CUnicodeKind {",
            *(f"    {rust_kinds[name]} = {number}," for name, number in kinds.items()),
            "}",
            "impl CUnicodeKind {",
            "    pub const fn from_int(kind: c_int) -> Option<Self> {",
            "        match kind {",
            *(
                f"            {number} => Some(Self::{rust_kinds[name]}),"
                for name, number in kinds.items()
            ),
            "            _ => None,",
            "        }",
            "    }",
            "}",
            "#[repr(u8)]",
            "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
            "pub enum CUnicodeInterning {",
            *(
                f"    {rust_state(name)} = {number},"
                for name, number in interning.items()
            ),
            "}",
            "#[repr(transparent)]",
            "#[derive(Clone, Copy)]",
            "pub struct CUnicodeState(u32);",
            "impl CUnicodeState {",
            "    pub const fn noncompact(kind: CUnicodeKind, ascii: bool, interned: CUnicodeInterning) -> Self {",
            f"        Self(((kind as u32) << {shifts['kind']}) | ((ascii as u32) << {shifts['ascii']})",
            "            | interned as u32)",
            "    }",
            "    pub const fn with_interning(self, interned: CUnicodeInterning) -> Self {",
            f"        Self((self.0 & !{(1 << fields['interned']) - 1}) | interned as u32)",
            "    }",
            "    pub const fn kind(self) -> Option<CUnicodeKind> {",
            f"        CUnicodeKind::from_int(((self.0 >> {shifts['kind']}) & {(1 << fields['kind']) - 1}) as c_int)",
            "    }",
            "    pub const fn interning(self) -> Option<CUnicodeInterning> {",
            f"        match self.0 & {(1 << fields['interned']) - 1} {{",
            *(
                f"            {number} => Some(CUnicodeInterning::{rust_state(name)}),"
                for name, number in interning.items()
            ),
            "            _ => None,",
            "        }",
            "    }",
            "}",
            "#[repr(C)]",
            "pub struct PyASCIIObject {",
            "    pub ob_base: PyObject,",
            "    pub length: Py_ssize_t,",
            "    pub hash: Py_hash_t,",
            "    pub state: CUnicodeState,",
            "}",
            "#[repr(C)]",
            "pub struct PyCompactUnicodeObject {",
            "    pub _base: PyASCIIObject,",
            "    pub utf8_length: Py_ssize_t,",
            "    pub utf8: *mut c_char,",
            "}",
            "#[repr(C)]",
            "pub struct PyUnicodeObject {",
            "    pub _base: PyCompactUnicodeObject,",
            "    pub data: *mut c_void,",
            "}",
            "",
        ]
    )
    c = [
        "/* @generated by tools/gen_cpython_abi_layout.py from runtime/runtime_abi.toml. */",
        "#ifndef MOLT_CPYTHON_UNICODE_LAYOUT_H",
        "#define MOLT_CPYTHON_UNICODE_LAYOUT_H",
        "",
        "typedef uint8_t Py_UCS1;",
        "typedef uint16_t Py_UCS2;",
        "typedef uint32_t Py_UCS4;",
        "enum PyUnicode_Kind {",
        *(
            f"    PyUnicode_{c_kinds[name]}_KIND = {number},"
            for name, number in kinds.items()
        ),
        "};",
        *(
            f"#define SSTATE_{name.upper()} {number}"
            for name, number in interning.items()
        ),
        "struct _PyUnicodeObject_state {",
        *(f"    unsigned int {name}:{width};" for name, width in fields.items()),
        f"    unsigned int :{32 - shift};",
        "};",
        "typedef struct {",
        "    PyObject ob_base;",
        "    Py_ssize_t length;",
        "    Py_hash_t hash;",
        "    struct _PyUnicodeObject_state state;",
        "} PyASCIIObject;",
        "typedef struct {",
        "    PyASCIIObject _base;",
        "    Py_ssize_t utf8_length;",
        "    char *utf8;",
        "} PyCompactUnicodeObject;",
        "typedef struct {",
        "    PyCompactUnicodeObject _base;",
        "    union { void *any; Py_UCS1 *latin1; Py_UCS2 *ucs2; Py_UCS4 *ucs4; } data;",
        "} PyUnicodeObject;",
        "",
        "#define PyUnicode_CHECK_INTERNED(op) (((const PyASCIIObject *)(op))->state.interned)",
        "#define PyUnicode_IS_COMPACT(op) (((const PyASCIIObject *)(op))->state.compact)",
        "#define PyUnicode_IS_COMPACT_ASCII(op) (PyUnicode_IS_COMPACT(op) && ((const PyASCIIObject *)(op))->state.ascii)",
        "static inline Py_UCS4 PyUnicode_READ(int kind, const void *data, Py_ssize_t index) {",
        "    if (kind == PyUnicode_1BYTE_KIND) return ((const Py_UCS1 *)data)[index];",
        "    if (kind == PyUnicode_2BYTE_KIND) return ((const Py_UCS2 *)data)[index];",
        "    return ((const Py_UCS4 *)data)[index];",
        "}",
        "static inline void PyUnicode_WRITE(int kind, void *data, Py_ssize_t index, Py_UCS4 value) {",
        "    if (kind == PyUnicode_1BYTE_KIND) ((Py_UCS1 *)data)[index] = (Py_UCS1)value;",
        "    else if (kind == PyUnicode_2BYTE_KIND) ((Py_UCS2 *)data)[index] = (Py_UCS2)value;",
        "    else ((Py_UCS4 *)data)[index] = value;",
        "}",
        "",
        "#ifdef __cplusplus",
        "#define _MOLT_UNICODE_ASSERT static_assert",
        "#else",
        "#define _MOLT_UNICODE_ASSERT _Static_assert",
        "#endif",
        '_MOLT_UNICODE_ASSERT(sizeof(struct _PyUnicodeObject_state) == 4, "Unicode state size");',
    ]
    geometry = authority | parse_rust_authority(rust)
    for condition, width in (("#if SIZEOF_VOID_P == 4", 4), ("#else", 8)):
        c.append(condition)
        for name in ("PyASCIIObject", "PyCompactUnicodeObject", "PyUnicodeObject"):
            size, offsets = _compute_layout(name, geometry, width)
            c.append(f'_MOLT_UNICODE_ASSERT(sizeof({name}) == {size}, "{name} size");')
            c.extend(
                f'_MOLT_UNICODE_ASSERT(offsetof({name}, {field}) == {offset}, "{name}.{field} offset");'
                for field, offset in offsets
            )
    c.extend(["#endif", "#undef _MOLT_UNICODE_ASSERT", "", "#endif", ""])
    return rust, "\n".join(c)


def _append_public_records(
    records: dict,
    authority: dict[str, Struct],
    carriers: dict[str, tuple[str, str]],
    rust: list[str],
    c: list[str],
    assertion: str,
    *,
    c_tags: dict[str, str] | None = None,
    c_fields: dict[tuple[str, str], str | None] | None = None,
    private: frozenset[str] = frozenset(),
) -> None:
    c_tags = c_tags or {}
    c_fields = c_fields or {}
    for name, fields in records.items():
        if not re.fullmatch(
            r"(?:Py[A-Za-z_][A-Za-z_0-9]*|MoltBufferView)", name
        ) or any(
            carrier not in carriers
            or not re.fullmatch(r"[A-Za-z_][A-Za-z_0-9]*", field)
            for field, carrier in fields
        ):
            raise LayoutError(f"invalid CPython public record {name}")
        if len({field for field, _ in fields}) != len(fields):
            raise LayoutError(f"duplicate fields in CPython public record {name}")
        rust.extend(["", "#[repr(C)]"])
        if name == "MoltBufferView":
            rust.append("#[derive(Clone, Copy)]")
        if name == "PyDateTime_CAPI":
            rust.append("#[allow(non_snake_case)]")
        published = name not in private
        visibility = "pub" if published else "pub(crate)"
        rust.append(f"{visibility} struct {name} {{")
        if published:
            c.extend(["", f"typedef struct {c_tags.get(name, name)} {{"])
        for field, carrier in fields:
            rust_type, c_field = carriers[carrier]
            rust.append(f"    {visibility} {field}: {rust_type},")
            if published:
                c.append(
                    "    " + c_field.format(name=c_fields.get((name, field), field))
                )
        rust.append("}")
        if published:
            c.append(f"}} {name};")
    c.extend(
        [
            "",
            "#if defined(__cplusplus)",
            f"#define {assertion} static_assert",
            "#else",
            f"#define {assertion} _Static_assert",
            "#endif",
        ]
    )
    geometry = authority | parse_rust_authority("\n".join(rust))
    for condition, width in (("#if SIZEOF_VOID_P == 4", 4), ("#else", 8)):
        c.append(condition)
        rust.extend(
            [f'#[cfg(target_pointer_width = "{width * 8}")]', "const _: () = {"]
        )
        for name in records:
            size, offsets = _compute_layout(name, geometry, width)
            if name not in private:
                c.append(f'{assertion}(sizeof({name}) == {size}u, "{name} size");')
            rust.append(f"    assert!(std::mem::size_of::<{name}>() == {size});")
            for field, offset in offsets:
                c_field = c_fields.get((name, field), field)
                if name not in private and c_field is not None:
                    c.append(
                        f"{assertion}(offsetof({name}, {c_field}) == {offset}u,"
                        f' "{name}.{c_field} offset");'
                    )
                rust.append(
                    f"    assert!(std::mem::offset_of!({name}, {field}) == {offset});"
                )
        rust.append("};")
    c.extend(["#endif", f"#undef {assertion}", ""])


def _render_sequence_layout(
    data: dict, authority: dict[str, Struct]
) -> tuple[str, str]:
    layout = data["cpython_sequence"]
    hash_unset = layout["hash_unset"]
    if hash_unset != -1:
        raise LayoutError("invalid CPython tuple hash sentinel")
    send_results = layout["iterator_send"]
    if set(send_results) != {"Error", "Return", "Next"} or len(
        set(send_results.values())
    ) != len(send_results):
        raise LayoutError("invalid CPython iterator send results")
    carriers = _INSPECTION_CARRIERS | {
        "var_base": ("PyVarObject", "PyVarObject {name};"),
        "object_base": ("PyObject", "PyObject {name};"),
        "atomic_hash": ("AtomicIsize", "Py_hash_t {name};"),
        "object_tail": ("[*mut PyObject; 1]", "PyObject *{name}[1];"),
        "object_vector": ("*mut *mut PyObject", "PyObject **{name};"),
        "const_text": ("*const c_char", "const char *{name};"),
        "struct_sequence_fields": (
            "*mut PyStructSequence_Field",
            "PyStructSequence_Field *{name};",
        ),
    }
    records = layout["records"]
    rust = [
        "// @generated by tools/gen_cpython_abi_layout.py from runtime/runtime_abi.toml.",
        "use std::sync::atomic::AtomicIsize;",
        f"pub const C_SEQUENCE_HASH_UNSET: Py_hash_t = {hash_unset};",
        "",
        "#[repr(i32)]",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "pub(crate) enum CIterSendStatus {",
        *(f"    {name} = {value}," for name, value in send_results.items()),
        "}",
        "",
        "impl CIterSendStatus {",
        "    pub(crate) const fn from_raw(value: c_int) -> Option<Self> {",
        "        match value {",
        *(
            f"            {value} => Some(Self::{name}),"
            for name, value in send_results.items()
        ),
        "            _ => None,",
        "        }",
        "    }",
        "}",
    ]
    c = [
        "/* @generated by tools/gen_cpython_abi_layout.py from runtime/runtime_abi.toml. */",
        "#ifndef MOLT_SEQUENCE_ABI_H",
        "#define MOLT_SEQUENCE_ABI_H",
        "#include <stddef.h>",
        "",
        f"#define MOLT_C_SEQUENCE_HASH_UNSET ({hash_unset})",
        "",
        "typedef enum {",
        *(
            f"    PYGEN_{name.upper()} = {value},"
            for name, value in send_results.items()
        ),
        "} PySendResult;",
    ]
    _append_public_records(
        records | layout["private_records"],
        authority,
        carriers,
        rust,
        c,
        "_MOLT_SEQUENCE_ASSERT",
        private=frozenset(layout["private_records"]),
    )
    c.extend(["typedef PyTupleObject PyStructSequence;", ""])
    entries = (
        ("PyBytes_FromString", "PyObject *", "const char *"),
        ("PyBytes_FromStringAndSize", "PyObject *", "const char *, Py_ssize_t"),
        ("PyBytes_AsString", "char *", "PyObject *"),
        ("PyBytes_AsStringAndSize", "int", "PyObject *, char **, Py_ssize_t *"),
        ("PyBytes_Size", "Py_ssize_t", "PyObject *"),
        ("PyBytes_Check", "int", "PyObject *"),
        ("PyBytes_CheckExact", "int", "PyObject *"),
        ("PyBytes_Concat", "void", "PyObject **, PyObject *"),
        ("PyBytes_ConcatAndDel", "void", "PyObject **, PyObject *"),
        ("_PyBytes_Resize", "int", "PyObject **, Py_ssize_t"),
    )
    c.extend(
        [
            "",
            *(f"extern {result} {name}({params});" for name, result, params in entries),
            "#ifdef MOLT_EXTENSION_HOST_ABI",
            *(
                f'#define {name} (({result} (*)({params}))_molt_host_abi_symbol("{name}"))'
                for name, result, params in entries
            ),
            "#endif",
            "#define PyBytes_AS_STRING(op) (((PyBytesObject *)(op))->ob_sval)",
            "#define PyBytes_GET_SIZE(op) (((const PyBytesObject *)(op))->ob_base.ob_size)",
            "#endif",
            "",
        ]
    )
    return "\n".join(rust) + "\n", "\n".join(c)


def _render_callable_layout(
    data: dict, authority: dict[str, Struct]
) -> tuple[str, str]:
    layout = data["cpython_callables"]
    if layout["vectorcall_spare_slot"] != "high_bit":
        raise LayoutError("invalid CPython vectorcall spare-slot bit")
    flags = layout["method_flags"]
    flag_bits = data["cpython_type"]["flag_bits"]
    zero_flags = data["cpython_type"]["zero_flags"]
    live_flags = [value for value in flags.values() if value]
    if len(set(live_flags)) != len(live_flags) or any(
        type(value) is not int or value <= 0 or value & (value - 1)
        for value in live_flags
    ):
        raise LayoutError("invalid CPython method flag domain")
    if (
        len(set(flag_bits.values())) != len(flag_bits)
        or any(type(bit) is not int or not 0 <= bit < 32 for bit in flag_bits.values())
        or set(flag_bits).intersection(zero_flags)
        or len(set(zero_flags)) != len(zero_flags)
        or any(
            not re.fullmatch(r"_?Py_TPFLAGS_[A-Z][A-Z_0-9]*", name)
            for name in (*flag_bits, *zero_flags)
        )
    ):
        raise LayoutError("invalid CPython type flag domain")
    rust = [
        "// @generated by tools/gen_cpython_abi_layout.py from runtime/runtime_abi.toml.",
        "pub const PY_VECTORCALL_ARGUMENTS_OFFSET: usize = 1usize << (usize::BITS - 1);",
        *(
            f"pub const METH_{name.upper()}: c_int = {value};"
            for name, value in flags.items()
        ),
        *(
            f"pub const {name}: c_ulong = 1 << {bit};"
            for name, bit in flag_bits.items()
        ),
        *(f"pub const {name}: c_ulong = 0;" for name in zero_flags),
    ]
    c = [
        "/* @generated by tools/gen_cpython_abi_layout.py from runtime/runtime_abi.toml. */",
        "#ifndef MOLT_CFUNCTION_ABI_H",
        "#define MOLT_CFUNCTION_ABI_H",
        "#include <limits.h>",
        "#include <stddef.h>",
        "",
        "#define PY_VECTORCALL_ARGUMENTS_OFFSET ((size_t)1 << (CHAR_BIT * sizeof(size_t) - 1))",
        "static inline Py_ssize_t PyVectorcall_NARGS(size_t nargsf) {",
        "    return (Py_ssize_t)(nargsf & ~PY_VECTORCALL_ARGUMENTS_OFFSET);",
        "}",
        *(f"#define METH_{name.upper()} {value}" for name, value in flags.items()),
        *(f"#define {name} (1UL << {bit})" for name, bit in flag_bits.items()),
        *(f"#define {name} 0UL" for name in zero_flags),
        "#define _Py_TPFLAGS_HAVE_VECTORCALL Py_TPFLAGS_HAVE_VECTORCALL",
    ]
    parameters = {
        "object": ("*mut PyObject", "PyObject *"),
        "type_pointer": ("*mut PyTypeObject", "PyTypeObject *"),
        "read_only_vector": ("*const *mut PyObject", "PyObject *const *"),
        "ssize": ("Py_ssize_t", "Py_ssize_t"),
        "size": ("usize", "size_t"),
    }
    for rust_name, (c_name, *args) in layout["signatures"].items():
        if any(arg not in parameters for arg in args):
            raise LayoutError(f"invalid CPython callable signature {rust_name}")
        rust_args = ", ".join(parameters[arg][0] for arg in args)
        c_args = ", ".join(parameters[arg][1] for arg in args)
        rust.append(
            f'pub type {rust_name} = unsafe extern "C" fn({rust_args}) -> *mut PyObject;'
        )
        c.append(f"typedef PyObject *(*{c_name})({c_args});")
    c.extend(
        [
            "typedef PyCFunctionFast _PyCFunctionFast;",
            "typedef PyCFunctionFastWithKeywords _PyCFunctionFastWithKeywords;",
            "#define PY_METHODDEF_SENTINEL { NULL, NULL, 0, NULL }",
        ]
    )
    carriers = _INSPECTION_CARRIERS | {
        "object_base": ("PyObject", "PyObject {name};"),
        "const_text": ("*const c_char", "const char *{name};"),
        "c_method_pointer": ("Option<PyCFunction>", "PyCFunction {name};"),
        "method_def_pointer": ("*mut PyMethodDef", "PyMethodDef *{name};"),
        "vectorcall_pointer": ("Option<PyVectorcallFunc>", "vectorcallfunc {name};"),
        "c_function": ("PyCFunctionObject", "PyCFunctionObject {name};"),
        "type_pointer": ("*mut PyTypeObject", "PyTypeObject *{name};"),
    }
    _append_public_records(
        layout["records"], authority, carriers, rust, c, "_MOLT_CALLABLE_ASSERT"
    )
    c.extend(["#endif", ""])
    return "\n".join(rust) + "\n", "\n".join(c)


def _render_bytearray_layout(
    data: dict, authority: dict[str, Struct]
) -> tuple[str, str]:
    records = data["cpython_bytearray"]["records"]
    carriers = _INSPECTION_CARRIERS | {
        "var_base": ("PyVarObject", "PyVarObject {name};"),
        "char_pointer": ("*mut c_char", "char *{name};"),
    }
    rust = [
        "// @generated by tools/gen_cpython_abi_layout.py from runtime/runtime_abi.toml.",
    ]
    c = [
        "/* @generated by tools/gen_cpython_abi_layout.py from runtime/runtime_abi.toml. */",
        "#ifndef MOLT_CPYTHON_BYTEARRAY_LAYOUT_H",
        "#define MOLT_CPYTHON_BYTEARRAY_LAYOUT_H",
        "#include <stddef.h>",
    ]
    _append_public_records(
        records, authority, carriers, rust, c, "_MOLT_BYTEARRAY_ASSERT"
    )
    c.extend(["#endif", ""])
    return "\n".join(rust) + "\n", "\n".join(c)


def _render_dictionary_layout(
    data: dict, authority: dict[str, Struct]
) -> tuple[str, str]:
    layout = data["cpython_dict"]
    unwatched = layout["unwatched"]
    if unwatched != 0:
        raise LayoutError("invalid CPython dictionary watcher default")
    carriers = _INSPECTION_CARRIERS | {
        "object_base": ("PyObject", "PyObject {name};"),
        "u64": ("u64", "uint64_t {name};"),
        "dict_keys_pointer": ("*mut PyDictKeysObject", "PyDictKeysObject *{name};"),
        "dict_values_pointer": ("*mut PyDictValues", "PyDictValues *{name};"),
    }
    rust = [
        f"// {GENERATED_BANNER} Source: runtime/runtime_abi.toml.",
        "#[repr(C)]",
        "pub struct PyDictKeysObject { _private: [u8; 0] }",
        "#[repr(C)]",
        "pub struct PyDictValues { _private: [u8; 0] }",
        "",
        "#[repr(C)]",
        "#[derive(Clone, Copy, Default)]",
        "pub struct DictViewState {",
        "    pub used: Py_ssize_t,",
        "    pub keys: *mut PyDictKeysObject,",
        "}",
        "",
        "impl PyDictObject {",
        "    pub(crate) const fn unpublished(ob_base: PyObject) -> Self {",
        "        Self {",
        "            ob_base,",
        "            ma_used: 0,",
        f"            _ma_watcher_tag: {unwatched},",
        "            ma_keys: std::ptr::null_mut(),",
        "            ma_values: std::ptr::null_mut(),",
        "        }",
        "    }",
        "}",
    ]
    c = [
        f"/* {GENERATED_BANNER} Source: runtime/runtime_abi.toml. */",
        "#ifndef MOLT_CPYTHON_DICT_H",
        "#define MOLT_CPYTHON_DICT_H",
        "#include <stddef.h>",
        "/* Combined backing remains opaque to C callers. */",
        "typedef struct _dictkeysobject PyDictKeysObject;",
        "typedef struct _dictvalues PyDictValues;",
    ]
    _append_public_records(
        layout["records"], authority, carriers, rust, c, "_MOLT_DICT_ASSERT"
    )
    c.extend(["#endif", ""])
    return "\n".join(rust) + "\n", "\n".join(c)


def _render_exception_layout(data: dict) -> tuple[str, str]:
    layouts = load_exception_table()["layout"]
    base_record = layouts[0]["c_record"]
    carrier = {
        "object": ("PyObject", "PyObject_HEAD"),
        "pointer": ("*mut PyObject", "PyObject *{field};"),
        "char": ("c_char", "char {field};"),
        "py_ssize": ("Py_ssize_t", "Py_ssize_t {field};"),
    }
    base = data["cpython_exceptions"]["base"]
    rust = [
        f"// {GENERATED_BANNER} Sources: runtime/runtime_abi.toml and runtime/exception_kinds.toml."
    ]
    c = [
        f"/* {GENERATED_BANNER} Sources: runtime/runtime_abi.toml and runtime/exception_kinds.toml. */",
        "#ifndef MOLT_CPYTHON_EXCEPTIONS_H",
        "#define MOLT_CPYTHON_EXCEPTIONS_H",
        "",
        "#define PyException_HEAD "
        + " ".join(carrier[kind][1].format(field=field) for field, kind in base),
    ]
    offsets = []
    for layout in layouts:
        record = layout["c_record"]
        rust.extend(["", "#[repr(C)]", f"pub struct {record} {{"])
        c.extend(["", f"typedef struct {record} {{", "    PyException_HEAD"])
        if record == base_record:
            rust.extend(f"    pub {field}: {carrier[kind][0]}," for field, kind in base)
        else:
            rust.append(f"    pub base: {base_record},")
        for member in layout["members"]:
            field = member["c_field"]
            kind = "py_ssize" if member["storage"] == "py_ssize" else "pointer"
            if member["windows_only"]:
                rust.append("    #[cfg(windows)]")
                c.append("#if defined(_WIN32) || defined(MS_WINDOWS)")
                offsets.append("        #[cfg(windows)]")
            rust.append(f"    pub {field}: {carrier[kind][0]},")
            c.append("    " + carrier[kind][1].format(field=field))
            offsets.append(
                f"        ExceptionTypedField::{member['field']} => core::mem::offset_of!({record}, {field}),"
            )
            if member["windows_only"]:
                c.append("#endif")
                offsets.extend(
                    [
                        "        #[cfg(not(windows))]",
                        f"        ExceptionTypedField::{member['field']} => return None,",
                    ]
                )
        rust.append("}")
        c.append(f"}} {record};")
    rust.extend(
        [
            "",
            "pub const fn exception_layout_basicsize(kind: molt_lang_obj_model::ExceptionLayoutKind) -> Py_ssize_t {",
            "    use molt_lang_obj_model::ExceptionLayoutKind;",
            "    match kind {",
            *(
                f"        ExceptionLayoutKind::{row['kind']} => core::mem::size_of::<{row['c_record']}>() as Py_ssize_t,"
                for row in layouts
            ),
            "    }",
            "}",
            "",
            "pub const fn exception_typed_field_offset(field: molt_lang_obj_model::ExceptionTypedField) -> Option<Py_ssize_t> {",
            "    use molt_lang_obj_model::ExceptionTypedField;",
            "    let offset = match field {",
            *offsets,
            "    };",
            "    Some(offset as Py_ssize_t)",
            "}",
        ]
    )
    c.extend(
        [
            "",
            "typedef PyOSErrorObject PyEnvironmentErrorObject;",
            "#if defined(_WIN32) || defined(MS_WINDOWS)",
            "typedef PyOSErrorObject PyWindowsErrorObject;",
            "#endif",
            "",
            "#endif",
            "",
        ]
    )
    return "\n".join(rust) + "\n", "\n".join(c)


def _render_bridge_kinds(data: dict) -> str:
    kinds = data["cpython_bridge_kinds"]
    if len(set(kinds.values())) != len(kinds) or any(
        not re.fullmatch(r"[A-Z][A-Za-z0-9]*", name)
        or type(value) is not int
        or not 0 <= value <= 255
        for name, value in kinds.items()
    ):
        raise ValueError("invalid CPython bridge kind declaration")
    return "\n".join(
        (
            "// @generated by tools/gen_cpython_abi_layout.py from runtime/runtime_abi.toml.",
            "/// Physical carrier identity exchanged by the runtime and C bridge.",
            "#[repr(u8)]",
            "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
            "pub enum MoltTypeTag {",
            *(f"    {name} = {value}," for name, value in kinds.items()),
            "}",
            "",
        )
    )


def _render_descriptor_layout(
    data: dict, authority: dict[str, Struct]
) -> tuple[str, str]:
    layout = data["cpython_descriptors"]
    types = layout["member_types"]
    flags = layout["member_flags"]
    if len({code for _, code in types}) != len(types):
        raise LayoutError("duplicate CPython member type code")
    if len({bit for _, _, bit in flags}) != len(flags):
        raise LayoutError("duplicate CPython member flag bit")
    rust = [
        "// @generated by tools/gen_cpython_abi_layout.py from runtime/runtime_abi.toml.",
        "#[repr(transparent)]",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "pub struct MemberType(c_int);",
        "impl MemberType {",
        *(f"pub const {name}: Self = Self({code});" for name, code in types),
        "pub const fn from_abi(code: c_int) -> Self { Self(code) }",
        "}",
        "#[repr(transparent)]",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "pub struct MemberFlags(c_int);",
        "impl MemberFlags {",
        "pub const NONE: Self = Self(0);",
        *(f"pub const {name}: Self = Self(1 << {bit});" for name, _, bit in flags),
        "pub const fn contains(self, flags: Self) -> bool { self.0 & flags.0 == flags.0 }",
        "pub const fn with(self, flags: Self) -> Self { Self(self.0 | flags.0) }",
        "pub const fn without(self, flags: Self) -> Self { Self(self.0 & !flags.0) }",
        "}",
        'pub type PyWrapperFunc = unsafe extern "C" fn(*mut PyObject, *mut PyObject, *mut c_void) -> *mut PyObject;',
        'pub type PyWrapperFuncKeywords = unsafe extern "C" fn(*mut PyObject, *mut PyObject, *mut c_void, *mut PyObject) -> *mut PyObject;',
        "#[repr(C)]",
        "#[derive(Clone, Copy)]",
        "pub union PyWrapperCallback {",
        "pub positional: Option<PyWrapperFunc>,",
        "pub keywords: Option<PyWrapperFuncKeywords>,",
        "}",
        f"pub const PyWrapperFlag_KEYWORDS: c_int = {layout['wrapper_keywords']};",
    ]
    c = [
        "/* @generated by tools/gen_cpython_abi_layout.py from runtime/runtime_abi.toml. */",
        "#ifndef MOLT_DESCRIPTOR_ABI_H",
        "#define MOLT_DESCRIPTOR_ABI_H",
        "#include <stddef.h>",
        '#include "_c_data_model.h"',
    ]
    for name, code in types:
        if name in {"OBJECT", "NONE"}:
            c.extend(
                [f"#define _Py_T_{name} {code}", f"#define Py_T_{name} _Py_T_{name}"]
            )
        else:
            c.append(f"#define Py_T_{name} {code}")
    for name, macro, bit in flags:
        if name == "AFTER_ITEMS":
            c.append("#ifndef Py_LIMITED_API")
        c.append(f"#define {macro} (1 << {bit})")
        if name == "AFTER_ITEMS":
            c.append("#endif")
    c.extend(
        [
            "typedef PyObject *(*wrapperfunc)(PyObject *, PyObject *, void *);",
            "typedef PyObject *(*wrapperfunc_kwds)(PyObject *, PyObject *, void *, PyObject *);",
            f"#define PyWrapperFlag_KEYWORDS {layout['wrapper_keywords']}",
        ]
    )
    _append_public_records(
        layout["records"],
        authority,
        {
            "head": ("PyObject", "PyObject_HEAD"),
            "object": ("*mut PyObject", "PyObject *{name};"),
            "type_pointer": ("*mut PyTypeObject", "PyTypeObject *{name};"),
            "string": ("*const c_char", "const char *{name};"),
            "int": ("c_int", "int {name};"),
            "ssize": ("Py_ssize_t", "Py_ssize_t {name};"),
            "member_type": ("MemberType", "int {name};"),
            "member_flags": ("MemberFlags", "int {name};"),
            "void_pointer": ("*mut c_void", "void *{name};"),
            "getter": ("Option<getter>", "getter {name};"),
            "setter": ("Option<setter>", "setter {name};"),
            "descriptor": ("PyDescrObject", "PyDescrObject {name};"),
            "method_pointer": ("*mut PyMethodDef", "PyMethodDef *{name};"),
            "member_pointer": ("*mut PyMemberDef", "PyMemberDef *{name};"),
            "getset_pointer": ("*mut PyGetSetDef", "PyGetSetDef *{name};"),
            "vectorcall": ("Option<PyVectorcallFunc>", "vectorcallfunc {name};"),
            "wrapper": ("PyWrapperCallback", "wrapperfunc {name};"),
            "wrapper_pointer": ("*mut PyWrapperBase", "struct wrapperbase *{name};"),
            "wrapper_descr_pointer": (
                "*mut PyWrapperDescrObject",
                "PyWrapperDescrObject *{name};",
            ),
        },
        rust,
        c,
        "_MOLT_DESCRIPTOR_ASSERT",
        c_tags={"PyWrapperBase": "wrapperbase"},
        c_fields={
            ("PyMemberDef", "type_"): "type",
            ("PyDescrObject", "ob_base"): None,
            ("PyMethodWrapperObject", "ob_base"): None,
        },
    )
    c.extend(["#endif", ""])
    return "\n".join(rust), "\n".join(c)


def _render_module_layout(data: dict, authority: dict[str, Struct]) -> tuple[str, str]:
    layout = data["cpython_module"]
    ids = layout["slot_ids"]
    tokens = layout["slot_values"]
    end = data["cpython_slots"]["terminator"]
    major, minor = data["cpython_slots"]["id_floor"]
    floor = (major << 24) | (minor << 16)
    codes = [code for _, _, old, new in ids for code in {old, new}] + [end]
    if len(set(codes)) != len(codes):
        raise LayoutError("duplicate CPython module slot code")
    rust = [
        "// @generated by tools/gen_cpython_abi_layout.py from runtime/runtime_abi.toml.",
        'pub type ModuleCreateFunc = unsafe extern "C" fn(*mut PyObject, *mut PyModuleDef) -> *mut PyObject;',
        'pub type ModuleExecFunc = unsafe extern "C" fn(*mut PyObject) -> c_int;',
        'pub type ModuleFreeFunc = unsafe extern "C" fn(*mut c_void);',
        "#[repr(transparent)]",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "pub struct ModuleSlotCode(c_int);",
        "impl ModuleSlotCode {",
        f"pub const END: Self = Self({end});",
        *(f"pub const {name}: Self = Self({number});" for name, _, _, number in ids),
        "pub const fn from_abi(number: c_int) -> Self { Self(number) }",
        "pub const fn as_abi(self) -> c_int { self.0 }",
        "pub(crate) const fn normalized(self) -> Self {",
        "match self.0 {",
        *(
            f"{legacy} => Self::{name},"
            for name, _, legacy, number in ids
            if legacy != number
        ),
        "_ => self,",
        "}",
        "}",
        "}",
        "#[repr(C)]",
        "#[derive(Clone, Copy)]",
        "pub union ModuleSlotValue {",
        "pub raw: *mut c_void,",
        "pub create: Option<ModuleCreateFunc>,",
        "pub exec: Option<ModuleExecFunc>,",
        "}",
        *(
            f"pub const MODULE_{name}: *mut c_void = std::ptr::without_provenance_mut({number});"
            for name, _, number in tokens
        ),
        *(
            f"pub const ABI_INFO_{name}: u16 = {bit};"
            for name, bit in layout["abi_info_flags"]
        ),
    ]
    c = [
        "/* @generated by tools/gen_cpython_abi_layout.py from runtime/runtime_abi.toml. */",
        "#ifndef MOLT_MODULE_DEFINITION_ABI_H",
        "#define MOLT_MODULE_DEFINITION_ABI_H",
        "#include <stddef.h>",
        "#include <stdint.h>",
        '#include "_c_data_model.h"',
        f"#if !defined(Py_LIMITED_API) || Py_LIMITED_API+0 >= 0x{floor:08x}",
        "#define _MOLT_MODULE_SLOT_ID(OLD, CURRENT) CURRENT",
        "#else",
        "#define _MOLT_MODULE_SLOT_ID(OLD, CURRENT) OLD",
        "#endif",
        *(
            f"#define {name} _MOLT_MODULE_SLOT_ID({old}, {new})"
            for _, name, old, new in ids
        ),
        *(f"#define {name} ((void *){number})" for _, name, number in tokens),
        *(
            f"#define PyABIInfo_{name} 0x{bit:04x}"
            for name, bit in layout["abi_info_flags"]
        ),
        "#define PyModuleDef_HEAD_INIT { PyObject_HEAD_INIT(NULL) NULL, 0, NULL }",
    ]
    _append_public_records(
        layout["records"],
        authority,
        {
            "slot_code": ("ModuleSlotCode", "int {name};"),
            "u8": ("u8", "uint8_t {name};"),
            "u16": ("u16", "uint16_t {name};"),
            "u32": ("u32", "uint32_t {name};"),
            "slot_value": ("ModuleSlotValue", "void *{name};"),
            "head": ("PyObject", "PyObject_HEAD"),
            "object": ("*mut PyObject", "PyObject *{name};"),
            "ssize": ("Py_ssize_t", "Py_ssize_t {name};"),
            "string": ("*const c_char", "const char *{name};"),
            "init": (
                'Option<unsafe extern "C" fn() -> *mut PyObject>',
                "PyObject *(*{name})(void);",
            ),
            "base": ("PyModuleDef_Base", "PyModuleDef_Base {name};"),
            "method_pointer": ("*mut PyMethodDef", "PyMethodDef *{name};"),
            "slot_pointer": ("*mut PyModuleDef_Slot", "PyModuleDef_Slot *{name};"),
            "traverse": ("Option<PyGcTraverseProc>", "traverseproc {name};"),
            "clear": ("Option<Inquiry>", "int (*{name})(PyObject *);"),
            "free": ("Option<ModuleFreeFunc>", "void (*{name})(void *);"),
        },
        rust,
        c,
        "_MOLT_MODULE_ASSERT",
        c_fields={("PyModuleDef_Base", "ob_base"): None},
    )
    c.extend(["#endif", ""])
    return "\n".join(rust), "\n".join(c)


def _render_type_spec_layout(
    data: dict, authority: dict[str, Struct]
) -> tuple[str, str]:
    layout = data["cpython_type_spec"]
    members = layout["offset_members"]
    if (
        len({name for _, name, _, _ in members}) != len(members)
        or len({field for _, _, field, _ in members}) != len(members)
        or any(
            not re.fullmatch(r"[A-Z][A-Za-z]+", variant)
            or not re.fullmatch(r"__[a-z]+__", name)
            or not re.fullmatch(r"tp_[a-z_]+", field)
            or not isinstance(retire, bool)
            for variant, name, field, retire in members
        )
    ):
        raise LayoutError("invalid CPython type-spec offset members")
    rust = [
        "// @generated by tools/gen_cpython_abi_layout.py from runtime/runtime_abi.toml.",
        "",
        "#[derive(Clone, Copy)]",
        "#[repr(usize)]",
        "pub(crate) enum CTypeSpecOffsetMember {",
        *(f"    {variant}," for variant, _, _, _ in members),
        "}",
        "",
        "impl CTypeSpecOffsetMember {",
        f"    pub(crate) const ALL: [Self; {len(members)}] = [",
        *(f"        Self::{variant}," for variant, _, _, _ in members),
        "    ];",
        "    pub(crate) fn from_name(name: &::std::ffi::CStr) -> Option<Self> {",
        "        match name.to_bytes() {",
        *(
            f'            b"{name}" => Some(Self::{variant}),'
            for variant, name, _, _ in members
        ),
        "            _ => None,",
        "        }",
        "    }",
        "    pub(crate) unsafe fn offset_ptr(self, target: *mut PyTypeObject) -> *mut Py_ssize_t {",
        "        unsafe { match self {",
        *(
            f"            Self::{variant} => &raw mut (*target).{field},"
            for variant, _, field, _ in members
        ),
        "        } }",
        "    }",
        "    pub(crate) const fn retires_descriptor(self) -> bool {",
        "        matches!(self, "
        + " | ".join(f"Self::{variant}" for variant, _, _, retire in members if retire)
        + ")",
        "    }",
        "}",
    ]
    c = [
        "/* @generated by tools/gen_cpython_abi_layout.py from runtime/runtime_abi.toml. */",
        "#ifndef MOLT_TYPE_SPEC_ABI_H",
        "#define MOLT_TYPE_SPEC_ABI_H",
        "#include <stddef.h>",
        '#include "_c_data_model.h"',
        '#include "_molt_typeslots.generated.h"',
    ]
    _append_public_records(
        layout["records"],
        authority,
        {
            "slot_code": ("TypeSlotCode", "int {name};"),
            "pointer": ("*mut c_void", "void *{name};"),
            "string": ("*const c_char", "const char *{name};"),
            "int": ("c_int", "int {name};"),
            "unsigned_int": ("c_uint", "unsigned int {name};"),
            "slot_pointer": ("*mut PyType_Slot", "PyType_Slot *{name};"),
        },
        rust,
        c,
        "_MOLT_TYPE_SPEC_ASSERT",
    )
    c.extend(["#endif", ""])
    return "\n".join(rust), "\n".join(c)


def _render_buffer_layout(
    data: dict, authority: dict[str, Struct]
) -> tuple[str, str, str]:
    layout = data["cpython_buffer"]
    lease_first_owner = layout["native_lease_first_owner"]
    if (
        lease_first_owner != 1
        or layout["native_lease_owner_limit"] != "max_signed_native_word"
    ):
        raise LayoutError("invalid native memoryview lease owner domain")
    carriers = _INSPECTION_CARRIERS | {
        "atomic_native_word": ("AtomicUsize", "uintptr_t {name};"),
        "var_base": ("PyVarObject", "PyVarObject {name};"),
        "char_pointer": ("*mut c_char", "char *{name};"),
        "dimensions_pointer": ("*mut Py_ssize_t", "Py_ssize_t *{name};"),
        "dimensions_tail": ("[Py_ssize_t; 1]", "Py_ssize_t {name}[1];"),
        "descriptor": ("Py_buffer", "Py_buffer {name};"),
        "managed_buffer_pointer": ("*mut c_void", "_PyManagedBufferObject *{name};"),
        "byte_pointer": ("*mut u8", "uint8_t *{name};"),
        "uint64": ("u64", "uint64_t {name};"),
        "intptr": ("isize", "intptr_t {name};"),
        "molt_handle": ("u64", "MoltHandle {name};"),
        "molt_dimensions": (
            f"[isize; {layout['max_dimensions']}]",
            "intptr_t {name}[MOLT_BUFFER_MAX_NDIM];",
        ),
        "molt_format": (
            f"[u8; {layout['format_capacity']}]",
            "char {name}[MOLT_BUFFER_FORMAT_CAP];",
        ),
    }
    rust = [
        "// @generated by tools/gen_cpython_abi_layout.py from runtime/runtime_abi.toml.",
        "use std::sync::atomic::AtomicUsize;",
        f"pub const PyBUF_MAX_NDIM: usize = {layout['max_dimensions']};",
        f"pub const MOLT_BUFFER_FORMAT_CAP: usize = {layout['format_capacity']};",
    ]
    c = [
        "/* @generated by tools/gen_cpython_abi_layout.py from runtime/runtime_abi.toml. */",
        "#ifndef MOLT_BUFFER_ABI_H",
        "#define MOLT_BUFFER_ABI_H",
        "#include <stddef.h>",
        "typedef struct _PyManagedBufferObject _PyManagedBufferObject;",
        f"#define PyBUF_MAX_NDIM {layout['max_dimensions']}",
    ]
    known: set[str] = set()
    for name, terms in layout["flags"].items():
        if not re.fullmatch(r"[A-Z_]+", name) or not terms:
            raise LayoutError(f"invalid CPython buffer flag {name}")
        expression = []
        for term in terms:
            if type(term) is int and 0 <= term <= 0xFFFF:
                expression.append(hex(term))
            elif isinstance(term, str) and term in known:
                expression.append(f"PyBUF_{term}")
            else:
                raise LayoutError(f"invalid constituent of CPython buffer flag {name}")
        expanded = " | ".join(expression)
        rust.append(f"pub const PyBUF_{name}: c_int = {expanded};")
        c.append(f"#define PyBUF_{name} ({expanded})")
        known.add(name)
    for name, mask in layout["memoryview_flags"].items():
        symbol = f"_Py_MEMORYVIEW_{name.upper()}"
        rust.append(f"pub const {symbol}: c_int = {mask};")
        c.append(f"#define {symbol} ({mask})")
    for name, geometry, expected in (
        ("CMemoryViewGeometry", layout["geometry"], ["shape", "strides", "suboffsets"]),
        ("BufferLeaseGeometry", layout["export_geometry"], ["shape", "strides"]),
    ):
        if geometry != expected:
            raise LayoutError(f"invalid {name} tail description")
        rust += [
            "",
            "#[derive(Clone, Copy)]",
            f"pub(crate) enum {name} {{",
            *(f"    {field.title()}," for field in geometry),
            "}",
            "",
            f"impl {name} {{",
            f"    pub(crate) const SEGMENTS: usize = Self::{geometry[-1].title()} as usize + 1;",
            "    pub(crate) const fn offset(self, dimensions: usize) -> usize {",
            "        self as usize * dimensions",
            "    }",
            "}",
        ]
    private = layout["private_records"]
    _append_public_records(
        layout["records"] | private,
        authority,
        carriers,
        rust,
        c,
        "_MOLT_BUFFER_ASSERT",
        private=frozenset(private),
    )
    rust.extend(
        [
            "",
            "impl PyNativeMemoryViewExport {",
            f"    pub(crate) const FIRST_OWNER: usize = {lease_first_owner};",
            "    pub(crate) const OWNER_LIMIT: usize = isize::MAX as usize;",
            "}",
        ]
    )
    molt = [
        "/* @generated by tools/gen_cpython_abi_layout.py from runtime/runtime_abi.toml. */",
        "#ifndef MOLT_BUFFER_VIEW_GENERATED_H",
        "#define MOLT_BUFFER_VIEW_GENERATED_H",
        '#include "_c_data_model.h"',
        f"#define MOLT_BUFFER_MAX_NDIM {layout['max_dimensions']}u",
        f"#define MOLT_BUFFER_FORMAT_CAP {layout['format_capacity']}u",
    ]
    _append_public_records(
        layout["molt_records"],
        authority,
        carriers,
        rust,
        molt,
        "_MOLT_BUFFER_VIEW_ASSERT",
    )
    c.extend(["#endif", ""])
    molt.extend(["#endif", ""])
    return "\n".join(rust) + "\n", "\n".join(c), "\n".join(molt)


def _render_capsule_layout(
    data: dict, authority: dict[str, Struct]
) -> tuple[str, str, str]:
    rust = [
        "// @generated by tools/gen_cpython_abi_layout.py from runtime/runtime_abi.toml.",
        'pub type PyCapsuleDestructor = unsafe extern "C" fn(*mut PyObject);',
    ]
    capsule = [
        "/* @generated by tools/gen_cpython_abi_layout.py from runtime/runtime_abi.toml. */",
        "#ifndef MOLT_CAPSULE_ABI_H",
        "#define MOLT_CAPSULE_ABI_H",
        "#include <stddef.h>",
        "typedef void (*PyCapsule_Destructor)(PyObject *);",
    ]
    carriers = _INSPECTION_CARRIERS | {
        "object_base": ("PyObject", "PyObject {name};"),
        "const_text": ("*const c_char", "const char *{name};"),
        "type_pointer": ("*mut PyTypeObject", "PyTypeObject *{name};"),
        "capsule_destructor": (
            "Option<PyCapsuleDestructor>",
            "PyCapsule_Destructor {name};",
        ),
        "native_traverse": ("Option<PyGcTraverseProc>", "traverseproc {name};"),
        "native_clear": ("Option<Inquiry>", "inquiry {name};"),
    }
    _append_public_records(
        data["cpython_capsule"]["records"],
        authority,
        carriers,
        rust,
        capsule,
        "_MOLT_CAPSULE_ASSERT",
    )
    entries = (
        ("PyCapsule_New", "PyObject *", "void *, const char *, PyCapsule_Destructor"),
        ("PyCapsule_CheckExact", "int", "PyObject *"),
        ("PyCapsule_GetPointer", "void *", "PyObject *, const char *"),
        ("PyCapsule_GetName", "const char *", "PyObject *"),
        ("PyCapsule_GetContext", "void *", "PyObject *"),
        ("PyCapsule_GetDestructor", "PyCapsule_Destructor", "PyObject *"),
        ("PyCapsule_IsValid", "int", "PyObject *, const char *"),
        ("PyCapsule_SetPointer", "int", "PyObject *, void *"),
        ("PyCapsule_SetContext", "int", "PyObject *, void *"),
        ("PyCapsule_SetName", "int", "PyObject *, const char *"),
        ("PyCapsule_SetDestructor", "int", "PyObject *, PyCapsule_Destructor"),
        ("PyCapsule_Import", "void *", "const char *, int"),
        ("_PyCapsule_SetTraverse", "int", "PyObject *, traverseproc, inquiry"),
    )
    capsule.extend(
        [
            *(f"extern {result} {name}({params});" for name, result, params in entries),
            "#ifdef MOLT_EXTENSION_HOST_ABI",
            *(
                f'#define {name} (({result} (*)({params}))_molt_host_abi_symbol("{name}"))'
                for name, result, params in entries
            ),
            "#endif",
            "#endif",
            "",
        ]
    )
    date = data["cpython_datetime"]
    if not re.fullmatch(
        r"[a-zA-Z_][a-zA-Z_0-9]*\.[a-zA-Z_][a-zA-Z_0-9]*", date["capsule_name"]
    ):
        raise LayoutError("invalid CPython datetime capsule name")
    if not re.fullmatch(r"Py[A-Za-z_][A-Za-z_0-9]*", date["import_macro"]):
        raise LayoutError("invalid CPython datetime import macro")
    rust.append(
        f"pub const DATETIME_CAPSULE_NAME: &std::ffi::CStr = c{json.dumps(date['capsule_name'])};"
    )
    datetime = [
        "/* @generated by tools/gen_cpython_abi_layout.py from runtime/runtime_abi.toml. */",
        "#ifndef MOLT_DATETIME_ABI_H",
        "#define MOLT_DATETIME_ABI_H",
        "#include <stddef.h>",
        f"#define PyDateTime_CAPSULE_NAME {json.dumps(date['capsule_name'])}",
    ]
    parameters = {
        "int": ("c_int", "int"),
        "object": ("*mut PyObject", "PyObject *"),
        "type_pointer": ("*mut PyTypeObject", "PyTypeObject *"),
    }
    for name, args in date["signatures"].items():
        if name in carriers or any(arg not in parameters for arg in args):
            raise LayoutError(f"invalid CPython datetime callback {name}")
        rust_args = ", ".join(parameters[arg][0] for arg in args)
        c_args = ", ".join(parameters[arg][1] for arg in args)
        carriers[name] = (
            f'unsafe extern "C" fn({rust_args}) -> *mut PyObject',
            f"PyObject *(*{{name}})({c_args});",
        )
    date_fields = date["date_fields"]
    time_fields = date["time_fields"]
    for name, fields in (
        ("date", date_fields),
        ("time", time_fields),
        ("datetime", [*date_fields, *time_fields]),
    ):
        if len({field for field, _ in fields}) != len(fields) or any(
            not re.fullmatch(r"[a-z]+", field) or width not in (1, 2, 3)
            for field, width in fields
        ):
            raise LayoutError(f"invalid datetime {name} packed fields")
        extent = sum(width for _, width in fields)
        size = f"_PyDateTime_{name.upper()}_DATASIZE"
        carriers[f"{name}_data"] = (
            f"[u8; {extent}]",
            f"unsigned char {{name}}[{size}];",
        )
        datetime.append(f"#define {size} {extent}")

        integer = {1: "u8", 2: "u16", 3: "u32"}
        arguments = ", ".join(f"{field}: {integer[width]}" for field, width in fields)
        rust.append(f"pub(crate) fn pack_{name}({arguments}) -> [u8; {extent}] {{")
        packed_bytes = []
        for field, width in fields:
            if width == 1:
                packed_bytes.append(field)
            else:
                rust.append(f"    let {field} = {field}.to_be_bytes();")
                start = 0 if width == 2 else 1
                packed_bytes.extend(
                    f"{field}[{index}]" for index in range(start, start + width)
                )
        rust.extend(["    [" + ", ".join(packed_bytes) + "]", "}"])
    rust.append(
        f"pub(crate) const C_DATETIME_HASH_UNSET: Py_hash_t = {date['hash_unset']};"
    )
    carriers |= {
        "hash": ("Py_hash_t", "Py_hash_t {name};"),
        "char": ("c_char", "char {name};"),
        "byte": ("u8", "unsigned char {name};"),
    }
    _append_public_records(
        date["records"], authority, carriers, rust, datetime, "_MOLT_DATETIME_ASSERT"
    )
    for fields, container, prefix, offset in (
        (date_fields, "PyDateTime_Date", "PyDateTime_GET", 0),
        (time_fields, "PyDateTime_Time", "PyDateTime_TIME_GET", 0),
        (
            time_fields,
            "PyDateTime_DateTime",
            "PyDateTime_DATE_GET",
            sum(width for _, width in date_fields),
        ),
    ):
        for name, width in fields:
            reads = [
                f"((int)((const {container} *)(op))->data[{offset + index}] << {(width - index - 1) * 8})"
                for index in range(width)
            ]
            datetime.append(
                f"#define {prefix}_{name.upper()}(op) ({' | '.join(reads)})"
            )
            offset += width
    for container, prefix in (
        ("PyDateTime_Time", "PyDateTime_TIME_GET"),
        ("PyDateTime_DateTime", "PyDateTime_DATE_GET"),
    ):
        datetime.extend(
            [
                f"#define {prefix}_FOLD(op) (((const {container} *)(op))->fold)",
                f"static inline PyObject *{prefix}_TZINFO(const void *op) {{",
                f"    const {container} *value = (const {container} *)op;",
                "    return value->hastzinfo ? value->tzinfo : Py_None;",
                "}",
            ]
        )
    for field in ("days", "seconds", "microseconds"):
        datetime.append(
            f"#define PyDateTime_DELTA_GET_{field.upper()}(op) (((const PyDateTime_Delta *)(op))->{field})"
        )
    datetime.extend(
        [
            "",
            "#if defined(__GNUC__) || defined(__clang__)",
            "static PyDateTime_CAPI *PyDateTimeAPI __attribute__((unused));",
            "#else",
            "static PyDateTime_CAPI *PyDateTimeAPI;",
            "#endif",
            "#define " + date["import_macro"] + " \\",
            "    (PyDateTimeAPI = (PyDateTime_CAPI *)PyCapsule_Import(PyDateTime_CAPSULE_NAME, 0))",
            "#endif",
            "",
        ]
    )
    return "\n".join(rust) + "\n", "\n".join(capsule), "\n".join(datetime)


def _render_source_records(data: dict) -> str:
    layout = data["cpython_source_records"]
    carriers = {
        "int": "int {name};",
        "cstr": "const char *{name};",
        "ssize": "Py_ssize_t {name};",
        "opaque_mutex": "struct {{ uint8_t v; }} {name};",
        "pointer": "void *{name};",
        "allocate": "void *(*{name})(void *ctx, size_t size);",
        "allocate_zeroed": "void *(*{name})(void *ctx, size_t nelem, size_t elsize);",
        "resize": "void *(*{name})(void *ctx, void *ptr, size_t new_size);",
        "free": "void (*{name})(void *ctx, void *ptr);",
        "free_arena": "void (*{name})(void *ctx, void *ptr, size_t size);",
    }
    c = [
        f"/* {GENERATED_BANNER} Source: runtime/runtime_abi.toml. */",
        "#ifndef MOLT_CPYTHON_SOURCE_RECORDS_H",
        "#define MOLT_CPYTHON_SOURCE_RECORDS_H",
        "",
        "typedef enum {",
        *(
            f"    PYMEM_DOMAIN_{name} = {code},"
            for code, name in enumerate(layout["allocator_domains"])
        ),
        "} PyMemAllocatorDomain;",
        "",
    ]
    for name, fields in layout["records"].items():
        tag = f" {name}" if name == "_Py_Identifier" else ""
        c.extend(
            [
                f"typedef struct{tag} {{",
                *(
                    "    " + carriers[carrier].format(name=field)
                    for field, carrier in fields
                ),
                f"}} {name};",
                "",
            ]
        )
    c.extend(
        [
            "#define _PyCompilerFlags_INIT \\",
            "    (PyCompilerFlags){.cf_flags = 0, .cf_feature_version = PY_MINOR_VERSION}",
            "#define _Py_static_string_init(value) \\",
            f"    {{ .string = (value), .index = {layout['identifier_unassigned']} }}",
            "#define _Py_static_string(varname, value) \\",
            "    static _Py_Identifier varname = _Py_static_string_init(value)",
            "#define _Py_IDENTIFIER(varname) _Py_static_string(PyId_##varname, #varname)",
            "",
            "#endif",
            "",
        ]
    )
    return "\n".join(c)


def _render_gil_state(data: dict) -> str:
    states = data["cpython_thread_state"]["gil_states"]
    entries = (
        ("PyGILState_Ensure", "PyGILState_STATE", "void"),
        ("PyGILState_Release", "void", "PyGILState_STATE"),
        ("PyGILState_Check", "int", "void"),
    )
    return "\n".join(
        [
            f"/* {GENERATED_BANNER} Source: runtime/runtime_abi.toml. */",
            "#ifndef MOLT_GIL_STATE_ABI_H",
            "#define MOLT_GIL_STATE_ABI_H",
            "",
            "typedef enum {",
            *(f"    PyGILState_{name} = {value}," for value, name in enumerate(states)),
            "} PyGILState_STATE;",
            "",
            *(f"extern {result} {name}({params});" for name, result, params in entries),
            "#ifdef MOLT_EXTENSION_HOST_ABI",
            *(
                f'#define {name} (({result} (*)({params}))_molt_host_abi_symbol("{name}"))'
                for name, result, params in entries
            ),
            "#endif",
            "",
            "#endif",
            "",
        ]
    )


def _render_hook_records(data: dict) -> list[str]:
    lines: list[str] = []
    derives = {"Clone", "Copy", "Debug", "Default", "Eq", "PartialEq"}
    for name, declaration in data["cpython_hook_records"].items():
        fields = declaration.get("fields", [])
        variants = declaration.get("variants", [])
        transparent = declaration.get("transparent")
        traits = declaration.get("derive", [])
        public = declaration.get("public", True)
        if (
            not re.fullmatch(r"[A-Z][A-Za-z0-9]*", name)
            or sum(map(bool, (fields, variants, transparent))) != 1
            or not set(traits) <= derives
            or len(traits) != len(set(traits))
            or not declaration.keys()
            <= {
                "fields",
                "variants",
                "transparent",
                "derive",
                "doc",
                "public",
                "base_handles",
            }
        ):
            raise LayoutError(f"invalid runtime hook record {name}")
        lines.extend(f"/// {line}" for line in declaration.get("doc", "").splitlines())
        representation = "transparent" if transparent else "C"
        lines.append(f"#[repr({representation})]")
        if traits:
            lines.append(f"#[derive({', '.join(traits)})]")
        visibility = "pub " if public else ""
        if transparent:
            if not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_:]*", transparent):
                raise LayoutError(f"invalid transparent runtime hook carrier {name}")
            lines.append(f"{visibility}struct {name}({transparent});")
        elif variants:
            lines.append(f"{visibility}enum {name} {{")
            names: set[str] = set()
            for variant in variants:
                field = variant["name"]
                payload = variant.get("payload")
                if (
                    not re.fullmatch(r"[A-Z][A-Za-z0-9]*", field)
                    or field in names
                    or (
                        payload
                        and not re.fullmatch(
                            r"(?:\*(?:mut|const) )?[A-Za-z_][A-Za-z0-9_:]*",
                            payload,
                        )
                    )
                ):
                    raise LayoutError(f"invalid {name} variant {field}")
                names.add(field)
                suffix = f"({payload})" if payload else ""
                lines.append(f"    {field}{suffix},")
            lines.append("}")
        else:
            lines.append(f"{visibility}struct {name} {{")
            types: dict[str, str] = {}
            for definition in fields:
                field = definition["name"]
                carrier = definition["type"]
                if (
                    not re.fullmatch(r"[a-z_][a-z0-9_]*", field)
                    or field in types
                    or not re.fullmatch(
                        r"(?:[A-Za-z_0-9:<>, *;\[\]]|\.len\(\))+", carrier
                    )
                ):
                    raise LayoutError(f"invalid {name} field {field}")
                types[field] = carrier
                lines.extend(
                    f"    /// {line}" for line in definition.get("doc", "").splitlines()
                )
                visibility = "pub " if definition.get("public", True) else ""
                lines.append(f"    {visibility}{field}: {carrier},")
            lines.append("}")
            if base_handles := declaration.get("base_handles"):
                if (
                    len(base_handles) > 32
                    or len(base_handles) != len(set(base_handles))
                    or any(types.get(field) != "u64" for field in base_handles)
                ):
                    raise LayoutError(f"invalid base handle mask for {name}")
                masks = [
                    f"EXCEPTION_SNAPSHOT_{field.upper()}" for field in base_handles
                ]
                lines.extend(
                    f"pub const {mask}: u32 = 1 << {index};"
                    for index, mask in enumerate(masks)
                )
                lines.extend(
                    [
                        f"pub const EXCEPTION_BASE_FIELD_MASKS: [u32; {len(masks)}] = [",
                        *(f"    {mask}," for mask in masks),
                        "];",
                        f"impl {name} {{",
                        "    fn base_payloads(&self) -> [u64; EXCEPTION_BASE_FIELD_MASKS.len()] {",
                        "        ["
                        + ", ".join(f"self.{field}" for field in base_handles)
                        + "]",
                        "    }",
                        "}",
                    ]
                )
        lines.append("")
    return lines


def _render_hook_vtable(data: dict) -> list[str]:
    table = data["cpython_runtime_hooks"]
    magic = table["magic"]
    version = table["version"]
    prefix = [("abi_magic", "u64"), ("abi_version", "u32"), ("struct_size", "u32")]
    scalar_fields = prefix + [("abi_identity", "RuntimeHookTableIdentity")]
    known_fields = {name for name, _ in scalar_fields}
    table_rows = [
        "// Admission reads this scalar prefix before it reads any callback.",
        "#[repr(C)]",
        "struct RuntimeHooksPrefix {",
        *(f"    {name}: {carrier}," for name, carrier in prefix),
        "}",
        "",
        "/// Exact runtime callback contract across independently built crates.",
        "#[repr(transparent)]",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "pub struct RuntimeHookTableIdentity(u64);",
        "",
        "/// Vtable of runtime-provided object-allocation and inspection hooks.",
        "#[derive(Clone, Copy)]",
        "#[repr(C)]",
        "pub struct RuntimeHooks {",
        *(f"    pub {name}: {carrier}," for name, carrier in scalar_fields),
    ]

    def render_signature(row: dict) -> str:
        identity = row["name"]
        args: list[str] = []
        arg_names: set[str] = set()
        for name, carrier in row["args"]:
            if not re.fullmatch(
                r"(?:\*(?:const|mut) )*(?:Option<)?[a-zA-Z_0-9:]+>?", carrier
            ):
                raise LayoutError(
                    f"invalid carrier for runtime hook {identity}: {carrier}"
                )
            if name:
                if not re.fullmatch(r"[a-z_][a-z_0-9]*", name) or name in arg_names:
                    raise LayoutError(
                        f"invalid parameter name in runtime hook {identity}"
                    )
                arg_names.add(name)
            args.append(f"{name}: {carrier}" if name else carrier)
        result = row.get("result")
        if result and not re.fullmatch(r"(?:\*(?:const|mut) )*[a-zA-Z_0-9:]+", result):
            raise LayoutError(f"invalid result for runtime hook {identity}: {result}")
        returns = f" -> {result}" if result else ""
        return f'unsafe extern "C" fn({", ".join(args)}){returns}'

    wire_signatures: list[tuple] = []
    lines: list[str] = []
    for nested in table["callback_carriers"]:
        name = nested["name"]
        if not re.fullmatch(r"[A-Z][a-zA-Z0-9]*", name):
            raise LayoutError(f"invalid runtime hook callback carrier {name}")
        lines.append(f"pub type {name} = {render_signature(nested)};")
        wire_signatures.append(
            (name, [carrier for _, carrier in nested["args"]], nested.get("result"))
        )
    callback_groups: dict[bool, list[str]] = {False: [], True: []}
    for hook in table["callbacks"]:
        name = hook["name"]
        optional = hook.get("optional", False)
        if not re.fullmatch(r"[a-z][a-z_0-9]*", name) or name in known_fields:
            raise LayoutError(f"duplicate or invalid runtime hook {name}")
        known_fields.add(name)
        callback_groups[optional].append(name)
        wire_signatures.append(
            (
                name,
                optional,
                [carrier for _, carrier in hook["args"]],
                hook.get("result"),
            )
        )
        table_rows.extend(
            f"    // {line}" for line in hook.get("notes", "").splitlines()
        )
        table_rows.extend(
            f"    /// {line}" for line in hook.get("doc", "").splitlines()
        )
        signature = render_signature(hook)
        if optional:
            signature = f"Option<{signature}>"
        table_rows.append(f"    pub {name}: {signature},")
    if (
        not callback_groups[False]
        or not 0 < magic < (1 << 64)
        or not 0 < version < (1 << 32)
    ):
        raise LayoutError("invalid runtime hook table admission")
    table_rows.extend(["}", ""])
    lines.extend(table_rows)

    schema = [
        wire_signatures,
        [
            (
                name,
                item["representation"],
                [(entry["name"], entry["value"]) for entry in item["variants"]],
            )
            for name, item in data["cpython_hook_enums"].items()
        ],
        [
            (
                name,
                [(field["name"], field["type"]) for field in item.get("fields", [])],
                item.get("variants"),
                item.get("transparent"),
                item.get("base_handles"),
            )
            for name, item in data["cpython_hook_records"].items()
        ],
        {
            name: data[name]
            for name in (
                "builtin_type_tags",
                "c_heap_header",
                "cpython_buffer",
                "cpython_dict",
                "cpython_module",
                "cpython_refcount",
                "cpython_scalar",
                "cpython_sequence",
                "cpython_thread_state",
                "cpython_type",
                "cpython_type_spec",
            )
        },
    ]
    schema_bytes = json.dumps(schema, sort_keys=True, separators=(",", ":")).encode()
    schema_id = int.from_bytes(sha256(schema_bytes).digest()[:8], "little")
    carriers = [
        "RuntimeHooks",
        "RuntimeHooksPrefix",
        "PythonVersionInfo",
        "MoltBufferView",
        "crate::abi_types::PyObject",
        "crate::abi_types::PyTypeObject",
        "crate::abi_types::PyThreadState",
        *data["cpython_hook_records"],
    ]
    lines.extend(
        [
            f"pub const RUNTIME_HOOKS_ABI_MAGIC: u64 = 0x{magic:016x};",
            f"pub const RUNTIME_HOOKS_ABI_VERSION: u32 = {version};",
            "",
            "impl RuntimeHookTableIdentity {",
            "    pub const CURRENT: Self = Self(molt_codegen_abi::fingerprint_words([",
            f"        0x{schema_id:016x},",
            "        molt_codegen_abi::NameId::ABI_FINGERPRINT,",
            "        molt_codegen_abi::GENERATED_OBJECT_ABI_FACTS.fingerprint(),",
            "        molt_codegen_abi::MOLT_REFCOUNT_ATOMIC as u64,",
            *(
                f"        ::core::mem::{fact}::<{carrier}>() as u64,"
                for carrier in carriers
                for fact in ("size_of", "align_of")
            ),
            *(
                f"        ::core::mem::offset_of!({name}, {field['name']}) as u64,"
                for name, item in data["cpython_hook_records"].items()
                for field in item.get("fields", [])
            ),
            "    ]));",
            "}",
            "",
            "const _: () = {",
            *(
                f"    assert!(::core::mem::offset_of!(RuntimeHooks, {field}) == "
                f"::core::mem::offset_of!(RuntimeHooksPrefix, {field}));"
                for field, _ in prefix
            ),
            "    assert!(::core::mem::offset_of!(RuntimeHooks, abi_identity) ==",
            "        ::core::mem::size_of::<RuntimeHooksPrefix>());",
            "};",
            "",
            "/// Apply the exact vtable inventory to an ABI fixture assertion.",
            "#[doc(hidden)]",
            "#[macro_export]",
            "macro_rules! with_runtime_hook_fields {",
            "    ($consume:ident { $($arguments:tt)* }) => {",
            "        $consume!($($arguments)*;",
            f"            scalar {{ {', '.join(name for name, _ in scalar_fields)} }}",
            "            required {",
            *(f"                {name}," for name in callback_groups[False]),
            "            }",
            "            optional {",
            *(f"                {name}," for name in callback_groups[True]),
            "            }",
            "        )",
            "    };",
            "}",
            "",
        ]
    )
    return lines


def _render_hook_layout(data: dict) -> str:
    representations = {
        "u8": (0, (1 << 8) - 1),
        "u32": (0, (1 << 32) - 1),
        "i32": (-(1 << 31), (1 << 31) - 1),
        "C": (0, (1 << 31) - 1),
    }
    lines = [
        f"// {GENERATED_BANNER} Source: runtime/runtime_abi.toml.",
        "",
    ]
    for name, declaration in data["cpython_hook_enums"].items():
        representation = declaration["representation"]
        variants = declaration["variants"]
        decode = declaration.get("decode", False)
        inventory = declaration.get("inventory")
        if (
            not re.fullmatch(r"[A-Z][A-Za-z0-9]*", name)
            or representation not in representations
            or not variants
            or (representation == "C" and decode)
            or (inventory is not None and not re.fullmatch(r"[A-Z]+", inventory))
            or not declaration.keys()
            <= {"representation", "variants", "decode", "inventory", "debug", "doc"}
        ):
            raise LayoutError(f"invalid runtime hook selector {name}")
        minimum, maximum = representations[representation]
        variants_by_name = {variant["name"] for variant in variants}
        variants_by_value = {variant["value"] for variant in variants}
        if (
            len(variants_by_name) != len(variants)
            or len(variants_by_value) != len(variants)
            or any(
                not re.fullmatch(r"[A-Z][A-Za-z0-9]*", variant["name"])
                or type(variant["value"]) is not int
                or not minimum <= variant["value"] <= maximum
                or not variant.keys() <= {"name", "value", "doc"}
                for variant in variants
            )
        ):
            raise LayoutError(f"invalid variants for runtime hook selector {name}")
        lines.extend(f"/// {line}" for line in declaration.get("doc", "").splitlines())
        derives = ["Clone", "Copy", "Eq", "PartialEq"]
        if declaration.get("debug", True):
            derives.insert(2, "Debug")
        lines.extend(
            [
                f"#[repr({representation})]",
                f"#[derive({', '.join(derives)})]",
                f"pub enum {name} {{",
            ]
        )
        for variant in variants:
            lines.extend(
                f"    /// {line}" for line in variant.get("doc", "").splitlines()
            )
            lines.append(f"    {variant['name']} = {variant['value']},")
        lines.append("}")
        if decode or inventory:
            lines.append(f"impl {name} {{")
            if inventory is not None:
                lines.extend(
                    [
                        f"    pub const {inventory}: [Self; {len(variants)}] = [",
                        *(f"        Self::{variant['name']}," for variant in variants),
                        "    ];",
                    ]
                )
            if decode:
                lines.extend(
                    [
                        "    #[inline]",
                        f"    pub const fn from_abi(value: {representation}) -> Option<Self> {{",
                        "        match value {",
                        *(
                            f"            {variant['value']} => Some(Self::{variant['name']}),"
                            for variant in variants
                        ),
                        "            _ => None,",
                        "        }",
                        "    }",
                    ]
                )
            lines.append("}")
        lines.append("")
    lines.extend(_render_hook_records(data))
    lines.extend(_render_hook_vtable(data))
    return "\n".join(lines)


def generated_outputs() -> dict[Path, str]:
    """Each output path mapped to its exact generated text."""
    authority = parse_rust_authority(AUTHORITY_RS.read_text(encoding="utf-8"))
    with ABI_MANIFEST.open("rb") as manifest:
        runtime_abi = tomllib.load(manifest)
    rust_scalar, c_scalar = _render_scalar_layout(runtime_abi)
    rust_type_layout, c_type_layout = _render_type_layout(runtime_abi)
    authority |= parse_rust_authority(rust_scalar) | parse_rust_authority(
        rust_type_layout
    )
    rust_thread_state, c_thread_state = _render_thread_state(runtime_abi)
    rust_inspection, c_inspection = _render_inspection_layout(runtime_abi, authority)
    rust_unicode, c_unicode = _render_unicode_layout(runtime_abi, authority)
    rust_sequence, c_sequence = _render_sequence_layout(runtime_abi, authority)
    rust_callable, c_callable = _render_callable_layout(runtime_abi, authority)
    rust_bytearray, c_bytearray = _render_bytearray_layout(runtime_abi, authority)
    rust_dict, c_dict = _render_dictionary_layout(runtime_abi, authority)
    rust_exception, c_exception = _render_exception_layout(runtime_abi)
    rust_descriptor, c_descriptor = _render_descriptor_layout(runtime_abi, authority)
    rust_module, c_module = _render_module_layout(runtime_abi, authority)
    rust_type_spec, c_type_spec = _render_type_spec_layout(runtime_abi, authority)
    rust_buffer, c_buffer, c_molt_buffer = _render_buffer_layout(runtime_abi, authority)
    rust_capsule, c_capsule, c_datetime = _render_capsule_layout(runtime_abi, authority)
    date = runtime_abi["cpython_datetime"]
    c_api_imports = {date["import_macro"]: date["capsule_name"].split(".", 1)[0]}
    authority |= (
        parse_rust_authority(rust_buffer)
        | parse_rust_authority(rust_capsule)
        | parse_rust_authority(rust_exception)
        | parse_rust_authority(rust_descriptor)
        | parse_rust_authority(rust_module)
        | parse_rust_authority(rust_type_spec)
    )
    return {
        RUST_HOOK_LAYOUT: rustfmt_source(
            _render_hook_layout(runtime_abi), label="runtime hook layout"
        ),
        GENERATED_H: emit_header(authority),
        TYPE_LAYOUT_H: emit_header(authority, type_shell=True),
        C_TYPE_ABI_H: c_type_layout,
        RUST_TYPE_ABI_LAYOUT: rustfmt_source(
            rust_type_layout, label="CPython type layout"
        ),
        C_HEAP_LAYOUT_H: render_c_heap_header(runtime_abi),
        C_VIEW_LAYOUT_H: render_c_cpython_refcount(runtime_abi),
        C_LONG_LAYOUT_H: render_c_cpython_long(runtime_abi),
        C_SCALAR_LAYOUT_H: c_scalar,
        C_SOURCE_RECORDS_H: _render_source_records(runtime_abi),
        C_GIL_STATE_H: _render_gil_state(runtime_abi),
        RUST_SCALAR_LAYOUT: rustfmt_source(rust_scalar, label="CPython scalar"),
        RUST_RICH_COMPARE: rustfmt_source(
            _render_rich_compare(runtime_abi), label="CPython rich comparison"
        ),
        C_INSPECTION_LAYOUT_H: c_inspection,
        RUST_INSPECTION_LAYOUT: rustfmt_source(
            rust_inspection, label="CPython inspection"
        ),
        C_UNICODE_LAYOUT_H: c_unicode,
        RUST_UNICODE_LAYOUT: rustfmt_source(rust_unicode, label="CPython Unicode"),
        C_SEQUENCE_LAYOUT_H: c_sequence,
        RUST_SEQUENCE_LAYOUT: rustfmt_source(rust_sequence, label="CPython sequences"),
        C_CALLABLE_LAYOUT_H: c_callable,
        RUST_CALLABLE_LAYOUT: rustfmt_source(rust_callable, label="CPython callables"),
        C_BYTEARRAY_LAYOUT_H: c_bytearray,
        RUST_BYTEARRAY_LAYOUT: rustfmt_source(
            rust_bytearray, label="CPython bytearray"
        ),
        C_DICTIONARY_LAYOUT_H: c_dict,
        RUST_DICTIONARY_LAYOUT: rustfmt_source(rust_dict, label="CPython dictionary"),
        C_EXCEPTION_LAYOUT_H: c_exception,
        RUST_EXCEPTION_LAYOUT: rustfmt_source(
            rust_exception, label="CPython exceptions"
        ),
        C_DESCRIPTOR_LAYOUT_H: c_descriptor,
        RUST_DESCRIPTOR_LAYOUT: rustfmt_source(
            rust_descriptor, label="CPython descriptors"
        ),
        C_MODULE_LAYOUT_H: c_module,
        RUST_MODULE_LAYOUT: rustfmt_source(rust_module, label="CPython modules"),
        C_TYPE_SPEC_LAYOUT_H: c_type_spec,
        RUST_TYPE_SPEC_LAYOUT: rustfmt_source(
            rust_type_spec, label="CPython type specs"
        ),
        RUST_BRIDGE_KINDS: _render_bridge_kinds(runtime_abi),
        C_BUFFER_LAYOUT_H: c_buffer,
        C_MOLT_BUFFER_LAYOUT_H: c_molt_buffer,
        RUST_BUFFER_LAYOUT: rustfmt_source(rust_buffer, label="CPython buffer"),
        C_CAPSULE_LAYOUT_H: c_capsule,
        C_DATETIME_LAYOUT_H: c_datetime,
        RUST_CAPSULE_LAYOUT: rustfmt_source(rust_capsule, label="CPython capsule"),
        PYTHON_C_API_IMPORTS: (
            "# Generated by tools/gen_cpython_abi_layout.py from runtime/runtime_abi.toml.\n"
            f"MODULE_BY_C_API_IMPORT = {json.dumps(c_api_imports)}\n"
        ),
        C_THREAD_STATE_H: c_thread_state,
        RUST_THREAD_STATE: rustfmt_source(
            rust_thread_state, label="CPython thread state"
        ),
    }


def main(argv: list[str] | None = None) -> int:
    return generator_main(generated_outputs, argv, description=__doc__)


if __name__ == "__main__":
    raise SystemExit(main())
