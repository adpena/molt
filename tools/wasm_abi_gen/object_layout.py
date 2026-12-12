"""Render object layout facts shared by the runtime and code generators."""

from __future__ import annotations

import hashlib
import json
import re

from tools.gen_runtime_names import load_names
from tools.op_kinds.render_wire import variant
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


def render_rust_object_identity(data: dict) -> str:
    identity = data["generated_object_identity"]
    revision = identity["revision"]
    fingerprint = identity["fingerprint"]
    if (
        type(revision) is not int
        or not 1 <= revision <= 0xFFFF_FFFF
        or not isinstance(fingerprint, str)
        or not re.fullmatch(r"[a-f0-9]{16}", fingerprint)
    ):
        raise WasmAbiManifestError("invalid generated_object_identity")
    return (
        f"pub const GENERATED_OBJECT_ABI_FINGERPRINT: u64 = 0x{fingerprint};\n"
        f"pub const GENERATED_OBJECT_ABI_REVISION: u32 = {revision};\n\n"
        "/// Name the link witness shared by compiled code and its runtime.\n"
        "#[macro_export]\n"
        "macro_rules! generated_object_abi_link_symbol {\n"
        "    ($mode:literal) => {\n"
        f'        concat!("molt_generated_object_abi_{fingerprint}_", $mode, "_v{revision}")\n'
        "    };\n"
        "}\n"
    )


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
    if any(
        len(aliases) > 1 and set(aliases) != disjoint_class_flags for aliases in flags
    ):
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


def render_rust_sequence_storage(data: dict) -> str:
    layout = data["sequence_storage"]
    width = layout["word_bytes"]
    vector = layout["vector_words"]
    tracked = layout["tracked_prefix"]
    tuple_words = layout["tuple_words"]
    list_pointer_words = layout["list_object_pointer_words"]
    specialized_list_pointer_words = layout["specialized_list_object_pointer_words"]
    trailer_words = layout["list_object_trailer_words"]
    if (
        width != 8
        or vector != ["data", "len", "cap"]
        or tracked != ["mutation_epoch", "heap_edges"]
        or tuple_words != ["len"]
        or list_pointer_words != ["storage", "reserved"]
        or specialized_list_pointer_words != ["storage"]
        or trailer_words != 1
    ):
        raise WasmAbiManifestError("invalid sequence_storage word layout")
    lines = [
        f"pub const SEQUENCE_STORAGE_WORD_BYTES: usize = {width};",
        "pub const SEQUENCE_STORAGE_WORD_SHIFT: u32 = SEQUENCE_STORAGE_WORD_BYTES.ilog2();",
    ]
    for index, field in enumerate(vector):
        lines.append(
            f"pub const LIST_STORAGE_{field.upper()}_OFFSET: i32 = {index * width};"
        )
    for index, field in enumerate(tracked):
        offset = (index - len(tracked)) * width
        lines.append(f"pub const LIST_STORAGE_{field.upper()}_OFFSET: i32 = {offset};")
    lines.extend(
        [
            f"pub const LIST_STORAGE_BYTES: usize = {len(vector) * width};",
            f"pub const TUPLE_STORAGE_LEN_OFFSET: i32 = {tuple_words.index('len') * width};",
            f"pub const TUPLE_STORAGE_ITEMS_OFFSET: i32 = {len(tuple_words) * width};",
            f"pub const LIST_OBJECT_STORAGE_OFFSET: i32 = {list_pointer_words.index('storage') * width};",
            f"pub const LIST_OBJECT_POINTER_WORDS: usize = {len(list_pointer_words)};",
            f"pub const SPECIALIZED_LIST_OBJECT_POINTER_WORDS: usize = {len(specialized_list_pointer_words)};",
            f"pub const LIST_OBJECT_TRAILER_WORDS: usize = {trailer_words};",
            "pub const LIST_INLINE_OWNER_OFFSET: usize =",
            "    LIST_OBJECT_POINTER_WORDS * ::core::mem::size_of::<usize>();",
            "pub const LIST_OBJECT_PAYLOAD_BYTES: usize =",
            "    LIST_INLINE_OWNER_OFFSET + LIST_OBJECT_TRAILER_WORDS * SEQUENCE_STORAGE_WORD_BYTES;",
            "pub const SPECIALIZED_LIST_OBJECT_PAYLOAD_BYTES: usize =",
            "    SPECIALIZED_LIST_OBJECT_POINTER_WORDS * ::core::mem::size_of::<usize>()",
            "        + LIST_OBJECT_TRAILER_WORDS * SEQUENCE_STORAGE_WORD_BYTES;",
            "",
            "/// Declare the common storage slot of boxed and specialized lists.",
            "#[macro_export]",
            "macro_rules! define_list_storage_slot {",
            "    () => {",
            "        #[repr(transparent)]",
            "        struct ListStorageSlot<T> {",
            "            storage: *mut T,",
            "        }",
            "",
            "        const _: () = assert!(",
            "            ::core::mem::offset_of!(ListStorageSlot<u8>, storage) as i32",
            "                == $crate::LIST_OBJECT_STORAGE_OFFSET",
            "        );",
            "    };",
            "}",
            "",
            "/// Declare the fixed, pointer-width-independent vector wire layout.",
            "#[macro_export]",
            "macro_rules! define_molt_vec {",
            "    () => {",
            "        #[repr(C)]",
            "        pub struct MoltVec<T> {",
        ]
    )
    for field in vector:
        storage = "::core::ptr::NonNull<T>" if field == "data" else "usize"
        lines.extend(
            [
                f"            {field}: {storage},",
                '            #[cfg(target_pointer_width = "32")]',
                f"            _{field}_high: u32,",
            ]
        )
    lines.extend(
        [
            "        }",
            "",
            "        const _: () = {",
            "            use ::core::mem::{offset_of, size_of};",
            "            assert!(size_of::<MoltVec<u64>>() == $crate::LIST_STORAGE_BYTES);",
        ]
    )
    for field in vector:
        lines.extend(
            [
                "            assert!(",
                f"                offset_of!(MoltVec<u64>, {field}) as i32",
                f"                    == $crate::LIST_STORAGE_{field.upper()}_OFFSET",
                "            );",
            ]
        )
    lines.extend(
        [
            "        };",
            "    };",
            "}",
            "",
            "/// Declare the inline tuple length and trailing item array.",
            "#[macro_export]",
            "macro_rules! define_tuple_storage {",
            "    () => {",
            "        #[repr(C)]",
            "        pub(crate) struct TupleStorage {",
        ]
    )
    lines.extend(f"            {field}: u64," for field in tuple_words)
    lines.extend(
        [
            "            items: [u64; 0],",
            "        }",
            "",
            "        const _: () = {",
            "            use ::core::mem::{offset_of, size_of};",
            "            assert!(offset_of!(TupleStorage, len) as i32 == $crate::TUPLE_STORAGE_LEN_OFFSET);",
            "            assert!(offset_of!(TupleStorage, items) as i32 == $crate::TUPLE_STORAGE_ITEMS_OFFSET);",
            "            assert!(size_of::<TupleStorage>() as i32 == $crate::TUPLE_STORAGE_ITEMS_OFFSET);",
            "        };",
            "    };",
            "}",
        ]
    )
    return "\n".join(lines) + "\n"


def render_rust_iterator_storage(data: dict) -> str:
    layout = data["iterator_storage"]
    prefix = layout["prefix"]
    forward = layout["forward"]
    weak_container = layout["weak_container"]
    range_fields = layout["range"]
    if (
        prefix != ["target", "index"]
        or forward != ["cached_tuple"]
        or weak_container != ["expected_version", "projection"]
        or range_fields != ["start", "stop", "step"]
    ):
        raise WasmAbiManifestError("invalid iterator_storage fields")
    pointer_fields = {"index", "cached_tuple"}
    fields_in_order = [*prefix, *forward, *weak_container]
    lines = []
    offset: list[str] = []
    for fields, extent in (
        (prefix, "REVERSED_PAYLOAD_BYTES"),
        (forward, "ITER_PAYLOAD_BYTES"),
        (weak_container, "WEAK_ITER_PAYLOAD_BYTES"),
    ):
        for field in fields:
            dtype = "i32" if field in prefix else "usize"
            value = " + ".join(offset) if offset else "0"
            if offset and dtype == "i32":
                value = f"({value}) as i32" if len(offset) > 1 else f"{value} as i32"
            lines.append(f"pub const ITER_{field.upper()}_OFFSET: {dtype} = {value};")
            offset.append(
                "::core::mem::size_of::<usize>()"
                if field in pointer_fields
                else "SEQUENCE_STORAGE_WORD_BYTES"
            )
        lines.append(f"pub const {extent}: usize = {' + '.join(offset)};")
    lines.append("pub const ITER_EXHAUSTED: usize = usize::MAX;")
    lines.extend(
        [
            "",
            "/// Owned boxed endpoints and step of a range payload.",
            "#[repr(C)]",
            "pub struct RangePayload {",
            *(f"    pub {field}: u64," for field in range_fields),
            "}",
            "",
        ]
    )
    for field in range_fields:
        lines.append(
            f"pub const RANGE_{field.upper()}_OFFSET: i32 ="
            f" ::core::mem::offset_of!(RangePayload, {field}) as i32;"
        )
    # Hash both shipped iterator layouts. One native link revision also
    # governs the wasm witness, while pointer widths remain target facts.
    facts = []
    word = data["sequence_storage"]["word_bytes"]
    for ptr in (4, 8):
        widths = [ptr if field in pointer_fields else word for field in fields_in_order]
        facts.extend(sum(widths[:index]) for index in range(len(widths) + 1))
    facts.extend(index * word for index in range(len(range_fields) + 1))
    lines.extend(
        ["", "pub const ITERATOR_PAYLOAD_ABI: u64 = crate::fingerprint_words(["]
        + [f"    {fact}," for fact in facts]
        + ["]);"]
    )
    return "\n".join(lines) + "\n"


def render_rust_buffer2d_layout(data: dict) -> str:
    layout = data["buffer2d_storage"]
    dimensions = layout["dimension_words"]
    tags = (layout["boxed_tag"], layout["packed_tag"])
    if (
        dimensions != ["rows", "cols"]
        or any(type(tag) is not int or not 0 < tag < (1 << 64) for tag in tags)
        or len(set(tags)) != len(tags)
    ):
        raise WasmAbiManifestError("invalid buffer2d_storage fields or tags")
    word = data["sequence_storage"]["word_bytes"]
    lines = [
        f"pub const BUFFER2D_{field.upper()}_OFFSET: i32 = {index * word};"
        for index, field in enumerate(dimensions)
    ]
    lines.extend(
        [
            f"pub const BUFFER2D_STORAGE_TAG_OFFSET: i32 = {len(dimensions) * word};",
            "pub const BUFFER2D_STORAGE_DATA_OFFSET: i32 =",
            "    BUFFER2D_STORAGE_TAG_OFFSET + SEQUENCE_STORAGE_WORD_BYTES as i32;",
            f"pub const BUFFER2D_STORAGE_BOXED: u64 = {tags[0]};",
            f"pub const BUFFER2D_STORAGE_PACKED: u64 = {tags[1]};",
            "pub const BUFFER2D_STORAGE_BYTES: usize = SEQUENCE_STORAGE_WORD_BYTES + LIST_STORAGE_BYTES;",
            "pub const BUFFER2D_PAYLOAD_BYTES: usize =",
            "    BUFFER2D_STORAGE_TAG_OFFSET as usize + BUFFER2D_STORAGE_BYTES;",
            "pub const BUFFER2D_STORAGE_ABI: u64 = crate::fingerprint_words([",
            "    BUFFER2D_STORAGE_BOXED,",
            "    BUFFER2D_STORAGE_BYTES as u64,",
            "    BUFFER2D_PAYLOAD_BYTES as u64,",
            "]);",
            "",
            "/// Declare the tagged storage around runtime-owned contiguous buffers.",
            "#[macro_export]",
            "macro_rules! define_buffer2d_storage {",
            "    ($packed:ty, $boxed:ty $(,)?) => {",
            "        #[repr(C, u64)]",
            "        pub(crate) enum Buffer2DStorage {",
            "            I64($packed) = $crate::BUFFER2D_STORAGE_PACKED,",
            "            Boxed($boxed) = $crate::BUFFER2D_STORAGE_BOXED,",
            "        }",
            "        const _: () = {",
            "            use ::core::mem::{align_of, size_of};",
            "            assert!(align_of::<$packed>() <= align_of::<u64>());",
            "            assert!(align_of::<$boxed>() <= align_of::<u64>());",
            "            assert!(size_of::<Buffer2DStorage>() == $crate::BUFFER2D_STORAGE_BYTES);",
            "        };",
            "    };",
            "}",
            "",
            "/// Declare the Buffer2D object payload with the runtime's backing.",
            "#[macro_export]",
            "macro_rules! define_buffer2d {",
            "    ($storage:ty $(,)?) => {",
            "        #[repr(C)]",
            "        pub(crate) struct Buffer2D {",
            *(f"            pub(crate) {field}: u64," for field in dimensions),
            "            pub(crate) data: $storage,",
            "        }",
            "        const _: () = {",
            "            use ::core::mem::{offset_of, size_of};",
        ]
    )
    for field in dimensions:
        lines.extend(
            [
                "            assert!(",
                f"                offset_of!(Buffer2D, {field}) as i32 == $crate::BUFFER2D_{field.upper()}_OFFSET",
                "            );",
            ]
        )
    lines.extend(
        [
            "            assert!(offset_of!(Buffer2D, data) as i32 == $crate::BUFFER2D_STORAGE_TAG_OFFSET);",
            "            assert!(size_of::<Buffer2D>() == $crate::BUFFER2D_PAYLOAD_BYTES);",
            "        };",
            "    };",
            "}",
        ]
    )
    return "\n".join(lines) + "\n"


def _c_heap_header(data: dict) -> dict:
    layout = data["c_heap_header"]
    fields = layout["fields"]
    shift = layout["kind_tag_shift"]
    width = layout["kind_tag_width"]
    if (
        len(fields) != 5
        or {row["rust"] for row in fields}
        != {"magic", "refcnt", "kind", "type_ptr", "dealloc"}
        or len({row["c"] for row in fields}) != len(fields)
        or not 0 <= shift < shift + width <= 32
        or not 0 < layout["object_tag"] < 1 << width
        or not 0 < layout["type_tag"] < 1 << width
        or layout["object_tag"] == layout["type_tag"]
        or not 0 < layout["magic"] < 1 << 64
        or not 0 < layout["immortal"] < 1 << 32
    ):
        raise WasmAbiManifestError("invalid direct C-heap layout")
    return layout


def render_rust_c_heap_header(data: dict) -> str:
    layout = _c_heap_header(data)
    shift = layout["kind_tag_shift"]
    width = layout["kind_tag_width"]
    rust_types = {
        "u64": "u64",
        "u32": "u32",
        "kind": "u32",
        "type_pointer": "*mut ::core::ffi::c_void",
        "destructor": "*const ::core::ffi::c_void",
    }
    fields = layout["fields"]
    offsets_by_pointer_size: dict[int, list[int]] = {}
    extent_by_pointer_size: dict[int, int] = {}
    for pointer in (4, 8):
        sizes = {
            "u64": 8,
            "u32": 4,
            "kind": 4,
            "type_pointer": pointer,
            "destructor": pointer,
        }
        end = 0
        offsets: dict[str, int] = {}
        for row in fields:
            size = sizes[row["carrier"]]
            end = _align(end, size)
            offsets[row["rust"]] = end
            end += size
        offsets_by_pointer_size[pointer] = [offsets[field] for field in sorted(offsets)]
        extent_by_pointer_size[pointer] = _align(end, 8)
    lines = [
        f"pub const C_HEAP_MAGIC: u64 = 0x{layout['magic']:016x};",
        f"pub const C_HEAP_REFCNT_IMMORTAL: u32 = 0x{layout['immortal']:08x};",
        f"const C_HEAP_KIND_TAG_MASK: u32 = 0x{((1 << width) - 1) << shift:08x};",
        f"const C_HEAP_OBJECT_KIND_TAG: u32 = 0x{layout['object_tag'] << shift:08x};",
        f"const C_HEAP_TYPE_KIND_TAG: u32 = 0x{layout['type_tag'] << shift:08x};",
        "",
        "/// A nonzero extension-owned kind word, admitted at the C boundary.",
        "#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]",
        "#[repr(transparent)]",
        "pub struct CHeapKind(::core::num::NonZeroU32);",
        "impl CHeapKind {",
        "    pub fn decode(bits: u32) -> Option<Self> {",
        "        ::core::num::NonZeroU32::new(bits).map(Self)",
        "    }",
        "    pub const fn is_type(self) -> bool {",
        "        self.0.get() & C_HEAP_KIND_TAG_MASK == C_HEAP_TYPE_KIND_TAG",
        "    }",
        "    pub const fn matches_type(self, ty: Self) -> bool {",
        "        let bits = self.0.get();",
        "        bits & C_HEAP_KIND_TAG_MASK == C_HEAP_OBJECT_KIND_TAG",
        "            && ty.0.get() == ((bits & !C_HEAP_KIND_TAG_MASK) | C_HEAP_TYPE_KIND_TAG)",
        "    }",
        "}",
        "",
        "/// The direct C heap header. The raw kind must be admitted before use.",
        "#[repr(C)]",
        "pub struct CHeapHeader {",
        *(
            f"    pub {row['rust']}: {rust_types[row['carrier']]},"
            for row in layout["fields"]
        ),
        "}",
        "",
        "const _: () = {",
        "    use ::core::mem::{offset_of, size_of};",
        "    const PTR: usize = size_of::<usize>();",
        *(
            f"    assert!(offset_of!(CHeapHeader, {name}) == "
            + (
                str(small)
                if small == large
                else f"if PTR == 4 {{ {small} }} else {{ {large} }}"
            )
            + ");"
            for name, small, large in zip(
                sorted(row["rust"] for row in fields),
                offsets_by_pointer_size[4],
                offsets_by_pointer_size[8],
                strict=True,
            )
        ),
        f"    assert!(size_of::<CHeapHeader>() == if PTR == 4 "
        f"{{ {extent_by_pointer_size[4]} }} else {{ {extent_by_pointer_size[8]} }});",
        "};",
        "",
        "pub const C_HEAP_HEADER_ABI: u64 = crate::fingerprint_words([",
        "    C_HEAP_MAGIC,",
        "    C_HEAP_REFCNT_IMMORTAL as u64,",
        "    C_HEAP_KIND_TAG_MASK as u64,",
        "    C_HEAP_OBJECT_KIND_TAG as u64,",
        "    C_HEAP_TYPE_KIND_TAG as u64,",
        *(
            f"    {offset},"
            for offsets in offsets_by_pointer_size.values()
            for offset in offsets
        ),
        *(f"    {extent}," for extent in extent_by_pointer_size.values()),
        "]);",
    ]
    return "\n".join(lines) + "\n"


def render_c_heap_header(data: dict) -> str:
    layout = _c_heap_header(data)
    c_types = {
        "u64": "uint64_t",
        "u32": "uint32_t",
        "kind": "uint32_t",
        "type_pointer": "PyTypeObject *",
        "destructor": "_MoltCHeapDealloc",
    }
    return "\n".join(
        [
            "/* @generated by tools/gen_cpython_abi_layout.py from runtime/runtime_abi.toml. */",
            "#ifndef MOLT_C_HEAP_HEADER_H",
            "#define MOLT_C_HEAP_HEADER_H",
            "",
            "typedef void (*_MoltCHeapDealloc)(PyObject *);",
            "typedef struct _MoltCHeapObject {",
            *(f"    {c_types[row['carrier']]} {row['c']};" for row in layout["fields"]),
            "} _MoltCHeapObject;",
            "",
            f"#define _MOLT_C_HEAP_MAGIC UINT64_C(0x{layout['magic']:016x})",
            f"#define _MOLT_C_HEAP_REFCNT_IMMORTAL UINT32_C(0x{layout['immortal']:08x})",
            "",
            "#endif /* MOLT_C_HEAP_HEADER_H */",
            "",
        ]
    )


def render_rust_class_storage(data: dict) -> str:
    layout = data["class_storage"]
    slots = {name: index for index, name in enumerate(layout["words"])}
    references = layout["reference_order"]
    optional = layout["optional_tail"]
    scalars = sorted(slots.keys() - set(references))
    if (
        len(slots) != len(layout["words"])
        or len(references) != len(set(references))
        or any(not re.fullmatch(r"[a-z][a-z0-9_]*", word) for word in slots)
        or not set(references) <= slots.keys()
        or optional not in references
        or slots[optional] != len(slots) - 1
        or not {"layout_version", "lifecycle_plan"} <= set(scalars)
    ):
        raise WasmAbiManifestError("invalid class_storage slots or reference order")
    lines = [
        "/// Non-owning slots in a class payload.",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "#[repr(usize)]",
        "pub enum ClassScalarSlot {",
        *(f"    {variant(field)} = {slots[field]}," for field in scalars),
        "}",
        "",
        "impl ClassScalarSlot {",
        "    pub const fn byte_offset(self) -> usize {",
        "        self as usize * SEQUENCE_STORAGE_WORD_BYTES",
        "    }",
        "}",
        "",
        f"pub const CLASS_PAYLOAD_WORDS: usize = {slots[optional]};",
        "pub const CLASS_LAYOUT_VERSION_OFFSET: i32 = ClassScalarSlot::LayoutVersion.byte_offset() as i32;",
        "pub const CLASS_LIFECYCLE_PLAN_OFFSET: i32 = ClassScalarSlot::LifecyclePlan.byte_offset() as i32;",
        "pub const CLASS_PAYLOAD_ABI: u64 = crate::fingerprint_words([",
        *(f"    {slots[field]}," for field in references),
        *(f"    ClassScalarSlot::{variant(field)} as u64," for field in scalars),
        "    SEQUENCE_STORAGE_WORD_BYTES as u64,",
        "    CLASS_PAYLOAD_WORDS as u64,",
        "]);",
        "",
        "/// Declare the owning slots in their traversal and retirement order.",
        "#[macro_export]",
        "macro_rules! define_class_reference_slots {",
        "    () => {",
        "        #[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "        #[repr(usize)]",
        "        pub(crate) enum ClassReferenceSlot {",
        *(f"            {variant(field)} = {slots[field]}," for field in references),
        "        }",
        "",
        "        impl ClassReferenceSlot {",
        f"            pub(crate) const ALL: [Self; {len(references)}] = [",
        *(f"                Self::{variant(field)}," for field in references),
        "            ];",
        "        }",
        "    };",
        "}",
    ]
    return "\n".join(lines) + "\n"


def render_rust_method_site_storage(data: dict) -> str:
    layout = data["method_site_storage"]
    fields = layout["fields"]
    defaults = layout["max_defaults"]
    empty = layout["empty_class"]
    lookups = layout["lookups"]
    lookup_order = ("ordinary", "enter", "exit", "aenter", "aexit")
    names = load_names()
    if (
        len(fields) != len(set(fields))
        or any(not re.fullmatch(r"[a-z][a-z0-9_]*", field) for field in fields)
        or "defaults" not in fields
        or type(defaults) is not int
        or not 0 < defaults <= 0xFF
        or type(empty) is not int
        or not 0 < empty < (1 << 64)
        or set(lookups) != set(lookup_order)
        or any(
            type(value) is not int or not 0 <= value < 1 << 64
            for value in lookups.values()
        )
        or len(set(lookups.values())) != len(lookups)
    ):
        raise WasmAbiManifestError("invalid method_site_storage record")
    lines = [
        f"pub const METHOD_SITE_MAX_DEFAULTS: usize = {defaults};",
        f"pub const METHOD_SITE_EMPTY_CLASS: u64 = {empty};",
        "pub const METHOD_SITE_NO_DICT: u64 = u64::MAX;",
        *(
            f"pub const METHOD_SITE_LOOKUP_{key.upper()}: u64 = {lookups[key]};"
            for key in lookup_order
        ),
        *(
            f"pub const METHOD_SITE_SPECIAL_{key.upper()}: &str = {json.dumps(names['Dunder' + key.capitalize()])};"
            for key in lookup_order[1:]
        ),
        "",
        "#[repr(C)]",
        "struct MethodSiteRecord {",
    ]
    for field in fields:
        slot_type = "[u64; METHOD_SITE_MAX_DEFAULTS]" if field == "defaults" else "u64"
        lines.append(f"    {field}: {slot_type},")
    lines.extend(["}", ""])
    for field in fields:
        lines.extend(
            [
                f"pub const METHOD_SITE_{field.upper()}_OFFSET: i32 =",
                f"    ::core::mem::offset_of!(MethodSiteRecord, {field}) as i32;",
            ]
        )
    lines.extend(
        [
            "pub const METHOD_SITE_RECORD_BYTES: usize = ::core::mem::size_of::<MethodSiteRecord>();",
            "pub const METHOD_SITE_NAME_BYTES_OFFSET: i32 = METHOD_SITE_RECORD_BYTES as i32;",
            "pub const METHOD_SITE_LAYOUT_ABI: u64 = crate::fingerprint_words([",
            *(
                f"    METHOD_SITE_{field.upper()}_OFFSET as u64,"
                for field in sorted(fields)
            ),
            "    METHOD_SITE_RECORD_BYTES as u64,",
            "    METHOD_SITE_MAX_DEFAULTS as u64,",
            "    METHOD_SITE_EMPTY_CLASS,",
            "    METHOD_SITE_NO_DICT,",
            *(f"    METHOD_SITE_LOOKUP_{key.upper()}," for key in lookup_order),
            "]);",
        ]
    )
    return "\n".join(lines) + "\n"


def render_rust_allocation_layout(data: dict) -> str:
    allocator = data["allocator_layout"]
    sizes = allocator["size_classes"]
    limit = allocator["small_limit"]
    small = allocator["small_granule_bytes"]
    large = allocator["large_granule_bytes"]
    if (
        not 2 <= len(sizes) <= 256
        or sizes[0] != 0
        or sizes != sorted(set(sizes))
        or not 0 < limit < sizes[-1]
        or not 0 < small < large
        or limit % small
        or any(size % (small if size <= limit else large) for size in sizes)
    ):
        raise WasmAbiManifestError("invalid allocator size classes or lookup granules")
    plan = data["class_lifecycle_plan"]
    flags = plan["flags"]
    identity = plan["identity_flags"]
    flag_bits = plan["flag_bits"]
    fields = plan["fields"]
    width = plan["field_bits"]
    if (
        len(set(flags)) != len(flags)
        or len(flags) > flag_bits
        or not 0 < width <= 16
        or flag_bits + len(fields) * width != 64
        or len(fields) != len(set(fields))
        or any(not re.fullmatch(r"[a-z][a-z0-9_]*", name) for name in (*flags, *fields))
        or not identity
        or not set(identity) <= set(flags)
    ):
        raise WasmAbiManifestError("invalid class lifecycle plan encoding")
    lines = [
        "/// No table entry supplies this allocation's extent.",
        "pub const NO_SIZE_CLASS: u16 = 0;",
        f"pub const SIZE_CLASS_TABLE: [usize; {len(sizes)}] = [",
        "    NO_SIZE_CLASS as usize,",
        *(f"    {size}," for size in sizes[1:]),
        "];",
        f"pub const SIZE_CLASS_SMALL_LIMIT: usize = {limit};",
        f"pub const SIZE_CLASS_SMALL_GRANULE: usize = {small};",
        f"pub const SIZE_CLASS_LARGE_GRANULE: usize = {large};",
        "",
        *(
            f"pub const PLAN_{flag.upper()}: u64 = 1 << {bit};"
            for bit, flag in enumerate(flags)
        ),
        *(
            f"pub const PLAN_{field.upper()}_SHIFT: u32 = {flag_bits + slot * width};"
            for slot, field in enumerate(fields)
        ),
        f"pub const PLAN_VALUE_BITS: u32 = {width};",
        "pub const PLAN_VALUE_MASK: u64 = (1 << PLAN_VALUE_BITS) - 1;",
        "pub const PLAN_IDENTITY_FACTS: u64 = "
        + " | ".join(f"PLAN_{flag.upper()}" for flag in identity)
        + ";",
        "",
        "pub const ALLOCATION_LAYOUT_ABI: u64 = crate::fingerprint_words([",
        *(f"    SIZE_CLASS_TABLE[{slot}] as u64," for slot in range(len(sizes))),
        "    SIZE_CLASS_SMALL_LIMIT as u64,",
        "    SIZE_CLASS_SMALL_GRANULE as u64,",
        "    SIZE_CLASS_LARGE_GRANULE as u64,",
        *(f"    PLAN_{flag.upper()}," for flag in sorted(flags)),
        *(f"    PLAN_{field.upper()}_SHIFT as u64," for field in sorted(fields)),
        "    PLAN_VALUE_BITS as u64,",
        "    PLAN_IDENTITY_FACTS,",
        "]);",
    ]
    return "\n".join(lines) + "\n"


def render_rust_gc_layout(data: dict) -> str:
    layout = data["gc_layout"]
    generations = layout["generations"]
    generation_bits = layout["generation_bits"]
    tracked = layout["tracked_bit"]
    members = layout["member_words"]
    if (
        generation_bits not in range(1, 8)
        or not 0 < generations < 1 << generation_bits
        or not 0 <= tracked < 64 - generation_bits - 1
        or members != ["slot", "ordinal"]
    ):
        raise WasmAbiManifestError("invalid GC membership layout")
    word = data["sequence_storage"]["word_bytes"]
    generation_shift = tracked + 1
    lines = [
        f"pub const GC_GENERATIONS: usize = {generations};",
        "pub const GC_GENERATION_LISTS: usize = GC_GENERATIONS + 1;",
        "pub const GC_RECORD_THRESHOLD0_OFFSET: i32 = 0;",
        "pub const GC_RECORD_COUNT0_OFFSET: i32 = (GC_GENERATIONS * SEQUENCE_STORAGE_WORD_BYTES) as i32;",
        "pub const GC_RECORD_MEMBERS_OFFSET: i32 = 2 * GC_RECORD_COUNT0_OFFSET;",
        f"pub const GC_MEMBER_BYTES: i32 = {len(members) * word};",
        "pub const GC_MEMBER_LIST_BYTES: i32 = LIST_STORAGE_BYTES as i32;",
        "pub const GC_RECORD_NEXT_ORDINAL_OFFSET: i32 =",
        "    GC_RECORD_MEMBERS_OFFSET + GC_GENERATION_LISTS as i32 * GC_MEMBER_LIST_BYTES;",
        "pub const GC_RECORD_WATCH_ARMED_OFFSET: i32 =",
        "    GC_RECORD_NEXT_ORDINAL_OFFSET + SEQUENCE_STORAGE_WORD_BYTES as i32;",
        "pub const GC_HEAD_BYTES: usize = SEQUENCE_STORAGE_WORD_BYTES;",
        f"pub const GC_HEAD_TRACKED: u64 = 1 << {tracked};",
        f"pub const GC_HEAD_GENERATION_SHIFT: u32 = {generation_shift};",
        f"pub const GC_HEAD_GENERATION_MASK: u64 = (1 << {generation_bits}) - 1;",
        f"pub const GC_HEAD_POSITION_SHIFT: u32 = {generation_shift + generation_bits};",
        *(
            f"pub const GC_MEMBER_{member.upper()}_OFFSET: i32 = {index * word};"
            for index, member in enumerate(members)
        ),
        "pub const GC_LAYOUT_ABI: u64 = crate::fingerprint_words([",
        "    GC_GENERATIONS as u64,",
        "    GC_GENERATION_LISTS as u64,",
        "    GC_RECORD_THRESHOLD0_OFFSET as u64,",
        "    GC_RECORD_COUNT0_OFFSET as u64,",
        "    GC_RECORD_MEMBERS_OFFSET as u64,",
        "    GC_RECORD_NEXT_ORDINAL_OFFSET as u64,",
        "    GC_RECORD_WATCH_ARMED_OFFSET as u64,",
        "    GC_MEMBER_BYTES as u64,",
        "    GC_MEMBER_LIST_BYTES as u64,",
        "    GC_HEAD_BYTES as u64,",
        "    GC_HEAD_TRACKED,",
        "    GC_HEAD_GENERATION_SHIFT as u64,",
        "    GC_HEAD_GENERATION_MASK,",
        "    GC_HEAD_POSITION_SHIFT as u64,",
        *(f"    GC_MEMBER_{member.upper()}_OFFSET as u64," for member in members),
        "]);",
        "",
        "/// Declare the GC head with the runtime's atomic storage word.",
        "#[macro_export]",
        "macro_rules! define_gc_head {",
        "    ($word:ty) => {",
        "        #[repr(transparent)]",
        "        struct GcHead($word);",
        "        const _: () = assert!(::core::mem::size_of::<GcHead>() == $crate::GC_HEAD_BYTES);",
        "    };",
        "}",
        "",
        "/// Declare a tracked address and its retirement ordinal.",
        "#[macro_export]",
        "macro_rules! define_gc_member {",
        "    ($slot:ty) => {",
        "        #[derive(Clone, Copy)]",
        "        #[repr(C)]",
        "        pub(super) struct GcMember {",
    ]
    for member in members:
        ty = "$slot" if member == "slot" else "u64"
        lines.append(f"            pub(super) {member}: {ty},")
    lines.extend(
        [
            "        }",
            '        #[cfg(target_pointer_width = "64")]',
            "        const _: () = {",
            "            use ::core::mem::{offset_of, size_of};",
            "            assert!(size_of::<GcMember>() == $crate::GC_MEMBER_BYTES as usize);",
            *(
                f"            assert!(offset_of!(GcMember, {member}) as i32 == $crate::GC_MEMBER_{member.upper()}_OFFSET);"
                for member in members
            ),
            "        };",
            "    };",
            "}",
            "",
            "/// Prefix of the runtime's GC membership, before collection-local state.",
            "#[macro_export]",
            "macro_rules! define_gc_membership {",
            "    ($list:ty; $($tail:tt)*) => {",
            "        #[repr(C)]",
            "        pub(crate) struct Membership {",
            "            members: [$list; $crate::GC_GENERATION_LISTS],",
            "            next_ordinal: u64,",
            "            watch_armed: u64,",
            "            $($tail)*",
            "        }",
            "        const _: () = {",
            "            use ::core::mem::{offset_of, size_of};",
            "            assert!(size_of::<$list>() == $crate::GC_MEMBER_LIST_BYTES as usize);",
            "            assert!(offset_of!(Membership, members) == 0);",
            "            assert!(offset_of!(Membership, next_ordinal) as i32",
            "                == $crate::GC_RECORD_NEXT_ORDINAL_OFFSET - $crate::GC_RECORD_MEMBERS_OFFSET);",
            "            assert!(offset_of!(Membership, watch_armed) as i32",
            "                == $crate::GC_RECORD_WATCH_ARMED_OFFSET - $crate::GC_RECORD_MEMBERS_OFFSET);",
            "        };",
            "    };",
            "}",
            "",
            "/// Prefix of the GC runtime, before policy and scheduling state.",
            "#[macro_export]",
            "macro_rules! define_gc_runtime_state {",
            "    ($word:ty, $membership:ty; $($tail:tt)*) => {",
            "        #[repr(C)]",
            "        pub(crate) struct GcRuntimeState {",
            "            thresholds: [$word; $crate::GC_GENERATIONS],",
            "            counts: [$word; $crate::GC_GENERATIONS],",
            "            membership: ::core::cell::UnsafeCell<$membership>,",
            "            $($tail)*",
            "        }",
            "        const _: () = {",
            "            use ::core::mem::{offset_of, size_of};",
            "            assert!(size_of::<$word>() == $crate::SEQUENCE_STORAGE_WORD_BYTES);",
            "            assert!(offset_of!(GcRuntimeState, thresholds) as i32 == $crate::GC_RECORD_THRESHOLD0_OFFSET);",
            "            assert!(offset_of!(GcRuntimeState, counts) as i32 == $crate::GC_RECORD_COUNT0_OFFSET);",
            "            assert!(offset_of!(GcRuntimeState, membership) as i32 == $crate::GC_RECORD_MEMBERS_OFFSET);",
            "        };",
            "    };",
            "}",
        ]
    )
    return "\n".join(lines) + "\n"


def render_rust_frame_record(data: dict) -> str:
    layout = data["frame_record"]
    header = layout["header"]
    flags = layout["flags"]
    home = layout["home"]
    kinds = layout["home_kinds"]
    reference_bit = layout["home_reference_bit"]
    adopts = layout["entry_custody_adopts"]
    if (
        set(header) != {"prev", "function", "code", "flags", "observer", "location"}
        or len(header) != len(set(header))
        or header[-1] != "location"
        or len(flags) != len(set(flags))
        or set(flags) != {"observed", "owned", "chunk_first", "stateful"}
        or home != ["kind", "bits"]
        or set(kinds) != {"unbound", "plain", "raw_int", "cell", "private_cell"}
        or len(set(kinds.values())) != len(kinds)
        or kinds["unbound"] != 0
        or not 0 <= reference_bit < 63
        or adopts != 1
        or any(not 0 <= tag < 1 << 63 for tag in kinds.values())
        or any(
            bool(tag & (1 << reference_bit))
            != (kind in {"plain", "cell", "private_cell"})
            for kind, tag in kinds.items()
        )
    ):
        raise WasmAbiManifestError("invalid frame header or binding-home layout")
    lines = [
        "/// A frame header is stored immediately before its first binding home.",
        "#[repr(C)]",
        "struct FrameRecordHeader {",
        *(f"    {field}: u64," for field in header),
        "}",
        "pub const FRAME_RECORD_HEADER_BYTES: i64 = ::core::mem::size_of::<FrameRecordHeader>() as i64;",
        "pub const FRAME_LOCATION_ABSENT: u64 = u64::MAX;",
        "",
        "/// A frame header field, addressed from the homes base.",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "pub enum FrameHeaderField {",
        *(f"    {variant(field)}," for field in header),
        "}",
        "impl FrameHeaderField {",
        "    pub const fn offset(self) -> i32 {",
        "        let field = match self {",
        *(
            f"            Self::{variant(field)} => ::core::mem::offset_of!(FrameRecordHeader, {field}),"
            for field in header
        ),
        "        };",
        "        field as i32 - FRAME_RECORD_HEADER_BYTES as i32",
        "    }",
        "}",
        *(
            f"pub const FRAME_RECORD_{flag.upper()}: u64 = 1 << {index};"
            for index, flag in enumerate(flags)
        ),
        "",
        "/// A physical binding-home pair. Kind is decoded before following a reference.",
        "#[repr(C)]",
        "struct FrameBindingHome {",
        *(f"    {field}: u64," for field in home),
        "}",
        "pub const FRAME_HOME_BYTES: i64 = ::core::mem::size_of::<FrameBindingHome>() as i64;",
        "pub const FRAME_HOME_WORDS: usize = FRAME_HOME_BYTES as usize / ::core::mem::size_of::<u64>();",
        "pub const FRAME_HOME_SHIFT: u32 = (FRAME_HOME_BYTES as u64).ilog2();",
        "const _: () = assert!((FRAME_HOME_BYTES as u64).is_power_of_two());",
        *(
            f"pub const FRAME_HOME_{field.upper()}_OFFSET: i32 = ::core::mem::offset_of!(FrameBindingHome, {field}) as i32;"
            for field in home
        ),
        "pub const FRAME_HOME_BITS_WORD: usize = FRAME_HOME_BITS_OFFSET as usize / ::core::mem::size_of::<u64>();",
        *(
            f"pub const FRAME_HOME_{kind.upper()}: i64 = {tag};"
            for kind, tag in sorted(kinds.items())
        ),
        f"pub const FRAME_HOME_HOLDS_REFERENCE: i64 = 1 << {reference_bit};",
        f"pub const ENTRY_CUSTODY_ADOPTS: u64 = {adopts};",
        "",
        "pub const FRAME_RECORD_LAYOUT_ABI: u64 = crate::fingerprint_words([",
        "    FRAME_RECORD_HEADER_BYTES as u64,",
        *(
            f"    FrameHeaderField::{variant(field)}.offset() as i64 as u64,"
            for field in header
        ),
        *(f"    FRAME_RECORD_{flag.upper()}," for flag in flags),
        "    FRAME_LOCATION_ABSENT,",
        "    FRAME_HOME_BYTES as u64,",
        "    FRAME_HOME_WORDS as u64,",
        *(f"    FRAME_HOME_{field.upper()}_OFFSET as u64," for field in home),
        *(f"    FRAME_HOME_{kind.upper()} as u64," for kind in sorted(kinds)),
        "    FRAME_HOME_HOLDS_REFERENCE as u64,",
        "    ENTRY_CUSTODY_ADOPTS,",
        "]);",
    ]
    return "\n".join(lines) + "\n"


def render_rust_thread_record(data: dict) -> str:
    layout = data["thread_record"]
    fields = layout["fields"]
    entries = layout["entry_words"]
    word = data["sequence_storage"]["word_bytes"]
    types = {
        "exception_pending": "::core::cell::Cell<bool>",
        "terminal_release": "::core::cell::Cell<*const $release>",
        "exception_handler_depth": "$depth",
        "exception_stack_baseline": "$depth",
        "virtual_exception_depth": "$stack",
    }
    if (
        not fields
        or len(fields) != len(set(fields))
        or fields[0] != "exception_pending"
        or fields[-1] != "virtual_exception_depth"
        or not types.keys() <= set(fields)
        or len(entries) != len(set(entries))
        or not set(entries)
        <= set(fields) - {"exception_pending", "virtual_exception_depth"}
        or any(not re.fullmatch(r"[a-z][a-z0-9_]*", field) for field in fields)
    ):
        raise WasmAbiManifestError("invalid thread record fields or entry words")
    offsets = {name: f"THREAD_RECORD_{name.upper()}_OFFSET" for name in fields}
    lines = [
        "/// Atomic eval-breaker word lent by the thread record.",
        "pub type PendingWorkWord = ::core::sync::atomic::AtomicU32;",
        "pub const THREAD_RECORD_PENDING_WORK_WORD_BYTES: u32 =",
        "    ::core::mem::size_of::<PendingWorkWord>() as u32;",
        "pub const NO_VIRTUAL_EXCEPTION_DEPTH: u64 = u64::MAX;",
        *(
            f"pub const {offsets[name]}: i32 = {index * word};"
            for index, name in enumerate(fields)
        ),
        "pub const THREAD_RECORD_BYTES: usize =",
        "    THREAD_RECORD_VIRTUAL_EXCEPTION_DEPTH_OFFSET as usize + SEQUENCE_STORAGE_WORD_BYTES;",
        "",
        "/// An aligned word compiled code may read at entry.",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "pub enum ThreadRecordWord {",
        *(f"    {variant(name)}," for name in entries),
        "}",
        "impl ThreadRecordWord {",
        "    pub const fn offset(self) -> i32 {",
        "        match self {",
        *(f"            Self::{variant(name)} => {offsets[name]}," for name in entries),
        "        }",
        "    }",
        "}",
        "",
        "pub const THREAD_RECORD_LAYOUT_ABI: u64 = crate::fingerprint_words([",
        *(f"    {offsets[name]} as u64," for name in fields),
        "    THREAD_RECORD_BYTES as u64,",
        "    THREAD_RECORD_PENDING_WORK_WORD_BYTES as u64,",
        "    ::core::mem::size_of::<bool>() as u64,",
        "    NO_VIRTUAL_EXCEPTION_DEPTH,",
        "]);",
        "",
        "/// Declare the exposed prefix, followed by runtime-private thread state.",
        "#[macro_export]",
        "macro_rules! define_execution_tls {",
        "    ($release:ty, $depth:ty, $stack:ty; $($tail:tt)*) => {",
        "        #[repr(C)]",
        "        pub(crate) struct ExecutionTls {",
    ]
    for name in fields:
        storage = (
            "active_exception_stack" if name == "virtual_exception_depth" else name
        )
        lines.append(
            f"            pub(crate) {storage}: {types.get(name, '::core::cell::Cell<u64>')},"
        )
    lines.extend(
        [
            "            $($tail)*",
            "        }",
            "        const _: () = {",
            "            use ::core::mem::{offset_of, size_of};",
            "            assert!(size_of::<::core::cell::Cell<bool>>() == size_of::<bool>());",
            *(
                f"            assert!(offset_of!(ExecutionTls, {name}) as i32 == $crate::{offsets[name]});"
                for name in fields[:-1]
            ),
            "            assert!(offset_of!(ExecutionTls, active_exception_stack) as i32",
            "                == $crate::THREAD_RECORD_VIRTUAL_EXCEPTION_DEPTH_OFFSET);",
            "            assert!(size_of::<$depth>() == $crate::SEQUENCE_STORAGE_WORD_BYTES);",
            "        };",
            "    };",
            "}",
            "",
            "/// The active stack begins with the depth lent through the thread record.",
            "#[macro_export]",
            "macro_rules! define_active_exception_stack {",
            "    ($($tail:tt)*) => {",
            "        #[repr(C)]",
            "        pub(crate) struct ActiveExceptionStack {",
            "            virtual_depth: ::core::cell::Cell<u64>,",
            "            $($tail)*",
            "        }",
            "    };",
            "}",
        ]
    )
    return "\n".join(lines) + "\n"
