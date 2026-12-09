"""Render the object header facts read by the runtime and code generators."""

from __future__ import annotations

import hashlib
import json
import re

from tools.wasm_abi_gen.manifest import WasmAbiManifestError


def _align(offset: int, alignment: int) -> int:
    return (offset + alignment - 1) & -alignment


def _header_layout(data: dict) -> tuple[int, int, dict[str, int], dict[str, int]]:
    layout = data["object_header"]
    fields = layout["fields"]
    alignment = layout["alignment"]
    if (
        [field["name"] for field in fields]
        != ["type_id", "refcount", "flags", "size_class", "aux_kind", "aux"]
        or alignment not in (4, 8, 16)
        or any(field["bytes"] not in (1, 2, 4, 8) for field in fields)
    ):
        raise WasmAbiManifestError("invalid object_header fields or alignment")

    offsets: dict[str, int] = {}
    widths: dict[str, int] = {}
    end = 0
    for field in fields:
        name, width = field["name"], field["bytes"]
        end = _align(end, width)
        offsets[name] = end
        widths[name] = width
        end += width
    size = _align(end, alignment)
    return size, alignment, offsets, widths


def lean_header_facts(data: dict) -> dict[str, int]:
    size, _, offsets, _ = _header_layout(data)
    return {
        "HEADER_SIZE_BYTES": size,
        "HEADER_REFCOUNT_FROM_START": offsets["refcount"],
        "HEADER_TYPE_ID_FROM_START": offsets["type_id"],
    }


def render_rust_header(data: dict) -> str:
    layout = data["object_header"]
    size, alignment, offsets, widths = _header_layout(data)

    canonical = json.dumps(layout, sort_keys=True, separators=(",", ":")).encode()
    fingerprint = int.from_bytes(hashlib.sha256(canonical).digest()[:8], "big")
    lines = [
        f"pub const HEADER_LAYOUT_FINGERPRINT: u64 = 0x{fingerprint:016x};",
        f"pub const HEADER_SIZE_BYTES: i32 = {size};",
        f"pub const HEADER_ALLOC_ALIGN_BYTES: usize = {alignment};",
    ]
    for name, offset in offsets.items():
        lines.append(f"pub const HEADER_{name.upper()}_OFFSET: i32 = {offset - size};")

    # These aggregate loads and stores are valid only for little-endian
    # targets and genuinely adjacent fields within the chosen access width.
    for base, field, access_bytes in (
        ("type_id", "refcount", 8),
        ("flags", "size_class", 8),
        ("flags", "aux_kind", 8),
        ("size_class", "aux_kind", 4),
    ):
        displacement = offsets[field] - offsets[base]
        if not 0 < displacement <= access_bytes - widths[field]:
            raise WasmAbiManifestError(
                f"object header {base}/{field} no longer fits a packed load"
            )
        lines.append(
            f"pub const HEADER_{base.upper()}_{field.upper()}_SHIFT: u32 = "
            f"{displacement * 8};"
        )

    lines.extend(
        f"pub const HEADER_AUX_KIND_{name.upper()}: u16 = {kind};"
        for kind, name in enumerate(layout["aux_kinds"])
    )
    class_tag_mask = (1 << layout["class_word_tag_bits"]) - 1
    borrowed = layout["class_word_borrowed"]
    if not 0 < borrowed <= class_tag_mask:
        raise WasmAbiManifestError("borrowed class encoding exceeds its tag field")
    lines.extend(
        [
            f"pub const HEADER_CLASS_WORD_BORROWED: u64 = {borrowed};",
            f"pub const HEADER_CLASS_WORD_TAG_MASK: u64 = {class_tag_mask};",
            "pub const HEADER_CLASS_WORD_BITS_MASK: u64 = !HEADER_CLASS_WORD_TAG_MASK;",
        ]
    )
    flags = layout["flags"]
    names = [name for aliases in flags for name in aliases]
    if (
        len(flags) != widths["flags"] * 8
        or any(not aliases for aliases in flags)
        or len(names) != len(set(names))
        or any(not re.fullmatch(r"[a-z][a-z0-9_]*", name) for name in names)
    ):
        raise WasmAbiManifestError("invalid object_header flag assignments")
    # These flags are read on disjoint object kinds. Every other flag needs
    # its own bit, even when its current consumers happen to be independent.
    disjoint_class_flags = {"has_instance_dict", "class_declares_finalizer"}
    if any(len(aliases) > 1 and set(aliases) != disjoint_class_flags for aliases in flags):
        raise WasmAbiManifestError("invalid object_header flag alias")
    for bit, aliases in enumerate(flags):
        for name in aliases:
            lines.append(f"pub const HEADER_FLAG_{name.upper()}: u32 = 1 << {bit};")

    custody_flags = layout["refcount_custody_flags"]
    custody_bit = layout["refcount_custody_bit"]
    window_bits = layout["compiled_refcount_window_bits"]
    if (
        not custody_flags
        or any(name not in names for name in custody_flags)
        or not 0 < window_bits < custody_bit == widths["refcount"] * 8 - 1
    ):
        raise WasmAbiManifestError("invalid object_header refcount custody scheme")
    custody = " | ".join(f"HEADER_FLAG_{name.upper()}" for name in custody_flags)
    lines.extend(
        [
            "pub const IMMORTAL_REFCOUNT: u32 = u32::MAX;",
            f"pub const REFCOUNT_RUNTIME_CUSTODY: u32 = 1 << {custody_bit};",
            "pub const REFCOUNT_OWNER_MASK: u32 = !REFCOUNT_RUNTIME_CUSTODY;",
            "pub const REFCOUNT_OWNER_LIMIT: u32 = REFCOUNT_OWNER_MASK;",
            f"pub const HEADER_FLAGS_REFCOUNT_CUSTODY: u32 = {custody};",
            f"pub const COMPILED_PLAIN_REFCOUNT_WINDOW: u64 = 1 << {window_bits};",
        ]
    )
    # The runtime supplies the synchronization-aware storage types. Emit the
    # struct in its owning module so field visibility and inherent methods
    # stay there while physical layout remains a projection of this schema.
    storage_types = {"refcount": "$ref_count", "flags": "$flags", "aux": "$aux"}
    rust_members = {
        field: ("ref_count" if field == "refcount" else field) for field in widths
    }
    lines.extend(
        [
            "",
            "/// Declare the managed heap header with the runtime's storage types.",
            "#[macro_export]",
            "macro_rules! define_molt_header {",
            "    ($ref_count:ty, $flags:ty, $aux:ty $(,)?) => {",
            "        #[repr(C)]",
            "        pub struct MoltHeader {",
        ]
    )
    for field, width in widths.items():
        visibility = "" if field in ("refcount", "flags") else "pub "
        storage = storage_types.get(field, f"u{width * 8}")
        lines.append(f"            {visibility}{rust_members[field]}: {storage},")
    lines.extend(
        [
            "        }",
            "",
            "        const _: () = {",
            "            use ::core::mem::{align_of, offset_of, size_of};",
            "            assert!(size_of::<MoltHeader>() == $crate::HEADER_SIZE_BYTES as usize);",
            "            assert!(align_of::<MoltHeader>() <= $crate::HEADER_ALLOC_ALIGN_BYTES);",
            "            assert!(size_of::<MoltHeader>().is_multiple_of($crate::HEADER_ALLOC_ALIGN_BYTES));",
        ]
    )
    for field, storage in storage_types.items():
        lines.append(f"            assert!(size_of::<{storage}>() == {widths[field]});")
    for field, member in rust_members.items():
        lines.extend(
            [
                "            assert!(",
                f"                offset_of!(MoltHeader, {member}) as i32",
                f"                    == $crate::HEADER_SIZE_BYTES + $crate::HEADER_{field.upper()}_OFFSET",
                "            );",
            ]
        )
    lines.extend(["        };", "    };", "}"])
    return "\n".join(lines) + "\n"
