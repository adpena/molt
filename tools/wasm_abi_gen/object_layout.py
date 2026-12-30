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
        != ["type_id", "refcount", "flags", "size_class", "aux_kind"]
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


def render_rust_tee_storage(data: dict) -> str:
    layout = data["tee_storage"]
    capacity = layout["capacity"]
    cursor = layout["cursor"]
    block = layout["block"]
    pull_states = layout["pull_states"]
    if (
        not 0 < capacity < 1 << 16
        or tuple(cursor) != ("block_bits", "index")
        or tuple(block) != ("iterator_bits", "next_bits", "values", "len", "running")
        or tuple(pull_states) != ("idle", "pulling")
    ):
        raise WasmAbiManifestError("invalid tee storage layout")
    word = data["sequence_storage"]["word_bytes"]
    lines = [
        "/// CPython's block retirement granularity.",
        f"pub const TEE_BLOCK_CAPACITY: usize = {capacity};",
        "",
        f"#[repr(C, align({word}))]",
        "#[derive(Clone, Copy)]",
        "pub struct TeeCursor {",
        *(f"    pub {name}: u64," for name in cursor),
        "}",
        "",
        "#[repr(u64)]",
        "#[derive(Clone, Copy, Eq, PartialEq)]",
        "pub enum TeePullState {",
        *(f"    {variant(name)} = {value}," for value, name in enumerate(pull_states)),
        "}",
        "",
        f"#[repr(C, align({word}))]",
        "pub struct TeeBlock {",
        *(
            f"    pub {name}: "
            + {"values": "[u64; TEE_BLOCK_CAPACITY],", "running": "TeePullState,"}.get(
                name, "u64,"
            )
            for name in block
        ),
        "}",
        "",
    ]
    offsets = []
    for type_name, prefix, fields in (
        ("TeeCursor", "TEE_CURSOR", cursor),
        ("TeeBlock", "TEE_BLOCK", block),
    ):
        for name in fields:
            field = name.removesuffix("_bits")
            offset = f"{prefix}_{field.upper()}_OFFSET"
            offsets.append(offset)
            lines.append(
                f"pub const {offset}: i32 = ::core::mem::offset_of!({type_name}, {name}) as i32;"
            )
    lines.extend(
        [
            "",
            "pub const TEE_LAYOUT_ABI: u64 = crate::fingerprint_words([",
            "    TEE_BLOCK_CAPACITY as u64,",
            "    ::core::mem::size_of::<TeeCursor>() as u64,",
            "    ::core::mem::size_of::<TeeBlock>() as u64,",
            "    ::core::mem::align_of::<TeeCursor>() as u64,",
            "    ::core::mem::align_of::<TeeBlock>() as u64,",
            *(f"    {offset} as u64," for offset in offsets),
            *(f"    TeePullState::{variant(name)} as u64," for name in pull_states),
            "    SEQUENCE_STORAGE_WORD_BYTES as u64,",
            "]);",
            "",
        ]
    )
    return "\n".join(lines)


def render_rust_frame_bindings(data: dict) -> str:
    layout = data["frame_bindings"]
    words = layout["words"]
    sources = layout["sources"]
    policy_flags = layout["policy_flags"]
    optimized_bit = layout["optimized_bit"]
    policy_shift = layout["policy_shift"]
    plan_policy_shift = layout["plan_policy_shift"]
    plan_optimized_bit = layout["plan_optimized_bit"]
    word_bytes = data["sequence_storage"]["word_bytes"]
    source_mask = 0
    for source in sources.values():
        source_mask |= source
    policy_mask = (1 << len(policy_flags)) - 1
    if (
        words
        != [
            "code",
            "state",
            "count",
            "source",
            "locals",
            "history",
            "location_pointer",
            "location_frozen",
            "identity_owners",
            "frame_object",
            "back",
        ]
        or list(sources)
        != [
            "live_homes",
            "live_activation",
            "retired",
            "detached",
            "suspended_splice",
        ]
        or len(set(sources.values())) != len(sources)
        or not all(0 < source <= 0xFF for source in sources.values())
        or len(set(policy_flags)) != len(policy_flags)
        or not 0 < len(policy_flags) <= 8
        or not all(re.fullmatch(r"[a-z][a-z0-9_]*", flag) for flag in policy_flags)
        or not 0 <= optimized_bit < policy_shift <= 64 - len(policy_flags)
        or source_mask & ((1 << optimized_bit) | (policy_mask << policy_shift))
        or not 32 <= plan_policy_shift <= plan_optimized_bit - len(policy_flags)
        or plan_optimized_bit >= 64
    ):
        raise WasmAbiManifestError("invalid frame bindings layout")
    fields = [name for name in words if name != "state"]
    return "\n".join(
        [
            "/// An observer's fixed frame prefix followed by its retired binding homes.",
            f"#[repr(C, align({word_bytes}))]",
            "pub struct FrameBindingsPayload {",
            *(
                f"    {name}: {'FrameBindingState' if name == 'state' else 'u64'},"
                for name in words
            ),
            "    homes: [FrameBindingHome; 0],",
            "}",
            "impl FrameBindingsPayload {",
            "    pub const HOME_OFFSET: usize = ::core::mem::offset_of!(Self, homes);",
            "    pub fn byte_len(count: usize) -> Option<usize> {",
            "        count.checked_mul(FRAME_HOME_BYTES as usize)?.checked_add(Self::HOME_OFFSET)",
            "    }",
            "    pub fn state_slot(ptr: *mut u8) -> *mut FrameBindingState {",
            "        ptr.wrapping_add(::core::mem::offset_of!(Self, state)).cast()",
            "    }",
            "    pub fn homes(ptr: *mut u8) -> *mut FrameBindingHome {",
            "        ptr.wrapping_add(Self::HOME_OFFSET).cast()",
            "    }",
            "}",
            "",
            "#[derive(Clone, Copy)]",
            "pub enum FrameBindingField {",
            *(f"    {variant(name)}," for name in fields),
            "}",
            "impl FrameBindingField {",
            "    pub const fn byte_offset(self) -> usize {",
            "        match self {",
            *(
                f"            Self::{variant(name)} => ::core::mem::offset_of!(FrameBindingsPayload, {name}),"
                for name in fields
            ),
            "        }",
            "    }",
            "}",
            "",
            "#[derive(Clone, Copy, Debug, PartialEq, Eq)]",
            "#[repr(u8)]",
            "pub enum FrameBindingSource {",
            *(f"    {variant(name)} = {value}," for name, value in sources.items()),
            "}",
            "impl FrameBindingSource {",
            "    pub const fn is_live(self) -> bool {",
            "        matches!(self, Self::LiveHomes | Self::LiveActivation)",
            "    }",
            "    pub const fn has_retired_slots(self) -> bool {",
            "        matches!(self, Self::Retired | Self::SuspendedSplice)",
            "    }",
            "}",
            "",
            "#[derive(Clone, Copy, Debug, PartialEq, Eq)]",
            "#[repr(u8)]",
            "pub enum FramePolicyFlag {",
            *(
                f"    {variant(name)} = {1 << index},"
                for index, name in enumerate(policy_flags)
            ),
            "}",
            "#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]",
            "#[repr(transparent)]",
            "pub struct FramePolicyBits(u8);",
            "impl FramePolicyBits {",
            "    pub const fn contains(self, flag: FramePolicyFlag) -> bool { self.0 & flag as u8 != 0 }",
            "    pub const fn with(self, flag: FramePolicyFlag) -> Self { Self(self.0 | flag as u8) }",
            "}",
            "",
            "#[derive(Clone, Copy)]",
            "#[repr(transparent)]",
            "pub struct FrameBindingState(u64);",
            "impl FrameBindingState {",
            f"    const SOURCE_MASK: u64 = {source_mask};",
            f"    const OPTIMIZED: u64 = 1 << {optimized_bit};",
            f"    const POLICY_SHIFT: u32 = {policy_shift};",
            "    pub const fn new(source: FrameBindingSource, optimized: bool, policy: FramePolicyBits) -> Self {",
            "        Self(source as u64 | if optimized { Self::OPTIMIZED } else { 0 }",
            "            | ((policy.0 as u64) << Self::POLICY_SHIFT))",
            "    }",
            "    pub const fn source(self) -> Option<FrameBindingSource> {",
            "        match self.0 & Self::SOURCE_MASK {",
            *(
                f"            {value} => Some(FrameBindingSource::{variant(name)}),"
                for name, value in sources.items()
            ),
            "            _ => None,",
            "        }",
            "    }",
            "    pub const fn is_valid(self) -> bool {",
            f"        let fields = Self::SOURCE_MASK | Self::OPTIMIZED | ({policy_mask} << Self::POLICY_SHIFT);",
            "        self.0 & !fields == 0 && self.source().is_some()",
            "    }",
            "    pub const fn with_source(self, source: FrameBindingSource) -> Self {",
            "        Self((self.0 & !Self::SOURCE_MASK) | source as u64)",
            "    }",
            "    pub const fn optimized(self) -> bool { self.0 & Self::OPTIMIZED != 0 }",
            "    pub const fn policy(self) -> FramePolicyBits {",
            f"        FramePolicyBits(((self.0 >> Self::POLICY_SHIFT) as u8) & {policy_mask})",
            "    }",
            "}",
            "",
            "#[derive(Clone, Copy)]",
            "#[repr(transparent)]",
            "pub struct FramePlanWord(u64);",
            "impl FramePlanWord {",
            f"    const OPTIMIZED: u64 = 1 << {plan_optimized_bit};",
            f"    const POLICY_SHIFT: u32 = {plan_policy_shift};",
            "    pub const fn pack(homes: u32, policy: FramePolicyBits) -> Self {",
            "        Self(Self::OPTIMIZED | ((policy.0 as u64) << Self::POLICY_SHIFT) | homes as u64)",
            "    }",
            "    pub const fn from_word(word: u64) -> Option<Self> {",
            f"        let fields = Self::OPTIMIZED | ({policy_mask} << Self::POLICY_SHIFT) | u32::MAX as u64;",
            "        if word == 0 || (word & Self::OPTIMIZED != 0 && word & !fields == 0) {",
            "            Some(Self(word))",
            "        } else { None }",
            "    }",
            "    pub const fn word(self) -> u64 { self.0 }",
            "    pub const fn optimized(self) -> bool { self.0 & Self::OPTIMIZED != 0 }",
            "    pub const fn homes(self) -> u32 { self.0 as u32 }",
            "    pub const fn policy(self) -> FramePolicyBits {",
            f"        FramePolicyBits(((self.0 >> Self::POLICY_SHIFT) as u8) & {policy_mask})",
            "    }",
            "}",
            "",
            "pub const FRAME_BINDINGS_LAYOUT_ABI: u64 = crate::fingerprint_words([",
            "    FrameBindingsPayload::HOME_OFFSET as u64,",
            "    ::core::mem::align_of::<FrameBindingsPayload>() as u64,",
            *(
                f"    ::core::mem::offset_of!(FrameBindingsPayload, {name}) as u64,"
                for name in words
            ),
            *(f"    FrameBindingSource::{variant(name)} as u64," for name in sources),
            *(f"    FramePolicyFlag::{variant(name)} as u64," for name in policy_flags),
            "    FrameBindingState::OPTIMIZED,",
            "    FrameBindingState::POLICY_SHIFT as u64,",
            "    FramePlanWord::OPTIMIZED,",
            "    FramePlanWord::POLICY_SHIFT as u64,",
            "]);",
            "",
        ]
    )


def render_rust_traceback_payload(data: dict) -> str:
    layout = data["traceback_payload"]
    words = layout["words"]
    owned = layout["owned"]
    word_bytes = data["sequence_storage"]["word_bytes"]
    if (
        len(words) != len(set(words))
        or len(owned) != len(set(owned))
        or set(owned) != set(words) - {"location"}
        or not all(re.fullmatch(r"[a-z][a-z_]*", name) for name in words)
    ):
        raise WasmAbiManifestError("invalid traceback payload layout")
    return "\n".join(
        [
            "/// Captured lazy traceback location and its owned Python edges.",
            f"#[repr(C, align({word_bytes}))]",
            "pub struct TracebackPayload {",
            *(f"    pub {name}: u64," for name in words),
            "}",
            "",
            "#[derive(Clone, Copy)]",
            "#[repr(u8)]",
            "pub enum TracebackOwnedMember {",
            *(f"    {variant(name)} = {words.index(name)}," for name in owned),
            "}",
            "",
            "impl TracebackOwnedMember {",
            "    pub const fn index(self) -> usize { self as usize }",
            "    pub const fn byte_offset(self) -> usize { self.index() * SEQUENCE_STORAGE_WORD_BYTES }",
            "    /// # Safety",
            "    /// The caller holds an admitted traceback payload.",
            "    #[inline]",
            "    pub unsafe fn address(self, payload: *mut u8) -> *mut u64 {",
            "        unsafe { payload.add(self.byte_offset()).cast() }",
            "    }",
            "}",
            "",
            f"pub const TRACEBACK_PAYLOAD_OWNED_SLOTS: [TracebackOwnedMember; {len(owned)}] = [",
            *(f"    TracebackOwnedMember::{variant(name)}," for name in owned),
            "];",
            "",
            "pub const TRACEBACK_PAYLOAD_ABI: u64 = crate::fingerprint_words([",
            "    ::core::mem::size_of::<TracebackPayload>() as u64,",
            "    ::core::mem::align_of::<TracebackPayload>() as u64,",
            *(
                f"    ::core::mem::offset_of!(TracebackPayload, {name}) as u64,"
                for name in words
            ),
            *(f"    TracebackOwnedMember::{variant(name)} as u64," for name in owned),
            "]);",
            "",
            "const _: () = {",
            *(
                f"    assert!(::core::mem::offset_of!(TracebackPayload, {name}) == "
                f"TracebackOwnedMember::{variant(name)}.byte_offset());"
                for name in owned
            ),
            "};",
            "",
        ]
    )


def _object_link_symbol_prefix(data: dict) -> str:
    identity = data["generated_object_identity"]
    if not isinstance(identity, dict) or identity.keys() != {"link_symbol_prefix"}:
        raise WasmAbiManifestError(
            "expected only generated_object_identity.link_symbol_prefix"
        )
    prefix = identity["link_symbol_prefix"]
    if not isinstance(prefix, str) or not re.fullmatch(r"[a-z][a-z_]*_", prefix):
        raise WasmAbiManifestError("invalid generated_object_identity")
    return prefix


def render_rust_object_identity(data: dict) -> str:
    return (
        "/// The start of each link witness shared by compiled code and its runtime.\n"
        "pub const GENERATED_OBJECT_ABI_SYMBOL_PREFIX: &str = "
        f'"{_object_link_symbol_prefix(data)}";\n'
    )


def render_python_object_identity(data: dict) -> str:
    return (
        "\nGENERATED_OBJECT_ABI_SYMBOL_PREFIX: str = "
        f'"{_object_link_symbol_prefix(data)}"\n'
    )


def render_rust_header(data: dict) -> str:
    layout = data["object_header"]
    size, alignment, offsets, widths = _header_layout(data)

    # Generated code tests flag bits that no other object fact names, such as
    # the refcount-custody bits; this digest binds every header bit position.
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

    aux_mask = (1 << (widths["aux_kind"] * 8)) - 1
    lines.append(
        f"pub const HEADER_FLAGS_AUX_KIND_MASK: u64 = {aux_mask:#x} << HEADER_FLAGS_AUX_KIND_SHIFT;"
    )
    aux_kinds = layout["aux_kinds"]
    if not aux_kinds or aux_kinds[0] != "none" or len(set(aux_kinds)) != len(aux_kinds):
        raise WasmAbiManifestError("zeroed headers require a unique zero aux kind")
    aux_kind_scalar = f"u{widths['aux_kind'] * 8}"
    lines.extend(
        [
            "",
            "/// The meaning of the managed header's auxiliary word.",
            "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
            f"#[repr({aux_kind_scalar})]",
            "pub enum HeaderAuxKind {",
            *(f"    {variant(name)} = {code}," for code, name in enumerate(aux_kinds)),
            "}",
            "impl HeaderAuxKind {",
            f"    pub const fn code(self) -> {aux_kind_scalar} {{ self as {aux_kind_scalar} }}",
            "}",
            "",
            "/// A class or state word in the prefix preceding the optional GC head.",
            "pub const INLINE_AUX_WORD_BYTES: usize = SEQUENCE_STORAGE_WORD_BYTES;",
            "",
            "pub const fn inline_aux_prefix_bytes(has_gc_head: bool) -> usize {",
            "    INLINE_AUX_WORD_BYTES + if has_gc_head { GC_HEAD_BYTES } else { 0 }",
            "}",
            "",
            "pub const fn inline_aux_payload_offset(has_gc_head: bool) -> i32 {",
            "    -HEADER_SIZE_BYTES - inline_aux_prefix_bytes(has_gc_head) as i32",
            "}",
            "",
        ]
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
    dead, single = layout["refcount_dead"], layout["refcount_single_owner"]
    if (
        not custody_flags
        or any(name not in names for name in custody_flags)
        or not 0 < window_bits < custody_bit == widths["refcount"] * 8 - 1
        or dead != 0
        or single != dead + 1
    ):
        raise WasmAbiManifestError("invalid object_header refcount custody scheme")
    custody = " | ".join(f"HEADER_FLAG_{name.upper()}" for name in custody_flags)
    lines.extend(
        [
            f"pub const REFCOUNT_DEAD: u32 = {dead};",
            f"pub const REFCOUNT_SINGLE_OWNER: u32 = {single};",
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
    storage_types = {
        "refcount": "$ref_count",
        "flags": "$flags",
        "aux_kind": "$crate::HeaderAuxKind",
    }
    rust_members = {
        field: ("ref_count" if field == "refcount" else field) for field in widths
    }
    lines.extend(
        [
            "",
            "/// Declare the managed heap header with the runtime's storage types.",
            "#[macro_export]",
            "macro_rules! define_molt_header {",
            "    ($ref_count:ty, $flags:ty $(,)?) => {",
            f"        #[repr(C, align({alignment}))]",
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
            "            assert!(align_of::<MoltHeader>() == $crate::HEADER_ALLOC_ALIGN_BYTES);",
            "            assert!(size_of::<MoltHeader>().is_multiple_of($crate::HEADER_ALLOC_ALIGN_BYTES));",
        ]
    )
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


def render_rust_cell_storage(data: dict) -> str:
    layout = data["cell_storage"]
    fields = layout["fields"]
    align = layout["alignment"]
    if fields != ["value_bits"] or align != data["sequence_storage"]["word_bytes"]:
        raise WasmAbiManifestError("invalid cell payload")
    return "\n".join(
        [
            f"#[repr(C, align({align}))]",
            "pub struct CellPayload {",
            *(f"    pub {field}: u64," for field in fields),
            "}",
            "",
            "pub const CELL_PAYLOAD_ABI: u64 = crate::fingerprint_words([",
            "    ::core::mem::size_of::<CellPayload>() as u64,",
            "    ::core::mem::align_of::<CellPayload>() as u64,",
            *(
                f"    ::core::mem::offset_of!(CellPayload, {field}) as u64,"
                for field in fields
            ),
            "]);",
            "",
        ]
    )


def render_rust_inline_byte_storage(data: dict) -> str:
    layout = data["inline_byte_storage"]
    length_type = layout["length_type"]
    terminator = layout["terminator"]
    ascii_bits = layout["ascii_bits"]
    side_cache_bit = layout["side_cache_bit"]
    states = layout["ascii_states"]
    if (
        length_type != "usize"
        or terminator != 0
        or not 0 < ascii_bits <= side_cache_bit < 8
        or set(states) != {"Unknown", "Ascii", "NonAscii"}
        or states["Unknown"] != 0
        or len(set(states.values())) != len(states)
        or any(not 0 <= state < 1 << ascii_bits for state in states.values())
    ):
        raise WasmAbiManifestError("invalid inline string and bytes layout")
    return "\n".join(
        [
            "#[repr(C)]",
            "pub struct InlineBytesStorage {",
            f"    len: {length_type},",
            "}",
            "",
            f"pub const INLINE_BYTES_TERMINATOR: u8 = {terminator};",
            "pub const INLINE_BYTES_TERMINATOR_BYTES: usize = ::core::mem::size_of::<u8>();",
            "",
            "impl InlineBytesStorage {",
            "    pub const DATA_OFFSET: usize = ::core::mem::size_of::<Self>();",
            "",
            "    #[inline]",
            "    pub fn payload_size(len: usize) -> Option<usize> {",
            "        Self::DATA_OFFSET.checked_add(len)?.checked_add(INLINE_BYTES_TERMINATOR_BYTES)",
            "    }",
            "",
            "    /// # Safety",
            "    /// The pointer must address initialized inline byte storage.",
            "    #[inline]",
            "    pub unsafe fn len(object: *mut u8) -> usize {",
            "        unsafe { (*object.cast::<Self>()).len }",
            "    }",
            "",
            "    /// # Safety",
            "    /// The pointer must address an inline byte allocation.",
            "    #[inline]",
            "    pub unsafe fn data(object: *mut u8) -> *mut u8 {",
            "        unsafe { object.add(Self::DATA_OFFSET) }",
            "    }",
            "",
            "    /// # Safety",
            "    /// Exclusive storage must cover the new length and terminator.",
            "    #[inline]",
            "    pub unsafe fn initialize_len(object: *mut u8, len: usize) {",
            "        unsafe {",
            "            Self::data(object).add(len).write(INLINE_BYTES_TERMINATOR);",
            "            (*object.cast::<Self>()).len = len;",
            "        }",
            "    }",
            "}",
            "",
            "#[repr(u8)]",
            "enum StringAscii {",
            *(f"    {name} = {code}," for name, code in states.items()),
            "}",
            "",
            f"const STRING_ASCII_MASK: u8 = {(1 << ascii_bits) - 1:#x};",
            f"const STRING_SIDE_CACHED: u8 = 1 << {side_cache_bit};",
            "",
            "/// Atomic facts after the inline string's terminator.",
            "#[repr(transparent)]",
            "pub struct StringTrailer(::core::sync::atomic::AtomicU8);",
            "",
            "impl StringTrailer {",
            "    pub const fn unclassified() -> Self {",
            "        Self(::core::sync::atomic::AtomicU8::new(StringAscii::Unknown as u8))",
            "    }",
            "",
            "    #[inline]",
            "    pub fn known_ascii(&self) -> Option<bool> {",
            "        let bits = self.0.load(::core::sync::atomic::Ordering::Acquire);",
            "        match bits & STRING_ASCII_MASK {",
            "            code if code == StringAscii::Unknown as u8 => None,",
            "            code if code == StringAscii::Ascii as u8 => Some(true),",
            "            code if code == StringAscii::NonAscii as u8 => Some(false),",
            '            _ => unreachable!("invalid string ASCII state"),',
            "        }",
            "    }",
            "",
            "    #[inline]",
            "    pub fn publish_ascii(&self, ascii: bool) {",
            "        let state = if ascii { StringAscii::Ascii } else { StringAscii::NonAscii };",
            "        self.0.fetch_or(state as u8, ::core::sync::atomic::Ordering::Release);",
            "    }",
            "",
            "    #[inline]",
            "    pub fn mark_side_cached(&self) {",
            "        self.0.fetch_or(STRING_SIDE_CACHED, ::core::sync::atomic::Ordering::Release);",
            "    }",
            "",
            "    #[inline]",
            "    pub fn is_side_cached(&self) -> bool {",
            "        self.0.load(::core::sync::atomic::Ordering::Acquire) & STRING_SIDE_CACHED != 0",
            "    }",
            "}",
            "",
        ]
    )


def render_rust_complex_storage(data: dict) -> str:
    components = data["complex_storage"]["components"]
    if len(components) != 2 or set(components) != {"re", "im"}:
        raise WasmAbiManifestError("invalid managed complex payload")
    return "\n".join(
        [
            "/// Immutable binary64 components of an exact managed complex object.",
            "#[repr(C)]",
            "#[derive(Clone, Copy, Debug)]",
            "pub struct ComplexParts {",
            *(f"    pub {component}: f64," for component in components),
            "}",
            "",
        ]
    )


def render_rust_marshal_wire(data: dict) -> str:
    wire = data["marshal_wire"]
    tags = wire["tags"]
    flag = 1 << wire["reference_flag_bit"]
    digit_bits = wire["long_digit_bits"]
    versions = wire["versions"]
    defaults = [
        (int(minor), name) for minor, name in wire["defaults_by_python_minor"].items()
    ]
    reference_limit = wire["reference_limit"]
    if (
        wire["reference_flag_bit"] != 7
        or len(tags) != len(set(tags.values()))
        or any(not re.fullmatch(r"[A-Z][A-Za-z0-9]*", name) for name in tags)
        or any(len(code) != 1 or not 0 < ord(code) < flag for code in tags.values())
        or not 0 < digit_bits < 16
        or not 0 < reference_limit < 2**31
        or len(versions) != len(set(versions.values()))
        or any(not re.fullmatch(r"[A-Z][A-Za-z0-9]*", name) for name in versions)
        or any(name not in versions for _, name in defaults)
        or defaults != sorted(defaults)
        or not defaults
    ):
        raise WasmAbiManifestError("invalid CPython marshal wire domains")
    transitions = [
        (minor, name)
        for (_, previous), (minor, name) in zip(defaults, defaults[1:])
        if previous != name
    ]
    lines = [
        "#[repr(u8)]",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "pub enum MarshalTag {",
        *(f"    {name} = {ord(code)}," for name, code in tags.items()),
        "}",
        "",
        "impl MarshalTag {",
        f"    const REFERENCE: u8 = {flag};",
        "",
        "    pub const fn encode(self, reference: bool) -> u8 {",
        "        self as u8 | if reference { Self::REFERENCE } else { 0 }",
        "    }",
        "",
        "    pub const fn decode(byte: u8) -> Option<(Self, bool)> {",
        "        let tag = match byte & !Self::REFERENCE {",
        *(f"            {ord(code)} => Self::{name}," for name, code in tags.items()),
        "            _ => return None,",
        "        };",
        "        Some((tag, byte & Self::REFERENCE != 0))",
        "    }",
        "}",
        "",
        "/// A little-endian wire digit, independently of the runtime's integer representation.",
        "#[repr(transparent)]",
        "pub struct MarshalLongDigit(u16);",
        "",
        "impl MarshalLongDigit {",
        f"    pub const BITS: usize = {digit_bits};",
        "    pub const BYTES: usize = ::core::mem::size_of::<u16>();",
        "    const MASK: u16 = (1 << Self::BITS) - 1;",
        "",
        "    pub const fn from_low_bits(word: u64) -> Self {",
        "        Self((word as u16) & Self::MASK)",
        "    }",
        "",
        "    pub const fn decode(bytes: [u8; Self::BYTES]) -> Option<Self> {",
        "        let value = u16::from_le_bytes(bytes);",
        "        if value <= Self::MASK { Some(Self(value)) } else { None }",
        "    }",
        "",
        "    pub const fn value(self) -> u16 { self.0 }",
        "    pub const fn encode(self) -> [u8; Self::BYTES] { self.0.to_le_bytes() }",
        "}",
        "",
        f"pub const MARSHAL_REFERENCE_LIMIT: usize = {reference_limit};",
        "",
        "#[repr(i32)]",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "pub enum MarshalVersion {",
        *(f"    {name} = {value}," for name, value in versions.items()),
        "}",
        "",
        "impl MarshalVersion {",
        "    pub const fn is_supported_by(self, version: i32) -> bool {",
        "        version >= self as i32",
        "    }",
        "",
        "    pub const fn default_for_python_minor(minor: i64) -> Self {",
        "        match minor {",
        *(
            f"            {minor}.. => Self::{name},"
            for minor, name in reversed(transitions)
        ),
        f"            _ => Self::{defaults[0][1]},",
        "        }",
        "    }",
        "}",
        "",
    ]
    return "\n".join(lines)


def render_rust_memoryview_storage(data: dict) -> str:
    layout = data["memoryview_storage"]
    fields = layout["fields"]
    padding = layout["padding_bytes"]
    kinds = layout["kinds"]
    storage_types = {
        "owner_bits": "u64",
        "base_bits": "u64",
        "data": "*mut u8",
        "offset": "isize",
        "len": "usize",
        "itemsize": "usize",
        "stride": "isize",
        "readonly": "bool",
        "ndim": "u8",
        "released": "bool",
        "kind": "MemoryViewKind",
        "_pad": f"[u8; {padding}]",
        "format_bits": "u64",
        "shape_ptr": "*mut $dimensions",
        "strides_ptr": "*mut $dimensions",
        "exports": "$exports",
        "native_lease": "::core::option::Option<$lease>",
    }
    if (
        set(fields) != storage_types.keys()
        or len(fields) != len(storage_types)
        or not 0 <= padding < data["sequence_storage"]["word_bytes"]
        or tuple(kinds)
        != (
            "ordinary",
            "restricted_release",
            "callback_root",
            "callback_expired",
            "callback_derived",
            "restricted_callback_root",
            "restricted_callback_expired",
            "restricted_callback_derived",
        )
    ):
        raise WasmAbiManifestError("invalid memoryview storage")
    return "\n".join(
        [
            "/// Declare the fixed memoryview fields with runtime-owned resource carriers.",
            "#[macro_export]",
            "macro_rules! define_memoryview_storage {",
            "    ($dimensions:ty, $exports:ty, $lease:ty) => {",
            "        #[repr(u8)]",
            "        #[derive(Clone, Copy, Debug, PartialEq, Eq)]",
            "        pub(crate) enum MemoryViewKind {",
            *(
                f"            {variant(name)} = {index},"
                for index, name in enumerate(kinds)
            ),
            "        }",
            "",
            "        #[repr(C)]",
            "        pub(crate) struct MemoryView {",
            *(
                f"            pub(crate) {field}: {storage_types[field]},"
                for field in fields
            ),
            "        }",
            "",
            "        impl MemoryView {",
            f"            pub(crate) const EMPTY_PADDING: [u8; {padding}] = [0; {padding}];",
            "        }",
            "    };",
            "}",
            "",
        ]
    )


def render_rust_type_expression_storage(data: dict) -> str:
    layout = data["type_expression_storage"]
    alias = layout["generic_alias"]
    union = layout["union_type"]
    if alias != ["origin", "args", "unpacked"] or union != [
        "args",
        "hashable",
        "unhashable",
    ]:
        raise WasmAbiManifestError("invalid native type-expression fields")
    lines = [
        "/// Lazily published tuple of remaining type parameters.",
        "#[repr(transparent)]",
        "pub struct TypeParametersCache(::core::sync::atomic::AtomicU64);",
        "",
        "impl TypeParametersCache {",
        "    const EMPTY_BITS: u64 = crate::box_none_bits() as u64;",
        "",
        "    pub const fn empty() -> Self {",
        "        Self(::core::sync::atomic::AtomicU64::new(Self::EMPTY_BITS))",
        "    }",
        "",
        "    #[inline]",
        "    pub fn load(&self) -> u64 {",
        "        self.0.load(::core::sync::atomic::Ordering::Acquire)",
        "    }",
        "",
        "    #[inline]",
        "    pub fn replace(&self, owned: u64) -> u64 {",
        "        self.0.swap(owned, ::core::sync::atomic::Ordering::AcqRel)",
        "    }",
        "",
        "    #[inline]",
        "    pub fn take(&self) -> u64 {",
        "        self.replace(Self::EMPTY_BITS)",
        "    }",
        "}",
        "",
    ]
    word = data["sequence_storage"]["word_bytes"]
    for name, fields in (("GenericAliasPayload", alias), ("UnionPayload", union)):
        count = len(fields)
        lines.extend(
            [
                "#[repr(C)]",
                f"pub struct {name} {{",
                *(f"    pub {field}: u64," for field in fields),
                "    pub parameters: TypeParametersCache,",
                "}",
                f"const _: () = assert!(::core::mem::size_of::<{name}>() == {word * (count + 1)});",
                "",
                f"impl {name} {{",
                "    #[inline]",
                f"    pub fn argument_values(&self) -> [u64; {count}] {{",
                f"        [{', '.join(f'self.{field}' for field in fields)}]",
                "    }",
                "",
                "    #[inline]",
                f"    pub fn take_arguments(&mut self) -> [u64; {count}] {{",
                "        let absent = crate::box_none_bits() as u64;",
                "        [",
                *(
                    f"            ::core::mem::replace(&mut self.{field}, absent),"
                    for field in fields
                ),
                "        ]",
                "    }",
                "}",
                "",
            ]
        )
    return "\n".join(lines)


def render_rust_context_trie_storage(data: dict) -> str:
    layout = data["context_trie_storage"]
    branch_bits = layout["branch_bits"]
    bitmap = layout["bitmap"]
    collision = layout["collision"]
    binding = layout["binding"]
    cursor_frame = layout["cursor_frame"]
    if (
        not 1 <= branch_bits <= 5
        or bitmap != ["data", "children"]
        or collision != ["hash", "len"]
        or binding != ["key", "value"]
        or cursor_frame != ["node", "next"]
    ):
        raise WasmAbiManifestError("invalid context trie storage")
    lines = [
        "#[derive(Clone, Copy, PartialEq, Eq)]",
        "#[repr(u32)]",
        "pub enum ContextTrieNodeKind {",
        "    Bitmap = crate::TYPE_ID_CONTEXT_BITMAP_NODE,",
        "    Collision = crate::TYPE_ID_CONTEXT_COLLISION_NODE,",
        "}",
        "",
        f"pub const CONTEXT_TRIE_BRANCH_BITS: u32 = {branch_bits};",
        "pub const CONTEXT_TRIE_BRANCH_MASK: u32 = (1 << CONTEXT_TRIE_BRANCH_BITS) - 1;",
        "pub const CONTEXT_TRIE_BITMAP_WORDS: usize =",
        "    (1 << CONTEXT_TRIE_BRANCH_BITS) * ContextTrieBinding::WORDS;",
        "pub const CONTEXT_TRIE_CURSOR_DEPTH: usize =",
        "    u32::BITS.div_ceil(CONTEXT_TRIE_BRANCH_BITS) as usize + 1;",
        "pub const CONTEXT_TRIE_FINAL_SHIFT: u32 =",
        "    ((u32::BITS - 1) / CONTEXT_TRIE_BRANCH_BITS) * CONTEXT_TRIE_BRANCH_BITS;",
        "",
        "#[repr(C)]",
        "pub struct ContextTrieBitmap {",
        *(f"    pub {name}: u32," for name in bitmap),
        "}",
        "",
        "#[repr(C)]",
        "pub struct ContextTrieCollision {",
        *(f"    pub {name}: u32," for name in collision),
        "}",
        "",
        "pub const CONTEXT_TRIE_PREFIX_BYTES: usize = ::core::mem::size_of::<ContextTrieBitmap>();",
        "const _: () = {",
        "    assert!(::core::mem::size_of::<ContextTrieCollision>() == CONTEXT_TRIE_PREFIX_BYTES);",
        "    assert!(CONTEXT_TRIE_PREFIX_BYTES.is_multiple_of(::core::mem::align_of::<u64>()));",
        "};",
        "",
        "#[repr(C)]",
        "#[derive(Clone, Copy)]",
        "pub struct ContextTrieBinding {",
        *(f"    pub {name}: u64," for name in binding),
        "}",
        "",
        "impl ContextTrieBinding {",
        f"    pub const WORDS: usize = {len(binding)};",
        "    pub const VALUE_WORD: usize =",
        "        ::core::mem::offset_of!(Self, value) / SEQUENCE_STORAGE_WORD_BYTES;",
        "",
        "    #[inline]",
        "    pub const fn words(self) -> [u64; Self::WORDS] {",
        f"        [{', '.join(f'self.{name}' for name in binding)}]",
        "    }",
        "}",
        "",
        "const _: () = assert!(",
        "    ::core::mem::size_of::<ContextTrieBinding>()",
        "        == ContextTrieBinding::WORDS * SEQUENCE_STORAGE_WORD_BYTES,",
        ");",
        "",
        "#[macro_export]",
        "macro_rules! define_context_trie_cursor {",
        "    () => {",
        "        #[derive(Clone, Copy)]",
        "        #[repr(C)]",
        "        struct Frame {",
        *(f"            {name}: u64," for name in cursor_frame),
        "        }",
        "",
        "        #[repr(C)]",
        "        pub(super) struct Cursor {",
        "            frames: [Frame; $crate::CONTEXT_TRIE_CURSOR_DEPTH],",
        "            depth: u64,",
        "        }",
        "    };",
        "}",
        "",
    ]
    return "\n".join(lines)


def render_rust_context_payload_storage(data: dict) -> str:
    layout = data["context_payload_storage"]
    enums = (
        ("ContextEntryState", layout["entries"], ["idle", "entered"]),
        ("ContextDefaultState", layout["defaults"], ["missing", "present"]),
        ("ContextIteratorKind", layout["iterator_kinds"], ["keys", "values", "items"]),
    )
    records = (
        (
            "Context",
            layout["context"],
            {
                "root": "u64",
                "previous": "u64",
                "len": "u64",
                "entered": "ContextEntryState",
            },
        ),
        (
            "Variable",
            layout["variable"],
            {
                "name": "u64",
                "default": "u64",
                "hash": "i64",
                "has_default": "ContextDefaultState",
            },
        ),
        (
            "Token",
            layout["token"],
            {
                "context": "u64",
                "variable": "u64",
                "old": "u64",
                "flags": "ContextTokenFlags",
            },
        ),
        (
            "ContextIterator",
            layout["iterator"],
            {
                "root": "u64",
                "mode": "ContextIteratorKind",
                "cursor": "$cursor",
            },
        ),
    )
    flags = layout["token_flags"]
    properties = layout["properties"]
    if (
        any(states != expected for _, states, expected in enums)
        or any(
            set(fields) != types.keys() or len(fields) != len(types)
            for _, fields, types in records
        )
        or flags != ["had_old", "used"]
        or properties != ["variable_name", "token_variable", "token_old_value"]
    ):
        raise WasmAbiManifestError("invalid context object payloads")
    lines = [
        "/// Context payloads retain the runtime's typed iterator cursor.",
        "#[macro_export]",
        "macro_rules! define_context_payloads {",
        "    ($cursor:ty) => {",
    ]
    for name, states, _ in enums:
        lines.extend(
            [
                "        #[derive(Clone, Copy, PartialEq, Eq)]",
                "        #[repr(u64)]",
                f"        enum {name} {{",
                *(
                    f"            {variant(state)} = {value},"
                    for value, state in enumerate(states)
                ),
                "        }",
                "",
            ]
        )
    for name, fields, types in records:
        lines.extend(
            [
                "        #[repr(C)]",
                f"        struct {name} {{",
                *(f"            {field}: {types[field]}," for field in fields),
                "        }",
                "",
            ]
        )
    lines.extend(
        [
            "        #[derive(Clone, Copy)]",
            "        #[repr(transparent)]",
            "        struct ContextTokenFlags(u64);",
            "",
            "        impl ContextTokenFlags {",
            *(
                f"            const {flag.upper()}: u64 = 1 << {bit};"
                for bit, flag in enumerate(flags)
            ),
            "            const CLEARED: Self = Self(Self::USED);",
            "",
            "            fn new(had_old: bool) -> Self {",
            "                Self(if had_old { Self::HAD_OLD } else { 0 })",
            "            }",
            "",
            "            fn had_old(self) -> bool {",
            "                self.0 & Self::HAD_OLD != 0",
            "            }",
            "",
            "            fn used(self) -> bool {",
            "                self.0 & Self::USED != 0",
            "            }",
            "",
            "            fn mark_used(&mut self) {",
            "                self.0 |= Self::USED;",
            "            }",
            "        }",
            "",
            "        impl Variable {",
            "            fn default_bits(&self) -> Option<u64> {",
            "                (self.has_default == ContextDefaultState::Present).then_some(self.default)",
            "            }",
            "        }",
            "",
            "        impl Token {",
            "            fn old_bits(&self) -> Option<u64> {",
            "                self.flags.had_old().then_some(self.old)",
            "            }",
            "        }",
            "    };",
            "}",
            "",
        ]
    )
    return "\n".join(lines)


def render_rust_dictionary_storage(data: dict) -> str:
    layout = data["dictionary_storage"]
    alignment = layout["alignment"]
    minimum = layout["minimum_slots"]
    cells = layout["index_cells"]
    header = layout["header"]
    dict_row = layout["dict_row"]
    set_row = layout["set_row"]
    set_payload = layout["set_payload"]
    dict_payload = layout["dict_payload"]
    dict_payload_max_words = layout["dict_payload_max_words"]
    key_kinds = layout["key_kinds"]
    view_kinds = layout["view_kinds"]
    view_fields = layout["view_fields"]
    set_types = {"entries": "*mut $entries", "table": "*mut $index"}
    dict_types = {
        "keys": "*mut $crate::DictKeys",
        "slots": "$namespace",
        "structure_epoch": "$generation",
        "layout_epoch": "$generation",
        "kind": "DictKeyKind",
        "lock": "$lock",
    }
    if (
        cells != ["u8", "u16", "u32", "u64"]
        or alignment != data["sequence_storage"]["word_bytes"]
        or minimum < alignment
        or minimum & (minimum - 1)
        or header != ["slots", "extent", "width"]
        or dict_row != ["key", "value", "hash"]
        or set_row != ["key", "hash"]
        or len(set_payload) != len(set(set_payload))
        or set(set_payload) != set(set_types) | {"live", "fill"}
        or len(dict_payload) != len(set(dict_payload))
        or set(dict_payload) != set(dict_types) | {"live", "usable"}
        or dict_payload_max_words <= 0
        or len(key_kinds) != 2
        or set(key_kinds) != {"unicode", "general"}
        or set(view_kinds) != {"keys", "values", "items"}
        or len(view_kinds) != 3
        or view_fields != ["dictionary", "owner"]
    ):
        raise WasmAbiManifestError("invalid compact dictionary layout")
    load_word = cells[-1]
    lines = [
        "/// Dictionary and set owners carry the runtime's typed namespace and lock implementations.",
        "#[macro_export]",
        "macro_rules! define_hash_container_payloads {",
        "    ($entries:ty, $index:ty, $namespace:ty, $generation:ty, $lock:ty) => {",
        "        /// Each vector owner retains its accounting and lock identity.",
        "        #[repr(C)]",
        "        pub(crate) struct SetStorage {",
        *(
            f"            pub(crate) {name}: {set_types.get(name, 'usize')},"
            for name in set_payload
        ),
        "        }",
        "",
        "        /// Unicode-to-general conversion changes admission, while retaining the row format.",
        "        #[repr(u8)]",
        "        #[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "        pub(crate) enum DictKeyKind {",
        *(
            f"            {variant(name)} = {tag},"
            for tag, name in enumerate(key_kinds)
        ),
        "        }",
        "",
        "        /// The allocation owns its key block, counts, namespace binding and mutation words.",
        "        #[repr(C)]",
        "        pub(crate) struct DictStorage {",
        *(
            f"            pub(crate) {name}: {dict_types.get(name, 'usize')},"
            for name in dict_payload
        ),
        "        }",
        "",
        "        const _: () = {",
        f"            assert!(::core::mem::size_of::<DictStorage>() <= {dict_payload_max_words} * $crate::SEQUENCE_STORAGE_WORD_BYTES);",
        f"            assert!(::core::mem::size_of::<SetStorage>() == {len(set_payload)} * ::core::mem::size_of::<usize>());",
        "        };",
        "    };",
        "}",
        "",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "#[repr(u32)]",
        "pub enum DictionaryViewKind {",
        *(
            f"    {variant(name)} = crate::TYPE_ID_DICT_{name.upper()}_VIEW,"
            for name in view_kinds
        ),
        "}",
        "",
        "/// `owner` is the mapping that gave the view; zero for an exact dict.",
        "#[repr(C)]",
        "pub struct DictionaryViewPayload {",
        *(f"    pub {field}: u64," for field in view_fields),
        "}",
        "",
        "/// The shared logical tombstone for dictionary and set probe tables.",
        "pub const TABLE_TOMBSTONE: usize = usize::MAX;",
        f"pub const DICT_MIN_SLOTS: usize = {minimum};",
        f"pub const DICT_INDEX_LOAD_BYTES: usize = ::core::mem::size_of::<{load_word}>();",
        "",
        "#[repr(usize)]",
        "#[derive(Clone, Copy)]",
        "pub enum DictIndexWidth {",
        *(f"    {cell.upper()} = {shift}," for shift, cell in enumerate(cells)),
        "}",
        "",
        f"const DICT_INDEX_MASKS: [{load_word}; {len(cells)}] = [",
        *(f"    {cell}::MAX as {load_word}," for cell in cells[:-1]),
        f"    {load_word}::MAX,",
        "];",
        "",
        "impl DictIndexWidth {",
        "    pub const fn for_slots(slots: usize) -> Self {",
        *(
            line
            for cell in cells[:-1]
            for line in (
                f"        if (slots as u64) <= ({cell}::MAX as u64) + 1 {{",
                f"            return Self::{cell.upper()};",
                "        }",
            )
        ),
        f"        Self::{load_word.upper()}",
        "    }",
        "",
        "    #[inline]",
        "    pub const fn bytes(self) -> usize {",
        "        1 << self as usize",
        "    }",
        "    #[inline]",
        "    pub const fn index_bytes(self, slots: usize) -> usize {",
        "        slots << self as usize",
        "    }",
        "",
        "    /// Read one little-endian load and discard the adjacent cells.",
        "    ///",
        "    /// # Safety",
        "    /// The requested cell and the full load window must be initialized.",
        "    #[inline(always)]",
        "    pub unsafe fn read(self, cells: *const u8, slot: usize) -> usize {",
        "        let mask = DICT_INDEX_MASKS[self as usize];",
        "        let at = unsafe { cells.add(slot << self as usize) };",
        f"        let bits = {load_word}::from_le(unsafe {{ at.cast::<{load_word}>().read_unaligned() }}) & mask;",
        "        if bits == mask { TABLE_TOMBSTONE } else { bits as usize }",
        "    }",
        "",
        "    /// Store the cell in little-endian order.",
        "    ///",
        "    /// # Safety",
        "    /// The cell must be writable and aligned. A live row code fits its width.",
        "    #[inline(always)]",
        "    pub unsafe fn write(self, cells: *mut u8, slot: usize, value: usize) {",
        "        unsafe { match self {",
        *(
            f"            Self::{cell.upper()} => cells.cast::<{cell}>().add(slot).write((value as {cell}).to_le()),"
            for cell in cells
        ),
        "        } }",
        "    }",
        "}",
        "",
        f"#[repr(C, align({alignment}))]",
        "pub struct DictKeys {",
        *(
            f"    pub {field}: {'DictIndexWidth' if field == 'width' else 'usize'},"
            for field in header
        ),
        "}",
        "",
        "/// The complement leaves zero for an empty row. Hash -1 is an error.",
        "#[repr(transparent)]",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "pub struct StoredHash(::core::num::NonZeroU64);",
        "",
        "impl StoredHash {",
        "    pub fn new(hash: u64) -> Option<Self> {",
        "        ::core::num::NonZeroU64::new(!hash).map(Self)",
        "    }",
        "    pub fn get(self) -> u64 { !self.0.get() }",
        "}",
    ]
    for name, fields in (("DictEntry", dict_row), ("SetEntry", set_row)):
        lines.extend(
            [
                "",
                f"#[repr(C, align({alignment}))]",
                "#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]",
                f"pub struct {name} {{",
                *(
                    f"    pub {field}: {'Option<StoredHash>' if field == 'hash' else 'u64'},"
                    for field in fields
                ),
                "}",
            ]
        )
    lines.extend(
        [
            "",
            "const _: () = {",
            "    assert!(::core::mem::size_of::<Option<StoredHash>>() == DICT_INDEX_LOAD_BYTES);",
            "    assert!(::core::mem::align_of::<DictEntry>() == ::core::mem::align_of::<DictKeys>());",
            "    assert!(::core::mem::size_of::<DictEntry>() >= DICT_INDEX_LOAD_BYTES);",
            "};",
        ]
    )
    return "\n".join(lines) + "\n"


def render_rust_sequence_storage(data: dict) -> str:
    layout = data["sequence_storage"]
    width = layout["word_bytes"]
    vector = layout["vector_words"]
    owner = layout["tracked_owner"]
    tracked = layout["tracked_prefix"]
    tuple_words = layout["tuple_words"]
    list_pointer_words = layout["list_object_pointer_words"]
    specialized_list_pointer_words = layout["specialized_list_object_pointer_words"]
    trailer_words = layout["list_object_trailer_words"]
    if (
        width != 8
        or vector != ["data", "len", "cap"]
        or set(owner) != {"charge", "placement", "mutation_lock"}
        or len(owner) != 3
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
    owner_types = {
        "charge": "$charge",
        "placement": "$placement",
        "mutation_lock": "$lock",
        "mutation_epoch": "$epoch",
        "heap_edges": "$edges",
    }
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
            "/// Declare the tracked vector owner with its shared compiler-visible suffix.",
            "#[macro_export]",
            "macro_rules! define_tracked_vec_box {",
            "    ($charge:ty, $placement:ty, $lock:ty, $epoch:ty, $edges:ty, $vector:ident) => {",
            "        #[repr(C)]",
            "        struct TrackedVecBox<T> {",
            *(
                f"            {field}: {owner_types[field]},"
                for field in (*owner, *tracked)
            ),
            "            vec: $vector<T>,",
            "        }",
            "",
            "        impl<T> TrackedVecBox<T> {",
            "            const VECTOR_OFFSET: usize = ::core::mem::offset_of!(Self, vec);",
            "        }",
            "",
            "        const _: () = {",
            "            use ::core::mem::{align_of, offset_of, size_of};",
            "            type Owner = TrackedVecBox<u64>;",
            "            let vector = Owner::VECTOR_OFFSET as i32;",
            "            assert!(align_of::<Owner>() == $crate::SEQUENCE_STORAGE_WORD_BYTES);",
            *(
                f"            assert!(size_of::<{owner_types[field]}>() == $crate::SEQUENCE_STORAGE_WORD_BYTES);"
                for field in tracked
            ),
            *(
                f"            assert!(offset_of!(Owner, {field}) as i32 - vector"
                f" == $crate::LIST_STORAGE_{field.upper()}_OFFSET);"
                for field in tracked
            ),
            "        };",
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
    hash_tail = layout["hash_tail"]
    range_fields = layout["range"]
    slice_fields = layout["slice"]
    if (
        prefix != ["target", "index"]
        or forward != ["cached_tuple"]
        or weak_container != ["expected_version", "projection"]
        or hash_tail != [["expected", "usize"], ["remaining", "isize"]]
        or layout["hash_size_changed"] != "max_native_word"
        or range_fields != ["start", "stop", "step"]
        or set(slice_fields) != {"start", "stop", "step"}
        or len(slice_fields) != 3
    ):
        raise WasmAbiManifestError("invalid iterator_storage fields")
    pointer_fields = {"index", "cached_tuple"}
    fields_in_order = [*prefix, *forward, *weak_container]
    lines = []
    offset: list[str] = []
    # Forward and reversed iterators share the prefix and the cached tuple:
    # a reversed dict items iterator keeps its result tuple there (HF-1210).
    for fields, extent in (
        (prefix, None),
        (forward, "ITER_PAYLOAD_BYTES"),
        (weak_container, "WEAK_ITER_PAYLOAD_BYTES"),
    ):
        for field in fields:
            dtype = "i32" if field in prefix else "usize"
            value = " + ".join(offset) if offset else "0"
            if offset and dtype == "i32":
                value = f"({value}) as i32" if len(offset) > 1 else f"{value} as i32"
            visibility = "" if field in weak_container else "pub "
            lines.append(
                f"{visibility}const ITER_{field.upper()}_OFFSET: {dtype} = {value};"
            )
            offset.append(
                "::core::mem::size_of::<usize>()"
                if field in pointer_fields
                else "SEQUENCE_STORAGE_WORD_BYTES"
            )
        if extent is not None:
            lines.append(f"pub const {extent}: usize = {' + '.join(offset)};")
    lines.append("pub const ITER_EXHAUSTED: usize = usize::MAX;")
    lines.extend(["", render_rust_weak_iterator_storage(layout["weak"])])
    lines.extend(
        [
            "",
            "const HASH_ITERATOR_SIZE_CHANGED: usize = usize::MAX;",
            "",
            "/// Private state after the admitted dict/set iterator's common prefix.",
            "#[repr(C)]",
            "pub struct HashIteratorState {",
            *(
                f"    {'pub ' if field == 'remaining' else ''}{field}: {rust_type},"
                for field, rust_type in hash_tail
            ),
            "}",
            "",
            "impl HashIteratorState {",
            "    pub const fn new(expected: usize) -> Self {",
            "        Self { expected, remaining: expected as isize }",
            "    }",
            "",
            "    #[inline]",
            "    pub const fn matches_size(&self, size: usize) -> bool {",
            "        self.expected != HASH_ITERATOR_SIZE_CHANGED && self.expected == size",
            "    }",
            "",
            "    #[inline]",
            "    pub fn observe_size(&mut self, size: usize) -> bool {",
            "        if self.matches_size(size) {",
            "            return true;",
            "        }",
            "        self.expected = HASH_ITERATOR_SIZE_CHANGED;",
            "        false",
            "    }",
            "",
            "    pub const fn payload_size() -> usize {",
            "        ITER_PAYLOAD_BYTES + ::core::mem::size_of::<Self>()",
            "    }",
            "",
            "    /// # Safety",
            "    /// The allocation must hold the corresponding hash iterator payload.",
            "    #[inline]",
            "    pub unsafe fn at_payload(ptr: *mut u8) -> *mut Self {",
            "        unsafe { ptr.add(ITER_PAYLOAD_BYTES).cast() }",
            "    }",
            "}",
            "",
        ]
    )
    for name, fields in (
        ("RangePayload", range_fields),
        ("SlicePayload", slice_fields),
    ):
        count = len(fields)
        lines.extend(
            [
                "#[repr(C)]",
                f"pub struct {name} {{",
                *(f"    pub {field}: u64," for field in fields),
                "}",
                "",
                f"impl {name} {{",
                "    #[inline]",
                f"    pub fn owned_values(&self) -> [u64; {count}] {{",
                f"        [{', '.join(f'self.{field}' for field in fields)}]",
                "    }",
                "",
                "    #[inline]",
                f"    pub fn take_owned(&mut self, absent: u64) -> [u64; {count}] {{",
                "        [",
                *(
                    f"            ::core::mem::replace(&mut self.{field}, absent),"
                    for field in fields
                ),
                "        ]",
                "    }",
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


def render_rust_weak_iterator_storage(layout: dict) -> str:
    kinds = layout["container_kinds"]
    projections = layout["projections"]
    reservations = layout["version_reservations"]
    if (
        tuple(kinds) != ("key_dict", "value_dict", "set")
        or tuple(projections) != ("keys", "values", "items")
        or any(
            len(set(domain.values())) != len(domain)
            or any(
                type(value) is not int or not 0 < value <= 255
                for value in domain.values()
            )
            for domain in (kinds, projections)
        )
        or layout["version_initial"] != 0
        or reservations != ["unstarted", "finished"]
    ):
        raise WasmAbiManifestError("invalid weak container iterator domain")
    lines = [
        "#[macro_export]",
        "macro_rules! define_weak_container_kind {",
        "    () => {",
        "        #[repr(u8)]",
        "        #[derive(Clone, Copy, Debug, PartialEq, Eq)]",
        "        pub(crate) enum WeakContainerKind {",
        *(f"            {variant(name)} = {value}," for name, value in kinds.items()),
        "        }",
        "        impl WeakContainerKind {",
        "            fn from_u8(value: u8) -> Option<Self> {",
        "                match value {",
        *(
            f"                    {value} => Some(Self::{variant(name)}),"
            for name, value in kinds.items()
        ),
        "                    _ => None,",
        "                }",
        "            }",
        "        }",
        "    };",
        "}",
        "",
        "#[repr(u64)]",
        "#[derive(Clone, Copy, Debug, PartialEq, Eq)]",
        "pub enum WeakIteratorProjection {",
        *(f"    {variant(name)} = {value}," for name, value in projections.items()),
        "}",
        "",
        "impl WeakIteratorProjection {",
        "    pub const fn from_abi(value: i64) -> Option<Self> {",
        "        match value {",
        *(
            f"            {value} => Some(Self::{variant(name)}),"
            for name, value in projections.items()
        ),
        "            _ => None,",
        "        }",
        "    }",
        "}",
        "",
        "#[repr(transparent)]",
        "#[derive(Clone, Copy, Debug, PartialEq, Eq)]",
        "pub struct WeakStructuralVersion(u64);",
        "",
        "impl WeakStructuralVersion {",
        f"    pub const INITIAL: Self = Self({layout['version_initial']});",
        f"    pub const MAX: Self = Self(u64::MAX - {len(reservations)});",
        "",
        "    pub fn can_reserve(self, reservations: u64) -> bool {",
        "        self.0.checked_add(reservations).is_some_and(|last| last <= Self::MAX.0)",
        "    }",
        "",
        "    pub fn next(self, reservations: u64) -> Option<Self> {",
        "        self.can_reserve(reservations.checked_add(1)?)",
        "            .then(|| Self(self.0 + 1))",
        "    }",
        "}",
        "",
        "#[derive(Clone, Copy, Debug, PartialEq, Eq)]",
        "pub enum WeakIteratorPhase {",
        "    Unstarted,",
        "    Active(WeakStructuralVersion),",
        "    Finished,",
        "}",
        "",
        "#[repr(C)]",
        "pub struct WeakIteratorState {",
        "    expected_version: u64,",
        "    pub projection: WeakIteratorProjection,",
        "}",
        "",
        "impl WeakIteratorState {",
        *(
            f"    const {name.upper()}: u64 = u64::MAX"
            + (f" - {index};" if index else ";")
            for index, name in enumerate(reservations)
        ),
        "",
        "    pub const fn new(projection: WeakIteratorProjection) -> Self {",
        "        Self { expected_version: Self::UNSTARTED, projection }",
        "    }",
        "",
        "    pub const fn phase(&self) -> WeakIteratorPhase {",
        "        match self.expected_version {",
        "            Self::UNSTARTED => WeakIteratorPhase::Unstarted,",
        "            Self::FINISHED => WeakIteratorPhase::Finished,",
        "            version => WeakIteratorPhase::Active(WeakStructuralVersion(version)),",
        "        }",
        "    }",
        "",
        "    pub fn start(&mut self, version: WeakStructuralVersion) {",
        "        self.expected_version = version.0;",
        "    }",
        "",
        "    pub fn finish(&mut self) {",
        "        self.expected_version = Self::FINISHED;",
        "    }",
        "",
        "    /// # Safety",
        "    /// The pointer must address a weak iterator payload with its forward iterator prefix.",
        "    #[inline]",
        "    pub unsafe fn at_payload(ptr: *mut u8) -> *mut Self {",
        "        unsafe { ptr.add(ITER_PAYLOAD_BYTES).cast() }",
        "    }",
        "}",
        "",
        "const _: () = {",
        "    use ::core::mem::{align_of, offset_of, size_of};",
        "    assert!(WeakStructuralVersion::MAX.0 < WeakIteratorState::FINISHED);",
        "    assert!(WeakIteratorState::FINISHED < WeakIteratorState::UNSTARTED);",
        "    assert!(ITER_PAYLOAD_BYTES.is_multiple_of(align_of::<WeakIteratorState>()));",
        "    assert!(ITER_PAYLOAD_BYTES + offset_of!(WeakIteratorState, expected_version) == ITER_EXPECTED_VERSION_OFFSET);",
        "    assert!(ITER_PAYLOAD_BYTES + offset_of!(WeakIteratorState, projection) == ITER_PROJECTION_OFFSET);",
        "    assert!(ITER_PAYLOAD_BYTES + size_of::<WeakIteratorState>() == WEAK_ITER_PAYLOAD_BYTES);",
        "};",
        "",
    ]
    lines.extend(["", _render_rust_weak_order_storage(layout)])
    return "\n".join(lines)


def _render_rust_weak_order_storage(layout: dict) -> str:
    word_bytes = layout["slot_word_bytes"]
    generation = layout["generation_initial"]
    version = layout["content_version_initial"]
    if word_bytes != 4 or not (0 < generation < 2**64 - 1 and 0 < version < 2**64):
        raise WasmAbiManifestError("invalid weak container order storage")
    return f"""
/// A stable weak-table slot. Its nonzero bias leaves the empty bucket and
/// optional list-link state available without widening either representation.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WeakSlot(::core::num::NonZeroU32);

impl WeakSlot {{
    pub const MAX_COUNT: usize = (WeakBucket::TOMBSTONE.0 - 1) as usize;

    #[inline]
    pub fn from_index(index: usize) -> Option<Self> {{
        if index >= Self::MAX_COUNT {{
            return None;
        }}
        ::core::num::NonZeroU32::new((index + 1) as u32).map(Self)
    }}

    #[inline]
    pub const fn index(self) -> usize {{
        self.0.get() as usize - 1
    }}
}}

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WeakBucket(u32);

pub enum WeakBucketEntry {{
    Empty,
    Tombstone,
    Occupied(WeakSlot),
}}

impl WeakBucket {{
    pub const EMPTY: Self = Self(0);
    pub const TOMBSTONE: Self = Self(u32::MAX);

    #[inline]
    pub const fn occupied(slot: WeakSlot) -> Self {{
        Self(slot.0.get())
    }}

    #[inline]
    pub const fn entry(self) -> WeakBucketEntry {{
        if self.0 == Self::TOMBSTONE.0 {{
            return WeakBucketEntry::Tombstone;
        }}
        match ::core::num::NonZeroU32::new(self.0) {{
            None => WeakBucketEntry::Empty,
            Some(slot) => WeakBucketEntry::Occupied(WeakSlot(slot)),
        }}
    }}
}}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WeakOrderCursor {{
    Start,
    At(WeakSlot),
    End,
}}

impl WeakOrderCursor {{
    #[inline]
    pub fn decode(word: usize) -> Option<Self> {{
        match word {{
            0 => Some(Self::Start),
            ITER_EXHAUSTED => Some(Self::End),
            word => WeakSlot::from_index(word - 1).map(Self::At),
        }}
    }}

    #[inline]
    pub const fn encode(self) -> usize {{
        match self {{
            Self::Start => 0,
            Self::At(slot) => slot.0.get() as usize,
            Self::End => ITER_EXHAUSTED,
        }}
    }}
}}

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WeakEntryGeneration(u64);

impl WeakEntryGeneration {{
    pub const INITIAL: Self = Self({generation});
    pub const EXHAUSTED: Self = Self(u64::MAX);

    pub fn next(self) -> Option<Self> {{
        self.0.checked_add(1).map(Self)
    }}
}}

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WeakEntryVersion(u64);

impl WeakEntryVersion {{
    pub const INITIAL: Self = Self({version});
    pub const MAX: Self = Self(u64::MAX);

    pub fn next(self) -> Option<Self> {{
        self.0.checked_add(1).map(Self)
    }}
}}

const _: () = {{
    assert!(::core::mem::size_of::<WeakBucket>() == {word_bytes});
    assert!(::core::mem::size_of::<Option<WeakSlot>>() == {word_bytes});
    assert!(WeakSlot::MAX_COUNT < ITER_EXHAUSTED);
}};
"""


def render_rust_cached_iterator_storage(data: dict) -> str:
    layouts = data["iterator_storage"]["cached"]
    word_bytes = data["sequence_storage"]["word_bytes"]
    rust_types = {
        "boxed": "u64",
        "tuple_pointer": "*mut u8",
        "vector_pointer": "*mut T",
    }
    shape_names = {"enumerate", "call_iter", "map", "zip", "filter"}
    if layouts.keys() != shape_names:
        raise WasmAbiManifestError("incomplete cached iterator payload family")
    facts: list[int] = []
    lines: list[str] = []
    for kind, fields in sorted(layouts.items()):
        names = [name for name, _ in fields]
        if (
            not fields
            or len(names) != len(set(names))
            or any(carrier not in rust_types for _, carrier in fields)
            or not all(re.fullmatch(r"[a-z][a-z_]*", name) for name in names)
        ):
            raise WasmAbiManifestError(f"invalid cached iterator layout: {kind}")
        generic = any(carrier == "vector_pointer" for _, carrier in fields)
        type_name = variant(kind) + "Payload"
        declaration = type_name + ("<T>" if generic else "")
        concrete = type_name + ("<()>" if generic else "")
        lines.extend(
            [
                "#[repr(C)]",
                f"pub struct {declaration} {{",
                *(
                    f"    pub {name}: {rust_types[carrier]},"
                    for name, carrier in fields
                ),
                "}",
                "",
            ]
        )
        for pointer in (4, 8):
            offset = 0
            alignment = 1
            offsets = {}
            for name, carrier in fields:
                size = word_bytes if carrier == "boxed" else pointer
                alignment = max(alignment, size)
                offset = _align(offset, size)
                offsets[name] = offset
                offset += size
            extent = _align(offset, alignment)
            lines.extend(
                [
                    f'#[cfg(target_pointer_width = "{8 * pointer}")]',
                    "const _: () = {",
                    f"    assert!(::core::mem::size_of::<{concrete}>() == {extent});",
                    f"    assert!(::core::mem::align_of::<{concrete}>() == {alignment});",
                    *(
                        f"    assert!(::core::mem::offset_of!({concrete}, {name}) == {position});"
                        for name, position in offsets.items()
                    ),
                    "};",
                    "",
                ]
            )
            # Field identity order is independent of physical declaration order.
            facts.extend(
                [extent, alignment, *(offsets[name] for name in sorted(offsets))]
            )
    lines.extend(
        [
            "pub const CACHED_ITERATOR_PAYLOAD_ABI: u64 = crate::fingerprint_words([",
            *(f"    {fact}," for fact in facts),
            "]);",
            "",
        ]
    )
    return "\n".join(lines)


def render_rust_namespace_storage(data: dict) -> str:
    layout = data["namespace_storage"]
    bindings = layout["bindings"]
    if set(bindings) != {"slots", "cells", "ready"} or len(bindings) != 3:
        raise WasmAbiManifestError("invalid namespace binding layout")
    index_bytes = layout["index_bytes"]
    if index_bytes != 4:
        raise WasmAbiManifestError("namespace indexes require a u32 carrier")
    alignment = 1 << (len(bindings) - 1).bit_length()
    kinds = "\n".join(
        f"    {variant(name)} = {tag}," for tag, name in enumerate(bindings)
    )
    lines = [
        f"""
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum NamespaceBindingKind {{
{kinds}
}}

/// A namespace sidecar pointer. Address operations preserve its provenance.
#[repr(transparent)]
#[derive(Clone, Copy, Default)]
pub struct NamespaceBindingWord(*mut ());

impl NamespaceBindingWord {{
    pub const ALIGNMENT: usize = {alignment};
    const MASK: usize = Self::ALIGNMENT - 1;

    #[inline(always)]
    pub fn new(pointer: *mut (), kind: NamespaceBindingKind) -> Self {{
        debug_assert!(!pointer.is_null() && pointer.addr() & Self::MASK == 0);
        Self(pointer.map_addr(|address| address | kind as usize))
    }}

    #[inline(always)]
    pub fn is_none(self) -> bool {{
        self.0.is_null()
    }}

    #[inline(always)]
    pub fn get(self, kind: NamespaceBindingKind) -> Option<*mut ()> {{
        let address = self.0.addr();
        (address != 0 && address & Self::MASK == kind as usize)
            .then(|| self.0.map_addr(|address| address & !Self::MASK))
    }}
}}

/// A borrowed boxed value in a dictionary's namespace mirror.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub struct NamespaceValueWord(u64);

impl NamespaceValueWord {{
    pub const BYTES: usize = ::core::mem::size_of::<Self>();
    pub const ALIGNMENT: usize = ::core::mem::align_of::<NamespaceCellWord>();
    pub const BITS: ::core::num::NonZeroU32 =
        ::core::num::NonZeroU32::new(u64::BITS).unwrap();
    pub const UNBOUND: Self = Self(NAMESPACE_SLOT_UNBOUND);
    pub const fn from_abi(bits: u64) -> Self {{ Self(bits) }}
    pub const fn bits(self) -> u64 {{ self.0 }}

    pub fn offset(index: u32) -> Option<i32> {{
        i32::try_from(u64::from(index) * Self::BYTES as u64).ok()
    }}
}}

/// Boxed namespace bases omit the alignment bits of their word address.
pub const GLOBAL_SLOT_BASE_SHIFT: u32 = NamespaceValueWord::BYTES.ilog2();

/// An owned boxed value in a compiler-emitted static cell.
#[repr(transparent)]
pub struct NamespaceCellWord(::core::sync::atomic::AtomicU64);

impl NamespaceCellWord {{
    #[inline]
    pub fn load(&self, order: ::core::sync::atomic::Ordering) -> u64 {{
        self.0.load(order)
    }}

    #[inline]
    pub fn swap(&self, bits: u64, order: ::core::sync::atomic::Ordering) -> u64 {{
        self.0.swap(bits, order)
    }}
}}

const _: () = assert!(
    ::core::mem::size_of::<NamespaceCellWord>() == NamespaceValueWord::BYTES
        && ::core::mem::align_of::<NamespaceValueWord>() == NamespaceValueWord::ALIGNMENT,
);
"""
    ]
    for kind in ("NamespaceDictRow", "NamespaceSlot", "NamespaceRegistryRow"):
        lines.append(
            f"""
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct {kind}(Option<::core::num::NonZeroU32>);

impl {kind} {{
    pub const EMPTY: Self = Self(None);

    #[inline(always)]
    pub fn new(index: usize) -> Option<Self> {{
        let index = u32::try_from(index).ok()?.checked_add(1)?;
        Some(Self(::core::num::NonZeroU32::new(index)))
    }}

    #[inline(always)]
    pub fn index(self) -> Option<usize> {{
        self.0.map(|index| (index.get() - 1) as usize)
    }}
}}

const _: () = assert!(::core::mem::size_of::<{kind}>() == {index_bytes});
"""
        )
    lines.append(
        "pub const NAMESPACE_STORAGE_ABI: u64 = crate::fingerprint_words(["
        f"{alignment}, {index_bytes}, "
        + ", ".join(
            f"NamespaceBindingKind::{variant(name)} as u64" for name in sorted(bindings)
        )
        + "]);"
    )
    return "\n".join(lines)


def render_rust_class_shaped_storage(data: dict) -> str:
    layout = data["class_shaped_storage"]
    boxed_records = (
        ("TypingParameterPayload", layout["typing_parameter_prefix"]),
        ("TypingAliasPayload", layout["typing_alias_prefix"]),
        ("TypingSinglePayload", layout["typing_single_prefix"]),
        ("TemplatePayload", layout["template_prefix"]),
        ("InterpolationPayload", layout["interpolation_prefix"]),
        ("TemplateIteratorPayload", layout["template_iterator_prefix"]),
    )
    sentinel_fields = layout["sentinel_prefix"]
    getters = layout["operator_getters"]
    getter_records = (
        ("OperatorItemGetterPayload", getters["itemgetter"]),
        ("OperatorAttrGetterPayload", getters["attrgetter"]),
        ("OperatorMethodCallerPayload", getters["methodcaller"]),
    )
    functools = layout["functools"]
    partial_fields = functools["partial"]
    cmpkey_fields = functools["cmpkey"]
    lru_fields = functools["lru"]
    lru_types = {
        "boxed": "u64",
        "signed": "i64",
        "order": "FunctoolsLruOrderWord<Order>",
    }
    if sum(kind == "order" for _, kind in lru_fields) != 1 or any(
        kind not in lru_types for _, kind in lru_fields
    ):
        raise WasmAbiManifestError("invalid LRU payload field types")
    records = (
        (
            "ModulePayload",
            layout["module_prefix"],
            {"name_bits": "u64", "body": "ModuleBody"},
        ),
        ("InstanceDictTail", layout["instance_tail"], {"dict_bits": "u64"}),
        (
            "DictSubclassTail",
            layout["dict_subclass_tail"],
            {"backing_bits": "u64", "instance": "InstanceDictTail"},
        ),
        (
            "SentinelPayload",
            sentinel_fields,
            {"name": "u64", "module": "u64", "representation": "u64"},
        ),
        ("MappingProxyPayload", layout["mapping_proxy_prefix"], {"mapping": "u64"}),
        *(
            (name, fields, dict.fromkeys(fields, "u64"))
            for name, fields in (*getter_records, *boxed_records)
        ),
        (
            "FunctoolsPartialPayload",
            partial_fields,
            dict.fromkeys(partial_fields, "u64"),
        ),
        ("FunctoolsCmpKeyPayload", cmpkey_fields, dict.fromkeys(cmpkey_fields, "u64")),
    )
    word = data["sequence_storage"]["word_bytes"]
    lines = [
        "/// The registry row whose body fills a module, as `md_def` of CPython.",
        f"#[repr(C, align({word}))]",
        "#[derive(Clone, Copy, Debug, PartialEq, Eq)]",
        "pub struct ModuleBody {",
        "    pub row: NamespaceRegistryRow,",
        "    /// The body has started, as a non-null `md_state` of CPython.",
        "    pub entered: bool,",
        "}",
        "impl ModuleBody {",
        "    pub const EMPTY: Self = Self {",
        "        row: NamespaceRegistryRow::EMPTY,",
        "        entered: false,",
        "    };",
        "}",
        f"const _: () = assert!(::core::mem::size_of::<ModuleBody>() == {word});",
        "",
    ]
    for name, fields, types in records:
        if set(fields) != types.keys() or len(fields) != len(types):
            raise WasmAbiManifestError(f"invalid class-shaped record: {name}")
        lines.extend(
            [
                "#[repr(C)]",
                f"pub struct {name} {{",
                *(f"    pub {field}: {types[field]}," for field in fields),
                "}",
                f"const _: () = assert!(::core::mem::size_of::<{name}>() == {word * len(fields)});",
                "",
            ]
        )
    extension_fields = layout["compiled_extension_loader_prefix"]
    extension_types = {"requested": "NamespaceRegistryRow"}
    if (
        len(extension_fields) != len(extension_types)
        or set(extension_fields) != extension_types.keys()
    ):
        raise WasmAbiManifestError("invalid compiled extension loader payload")
    lines.extend(
        [
            f"#[repr(C, align({word}))]",
            "pub struct CompiledExtensionLoaderPayload {",
            *(
                f"    pub {field}: {extension_types[field]},"
                for field in extension_fields
            ),
            "}",
            "impl CompiledExtensionLoaderPayload {",
            "    pub const INSTANCE_BYTES: usize =",
            "        ::core::mem::size_of::<Self>() + ::core::mem::size_of::<InstanceDictTail>();",
            "}",
            f"const _: () = assert!(::core::mem::size_of::<CompiledExtensionLoaderPayload>() == {word});",
            "",
        ]
    )
    lines.extend(
        [
            "const _: () = assert!(",
            "    ::core::mem::offset_of!(DictSubclassTail, instance)",
            "        == ::core::mem::size_of::<DictSubclassTail>()",
            "            - ::core::mem::size_of::<InstanceDictTail>(),",
            ");",
            "",
            "impl InstanceDictTail {",
            "    /// # Safety",
            "    /// When present, the payload's last record must be an admitted instance dictionary.",
            "    #[inline]",
            "    pub unsafe fn slot(payload: *mut u8, bytes: usize) -> *mut u64 {",
            "        let Some(offset) = bytes.checked_sub(::core::mem::size_of::<Self>()) else {",
            "            return ::core::ptr::null_mut();",
            "        };",
            "        unsafe { &raw mut (*payload.add(offset).cast::<Self>()).dict_bits }",
            "    }",
            "}",
            "",
        ]
    )
    shaped_with_tail = (
        ("SentinelPayload", sentinel_fields),
        ("MappingProxyPayload", layout["mapping_proxy_prefix"]),
        *getter_records,
        ("FunctoolsPartialPayload", partial_fields),
        ("FunctoolsCmpKeyPayload", cmpkey_fields),
        *boxed_records,
    )
    for name, fields in shaped_with_tail:
        lines.extend(_render_rust_owned_class_payload(name, fields))
    lru_name = "FunctoolsLruPayload"
    lru_concrete = f"{lru_name}::<()>"
    lines.extend(
        [
            f"#[repr(C, align({word}))]",
            "pub struct FunctoolsLruOrderWord<Order>(pub *mut Order);",
            "",
            "#[repr(C)]",
            f"pub struct {lru_name}<Order> {{",
            *(f"    pub {field}: {lru_types[kind]}," for field, kind in lru_fields),
            "}",
            f"const _: () = assert!(::core::mem::size_of::<{lru_concrete}>() == {word * len(lru_fields)});",
            "",
        ]
    )
    lines.extend(
        _render_rust_owned_class_payload(
            lru_name,
            [field for field, kind in lru_fields if kind == "boxed"],
            generic="Order",
        )
    )
    lines.extend(_render_rust_frame_object_storage(layout["frames"]))
    lines.extend(
        [
            "pub const CLASS_SHAPED_STORAGE_ABI: u64 = crate::fingerprint_words([",
            *(
                expression
                for name, fields, _ in records
                for expression in (
                    f"    ::core::mem::size_of::<{name}>() as u64,",
                    *(
                        f"    ::core::mem::offset_of!({name}, {field}) as u64,"
                        for field in sorted(fields)
                    ),
                )
            ),
            *(f"    {name}::INSTANCE_BYTES as u64," for name, _ in shaped_with_tail),
            "    CompiledExtensionLoaderPayload::INSTANCE_BYTES as u64,",
            *(
                f"    ::core::mem::offset_of!(CompiledExtensionLoaderPayload, {field}) as u64,"
                for field in sorted(extension_fields)
            ),
            f"    {lru_concrete}::INSTANCE_BYTES as u64,",
            *(
                f"    ::core::mem::offset_of!({lru_concrete}, {field}) as u64,"
                for field, _ in sorted(lru_fields)
            ),
            "    FRAME_OBJECT_STORAGE_ABI,",
            "]);",
            "",
        ]
    )
    lines.extend(_render_rust_struct_sequence(layout["struct_sequence"]))
    return "\n".join(lines)


def _render_rust_frame_object_storage(layout: dict) -> list[str]:
    frame_types = {
        "location_owner": "u64",
        "bindings": "FrameBindingSourceTail<InstanceDictTail>",
    }
    source_types = {"source": "u64", "trailing": "Trailing"}
    frame_fields = layout["object_tail"]
    source_fields = layout["bindings_tail"]
    if (
        len(frame_fields) != len(frame_types)
        or set(frame_fields) != frame_types.keys()
        or frame_fields[-1] != "bindings"
        or len(source_fields) != len(source_types)
        or set(source_fields) != source_types.keys()
        or source_fields[-1] != "trailing"
    ):
        raise WasmAbiManifestError("invalid frame object suffix layout")
    frame_fields_text = "\n".join(
        f"    {field}: {frame_types[field]}," for field in frame_fields
    )
    source_fields_text = "\n".join(
        f"    {field}: {source_types[field]}," for field in source_fields
    )
    return (
        f"""#[repr(C)]
struct FrameBindingSourceTail<Trailing> {{
{source_fields_text}
}}

impl<Trailing> FrameBindingSourceTail<Trailing> {{
    #[inline]
    unsafe fn source_slot(payload: *mut u8, bytes: usize) -> Option<*mut u64> {{
        let offset = bytes.checked_sub(::core::mem::size_of::<Self>())?;
        Some(unsafe {{ &raw mut (*payload.add(offset).cast::<Self>()).source }})
    }}
}}

#[repr(C)]
pub struct FrameObjectTail {{
{frame_fields_text}
}}

impl FrameObjectTail {{
    pub const INSTANCE_BYTES: usize = ::core::mem::size_of::<Self>();

    /// # Safety
    /// The payload must be readable and belong to the typed frame object shape.
    #[inline]
    pub unsafe fn source_slot(payload: *mut u8, bytes: usize) -> Option<*mut u64> {{
        unsafe {{ FrameBindingSourceTail::<InstanceDictTail>::source_slot(payload, bytes) }}
    }}

    /// # Safety
    /// The payload must be readable and belong to the typed frame object shape.
    #[inline]
    pub unsafe fn location_owner_slot(payload: *mut u8, bytes: usize) -> Option<*mut u64> {{
        let offset = bytes.checked_sub(Self::INSTANCE_BYTES)?;
        Some(unsafe {{ &raw mut (*payload.add(offset).cast::<Self>()).location_owner }})
    }}
}}

#[repr(transparent)]
pub struct FrameLocalsProxyTail(FrameBindingSourceTail<InstanceDictTail>);

impl FrameLocalsProxyTail {{
    pub const INSTANCE_BYTES: usize = ::core::mem::size_of::<Self>();

    /// # Safety
    /// The payload must be readable and belong to the typed frame locals proxy shape.
    #[inline]
    pub unsafe fn source_slot(payload: *mut u8, bytes: usize) -> Option<*mut u64> {{
        unsafe {{ FrameBindingSourceTail::<InstanceDictTail>::source_slot(payload, bytes) }}
    }}
}}

const FRAME_OBJECT_STORAGE_ABI: u64 = crate::fingerprint_words([
    FrameObjectTail::INSTANCE_BYTES as u64,
    ::core::mem::offset_of!(FrameObjectTail, location_owner) as u64,
    ::core::mem::offset_of!(FrameObjectTail, bindings) as u64,
    ::core::mem::offset_of!(FrameBindingSourceTail<InstanceDictTail>, source) as u64,
    ::core::mem::offset_of!(FrameBindingSourceTail<InstanceDictTail>, trailing) as u64,
    FrameLocalsProxyTail::INSTANCE_BYTES as u64,
]);
""".splitlines()
        + [""]
    )


def _render_rust_owned_class_payload(
    name: str, fields: list[str], *, generic: str | None = None
) -> list[str]:
    parameters = f"<{generic}>" if generic is not None else ""
    return [
        f"impl{parameters} {name}{parameters} {{",
        "    pub const INSTANCE_BYTES: usize =",
        "        ::core::mem::size_of::<Self>() + ::core::mem::size_of::<InstanceDictTail>();",
        "",
        "    #[inline]",
        f"    pub fn owned_values(&self) -> [u64; {len(fields)}] {{",
        "        [" + ", ".join(f"self.{field}" for field in fields) + "]",
        "    }",
        "",
        "    #[inline]",
        f"    pub fn owned_slots(&mut self) -> [&mut u64; {len(fields)}] {{",
        "        [" + ", ".join(f"&mut self.{field}" for field in fields) + "]",
        "    }",
        "}",
        "",
    ]


def _render_rust_struct_sequence(layout: dict) -> list[str]:
    fields = layout["spec_fields"]
    constructors = layout["constructors"]
    stat_visible = layout["stat_visible"]
    stat_hidden = layout["stat_hidden"]
    stat_platform = layout["stat_platform"]
    stat_docs = layout["stat_docs"]
    time_defaults = layout["stat_time_defaults"]
    time_visible = layout["time_visible"]
    time_hidden = layout["time_hidden"]
    platform_cfg = {
        "posix_wasi": 'any(unix, target_os = "wasi")',
        "bsd": 'any(target_vendor = "apple", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd", target_os = "dragonfly")',
        "birthtime": 'any(target_vendor = "apple", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd", windows)',
        "windows": "windows",
        "solaris": 'any(target_os = "solaris", target_os = "illumos")',
    }
    stat_fields = stat_visible + stat_hidden + [name for name, _ in stat_platform]
    time_fields = time_visible + time_hidden
    if (
        set(fields) != {"names", "docs", "visible", "constructor", "name", "doc"}
        or len(fields) != len(set(fields))
        or constructors != ["sequence", "forbidden", "stat", "time"]
        or len(stat_fields) != len(set(stat_fields))
        or set(stat_fields) != stat_docs.keys()
        or any(not re.fullmatch(r"[ -~]+", doc) for doc in stat_docs.values())
        or len(time_fields) != len(set(time_fields))
        or not all(
            re.fullmatch(r"[a-z][a-z0-9_]*", name) for name in stat_fields + time_fields
        )
        or any(platform not in platform_cfg for _, platform in stat_platform)
        or any(
            src not in stat_visible or dest not in stat_hidden
            for src, dest in time_defaults
        )
        or len({dest for _, dest in time_defaults}) != len(time_defaults)
        or time_hidden != ["zone", "gmtoff"]
    ):
        raise WasmAbiManifestError("invalid struct-sequence declaration")

    stat_rows = [(field, None) for field in stat_visible + stat_hidden] + list(
        stat_platform
    )
    lines = [
        "/// The immutable tuple held by the sealed struct-sequence class declaration.",
        "#[derive(Clone, Copy)]",
        "pub struct StructSequenceSpec {",
        *(f"    pub {field}: u64," for field in fields),
        "}",
        "",
        "impl StructSequenceSpec {",
        f"    pub const fn words(self) -> [u64; {len(fields)}] {{",
        "        [" + ", ".join(f"self.{field}" for field in fields) + "]",
        "    }",
        "",
        "    pub const fn from_words(words: &[u64]) -> Option<Self> {",
        "        let &[" + ", ".join(fields) + "] = words else { return None; };",
        "        Some(Self { " + ", ".join(fields) + " })",
        "    }",
        "}",
        "",
        "#[repr(i64)]",
        "#[derive(Clone, Copy, Debug, PartialEq, Eq)]",
        "pub enum StructSequenceConstructor {",
        *(f"    {variant(name)} = {value}," for value, name in enumerate(constructors)),
        "}",
        "",
        "impl StructSequenceConstructor {",
        "    pub const fn from_abi(value: i64) -> Option<Self> {",
        "        match value {",
        *(
            f"            {value} => Some(Self::{variant(name)}),"
            for value, name in enumerate(constructors)
        ),
        "            _ => None,",
        "        }",
        "    }",
        "",
        "    pub const fn admits(self, visible: usize, total: usize) -> bool {",
        "        match self {",
        "            Self::Stat => visible == StatField::VISIBLE && total >= StatField::COMMON_FIELDS,",
        "            Self::Time => visible == StructTimeField::VISIBLE && total == StructTimeField::TOTAL,",
        "            Self::Sequence | Self::Forbidden => true,",
        "        }",
        "    }",
        "}",
        "",
        "#[repr(usize)]",
        "#[derive(Clone, Copy, Debug, PartialEq, Eq)]",
        "pub enum StatField {",
    ]
    for field, platform in stat_rows:
        if platform:
            lines.append(f"    #[cfg({platform_cfg[platform]})]")
        lines.append(f"    {variant(field)},")
    lines.extend(
        [
            "}",
            "",
            "impl StatField {",
            f"    pub const VISIBLE: usize = {len(stat_visible)};",
            f"    pub const COMMON_FIELDS: usize = {len(stat_visible) + len(stat_hidden)};",
            f"    pub const TIME_DEFAULTS: [(Self, Self); {len(time_defaults)}] = [",
            *(
                f"        (Self::{variant(src)}, Self::{variant(dest)}),"
                for src, dest in time_defaults
            ),
            "    ];",
            "",
            "    pub const ALL: &'static [Self] = &[",
        ]
    )
    for field, platform in stat_rows:
        if platform:
            lines.append(f"        #[cfg({platform_cfg[platform]})]")
        lines.append(f"        Self::{variant(field)},")
    lines.extend(
        [
            "    ];",
            "",
            "    pub const fn description(self) -> (Option<&'static ::core::ffi::CStr>, &'static ::core::ffi::CStr) {",
            "        match self {",
        ]
    )
    unnamed = {src for src, _ in time_defaults}
    for field, platform in stat_rows:
        if platform:
            lines.append(f"            #[cfg({platform_cfg[platform]})]")
        name = "None" if field in unnamed else f'Some(c"st_{field}")'
        lines.append(
            f"            Self::{variant(field)} => ({name}, c{json.dumps(stat_docs[field])}),"
        )
    lines.extend(
        [
            "        }",
            "    }",
            "}",
            "",
            "#[repr(usize)]",
            "#[derive(Clone, Copy, Debug, PartialEq, Eq)]",
            "pub enum StructTimeField {",
            *(f"    {variant(field)}," for field in time_fields),
            "}",
            "",
            "impl StructTimeField {",
            f"    pub const VISIBLE: usize = {len(time_visible)};",
            f"    pub const TOTAL: usize = {len(time_fields)};",
            "}",
            "",
        ]
    )
    return lines


def render_rust_native_descriptor_storage(data: dict) -> str:
    layout = data["native_descriptor_storage"]
    references = layout["references"]
    flavors = layout["flavors"]
    flavor_bits = layout["flavor_bits"]
    operation_bits = layout["operation_bits"]
    family_bits = layout["family_bits"]
    families = layout["families"]
    selectors = layout["selectors"] | {
        "ContextProperty": {
            "first": 1,
            "cases": data["context_payload_storage"]["properties"],
        }
    }
    family_shift = flavor_bits + operation_bits
    if (
        set(references) != {"owner", "name", "doc", "getter", "setter", "deleter"}
        or len(references) != len(set(references))
        or len(flavors) != len(set(flavors))
        or not 0 < len(flavors) < 1 << flavor_bits
        or operation_bits != 32
        or family_bits != 8
        or family_shift + family_bits >= 64
        or not 0 < len(families) <= 1 << family_bits
        or len(families) != len(set(families))
        or families[0] != "no_selector"
        or not all(re.fullmatch(r"[a-z][a-z0-9_]*", family) for family in families)
    ):
        raise WasmAbiManifestError("invalid native descriptor storage")
    fields = "\n".join(f"    pub {name}: u64," for name in references)
    slots = "\n".join(f"    {variant(name)}," for name in references)
    ordered = ", ".join(f"Self::{variant(name)}" for name in references)
    reads = "\n".join(f"Self::{variant(name)} => source.{name}," for name in references)
    addresses = "\n".join(
        f"Self::{variant(name)} => &raw mut (*source).{name}," for name in references
    )
    discriminants = "\n".join(
        f"    {variant(name)} = {tag}," for tag, name in enumerate(flavors, 1)
    )
    arms = "\n".join(
        f"    {tag} => Some(Self::{variant(name)}),"
        for tag, name in enumerate(flavors, 1)
    )
    family_tags = "\n".join(
        f"    {variant(name)} = {tag}," for tag, name in enumerate(families)
    )
    family_arms = "\n".join(
        f"    {tag} => Some(Self::{variant(name)}),"
        for tag, name in enumerate(families)
    )
    operation_facts: list[str] = []
    selector_types: list[str] = []
    for name, selector in selectors.items():
        first = selector["first"]
        cases = selector["cases"]
        if (
            not re.fullmatch(r"[A-Z][A-Za-z0-9]*", name)
            or not 0 <= first < first + len(cases) <= 1 << operation_bits
            or len(cases) != len(set(cases))
            or not all(re.fullmatch(r"[a-z][a-z0-9_]*", case) for case in cases)
        ):
            raise WasmAbiManifestError(f"invalid native descriptor selector {name}")
        tags = "\n".join(
            f"    {variant(case)} = {tag}," for tag, case in enumerate(cases, first)
        )
        decode = "\n".join(
            f"    {tag} => Some(Self::{variant(case)}),"
            for tag, case in enumerate(cases, first)
        )
        selector_types.append(
            f"""
#[repr(u32)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum {name} {{
{tags}
}}
impl {name} {{
    pub const fn from_abi(value: u32) -> Option<Self> {{
        match value {{
{decode}
            _ => None,
        }}
    }}
}}
"""
        )
        operation_facts.extend(
            f"{name}::{variant(case)} as u64" for case in sorted(cases)
        )
    facts = [
        str(flavor_bits),
        str(operation_bits),
        str(family_bits),
        "::core::mem::size_of::<NativeDescriptorPayload>() as u64",
        "::core::mem::offset_of!(NativeDescriptorPayload, control) as u64",
        *(
            f"NativeDescriptorReference::{variant(name)} as u64"
            for name in sorted(references)
        ),
        *(
            f"NativeDescriptorFlavor::{variant(name)} as u64"
            for name in sorted(flavors)
        ),
        *(
            f"NativeDescriptorFamily::{variant(name)} as u64"
            for name in sorted(families)
        ),
        *operation_facts,
        *(
            str(field["value"])
            for field in data["cpython_hook_enums"]["TypeAttributeField"]["variants"]
        ),
    ]
    return f"""
#[repr(C)]
pub struct NativeDescriptorReferences {{
{fields}
}}

#[repr(u8)]
#[derive(Clone, Copy)]
pub enum NativeDescriptorReference {{
{slots}
}}

impl NativeDescriptorReference {{
    pub const ALL: [Self; {len(references)}] = [{ordered}];

    /// # Safety
    /// The caller holds the native descriptor's admitted reference record.
    #[inline(always)]
    pub unsafe fn address(self, source: *mut NativeDescriptorReferences) -> *mut u64 {{
        unsafe {{
            match self {{
                {addresses}
            }}
        }}
    }}

    #[inline(always)]
    pub fn get(self, source: &NativeDescriptorReferences) -> u64 {{
        match self {{
            {reads}
        }}
    }}
}}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeDescriptorFlavor {{
{discriminants}
}}

impl NativeDescriptorFlavor {{
    pub const fn from_raw(raw: u64) -> Option<Self> {{
        match raw {{
{arms}
            _ => None,
        }}
    }}
}}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NativeDescriptorFamily {{
{family_tags}
}}
impl NativeDescriptorFamily {{
    const fn from_raw(raw: u64) -> Option<Self> {{
        match raw {{
{family_arms}
            _ => None,
        }}
    }}
}}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NativeDescriptorSelectorWire {{
    pub family: NativeDescriptorFamily,
    pub code: u32,
}}

{"".join(selector_types)}

#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeDescriptorControl(u64);

impl NativeDescriptorControl {{
    pub const fn new(flavor: NativeDescriptorFlavor, selector: NativeDescriptorSelectorWire) -> Self {{
        Self(
            flavor as u64
                | ((selector.code as u64) << {flavor_bits})
                | ((selector.family as u64) << {family_shift}),
        )
    }}

    pub const fn from_raw(raw: u64) -> Self {{
        Self(raw)
    }}

    pub const fn as_raw(self) -> u64 {{
        self.0
    }}

    #[inline(always)]
    pub fn parts(self) -> Option<(NativeDescriptorFlavor, NativeDescriptorSelectorWire)> {{
        let family = NativeDescriptorFamily::from_raw(self.0 >> {family_shift})?;
        let code = (self.0 >> {flavor_bits}) as u32;
        let flavor = NativeDescriptorFlavor::from_raw(self.0 & {(1 << flavor_bits) - 1})?;
        Some((flavor, NativeDescriptorSelectorWire {{ family, code }}))
    }}
}}

#[repr(C)]
pub struct NativeDescriptorPayload {{
    pub references: NativeDescriptorReferences,
    pub control: NativeDescriptorControl,
}}

const _: () = {{
    assert!(::core::mem::size_of::<NativeDescriptorReferences>() == {8 * len(references)});
    assert!(::core::mem::size_of::<NativeDescriptorPayload>() == {8 * (len(references) + 1)});
}};

pub const NATIVE_DESCRIPTOR_STORAGE_ABI: u64 = crate::fingerprint_words([
    {", ".join(facts)},
]);
"""


def render_rust_wrapper_storage(data: dict) -> str:
    layout = data["wrapper_storage"]
    function = layout["function"]
    bound_method = layout["bound_method"]
    property_slots = layout["property_references"]
    property_layout = property_slots + layout["property_scalars"]
    super_slots = layout["super_references"]
    shapes = {
        "FunctionWrapperPayload": function,
        "BoundMethodPayload": bound_method,
        "PropertyPayload": property_layout,
        "SuperPayload": super_slots,
    }
    if (
        function != ["function"]
        or set(bound_method) != {"function", "receiver", "module"}
        or set(property_layout)
        != {"getter", "setter", "deleter", "doc", "name", "getter_doc"}
        or layout["property_scalars"] != ["getter_doc"]
        or set(super_slots) != {"type_bits", "receiver", "receiver_class"}
        or any(len(fields) != len(set(fields)) for fields in shapes.values())
    ):
        raise WasmAbiManifestError("invalid wrapper or super payload")
    word = data["sequence_storage"]["word_bytes"]
    lines = []
    facts = []
    for name, fields in shapes.items():
        lines.extend(
            [
                "#[repr(C)]",
                f"pub struct {name} {{",
                *(f"    pub {field}: u64," for field in fields),
                "}",
                f"const _: () = assert!(::core::mem::size_of::<{name}>() == {word * len(fields)});",
                "",
            ]
        )
        facts.extend(
            [
                f"::core::mem::size_of::<{name}>() as u64",
                *(
                    f"::core::mem::offset_of!({name}, {field}) as u64"
                    for field in sorted(fields)
                ),
            ]
        )
    for name, fields in (
        ("BoundMethodPayload", bound_method),
        ("SuperPayload", super_slots),
    ):
        lines.extend(
            [
                f"impl {name} {{",
                f"    pub const OWNED_COUNT: usize = {len(fields)};",
                "",
                "    #[inline]",
                "    pub fn owned_values(&self) -> [u64; Self::OWNED_COUNT] {",
                f"        [{', '.join(f'self.{field}' for field in fields)}]",
                "    }",
                "",
                "    #[inline]",
                "    pub fn take_owned(&mut self, absent: u64) -> [u64; Self::OWNED_COUNT] {",
                "        [",
                *(
                    f"            ::core::mem::replace(&mut self.{field}, absent),"
                    for field in fields
                ),
                "        ]",
                "    }",
                "}",
                "",
            ]
        )
    slots = function + property_slots
    lines.extend(
        [
            "#[derive(Clone, Copy, Debug, PartialEq, Eq)]",
            "pub enum WrapperReferenceSlot {",
            *(f"    {variant(field)}," for field in slots),
            "}",
            "",
            "impl WrapperReferenceSlot {",
            "    /// # Safety",
            "    /// The caller holds an admitted wrapper payload that owns this slot.",
            "    #[inline(always)]",
            "    pub unsafe fn address(self, payload: *mut u8) -> *mut u64 {",
            "        unsafe {",
            "            match self {",
        ]
    )
    for field in slots:
        name = "FunctionWrapperPayload" if field in function else "PropertyPayload"
        lines.append(
            f"Self::{variant(field)} => &raw mut (*payload.cast::<{name}>()).{field},"
        )
    lines.extend(["            }", "        }", "    }", "}", ""])
    for kind, fields in (("FUNCTION_WRAPPER", function), ("PROPERTY", property_slots)):
        values = ", ".join(
            f"WrapperReferenceSlot::{variant(field)}" for field in fields
        )
        lines.append(
            f"pub const {kind}_OWNED_SLOTS: [WrapperReferenceSlot; {len(fields)}] = [{values}];"
        )
    lines.extend(
        [
            "",
            "pub const WRAPPER_STORAGE_ABI: u64 = crate::fingerprint_words([",
            *(f"    {fact}," for fact in facts),
            "]);",
            "",
        ]
    )
    return "\n".join(lines)


def render_rust_buffer2d_layout(data: dict) -> str:
    layout = data["buffer2d_storage"]
    dimensions = layout["dimension_words"]
    packed = layout["packed_element"]
    tags = (layout["boxed_tag"], layout["packed_tag"])
    if (
        dimensions != ["rows", "cols"]
        or packed != "i64"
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
            "#[derive(Clone, Copy)]",
            "#[repr(transparent)]",
            f"pub struct Buffer2DPackedElement({packed});",
            "impl Buffer2DPackedElement {",
            f"    pub const fn new(value: {packed}) -> Self {{ Self(value) }}",
            f"    pub const fn value(self) -> {packed} {{ self.0 }}",
            "}",
            "const BUFFER2D_PACKED_ELEMENT_BYTES: usize = ::core::mem::size_of::<Buffer2DPackedElement>();",
            "pub const BUFFER2D_PACKED_ELEMENT_SHIFT: u32 = BUFFER2D_PACKED_ELEMENT_BYTES.ilog2();",
            "const _: () = assert!(BUFFER2D_PACKED_ELEMENT_BYTES.is_power_of_two());",
            "pub const BUFFER2D_STORAGE_BYTES: usize = SEQUENCE_STORAGE_WORD_BYTES + LIST_STORAGE_BYTES;",
            "pub const BUFFER2D_PAYLOAD_BYTES: usize =",
            "    BUFFER2D_STORAGE_TAG_OFFSET as usize + BUFFER2D_STORAGE_BYTES;",
            "pub const BUFFER2D_STORAGE_ABI: u64 = crate::fingerprint_words([",
            "    BUFFER2D_STORAGE_BOXED,",
            "    BUFFER2D_STORAGE_BYTES as u64,",
            "    BUFFER2D_PAYLOAD_BYTES as u64,",
            "    BUFFER2D_PACKED_ELEMENT_BYTES as u64,",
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


def _class_declaration_word(layout: dict) -> tuple[list[str], list[int]]:
    bits = layout["declaration_bits"]
    native_slots = layout["native_protocol_slots"]
    native_shift = layout["native_protocol_shift"]
    exception_shift = layout["builtin_exception_shift"]
    exception_width = layout["builtin_exception_bits"]
    abstract = layout["abstract_bit"]
    subclass = layout["has_subclass_bit"]
    patterns = layout["pattern_flag_bits"]
    occupied = [
        *bits.values(),
        abstract,
        subclass,
        *(index for _, index in patterns),
        *range(native_shift, native_shift + len(native_slots)),
        *range(exception_shift, exception_shift + exception_width),
    ]
    if (
        len(occupied) != len(set(occupied))
        or any(not 0 <= index < 64 for index in occupied)
        or exception_width != 16
        or [name for name, _ in patterns] != ["sequence", "mapping", "match_self"]
        or len({name for name, _ in native_slots}) != len(native_slots)
        or any(family not in {"sequence", "mapping"} for _, family in native_slots)
    ):
        raise WasmAbiManifestError("invalid class declaration word")
    all_native = (1 << len(native_slots)) - 1
    sequence = sum(
        1 << index
        for index, (_, family) in enumerate(native_slots)
        if family == "sequence"
    )
    lines = [
        f"pub const CLASS_STATE_ABSTRACT: u64 = 1 << {abstract};",
        f"pub const CLASS_STATE_HAS_SUBCLASS: u64 = 1 << {subclass};",
        *(
            f"pub const CLASS_PATTERN_{name.upper()}: u64 = 1 << {index};"
            for name, index in patterns
        ),
        f"const CLASS_NATIVE_PROTOCOL_SHIFT: u32 = {native_shift};",
        f"const CLASS_NATIVE_PROTOCOL_MASK: u64 = 0x{all_native:x};",
        f"const CLASS_BUILTIN_EXCEPTION_SHIFT: u32 = {exception_shift};",
        "",
        "pub const fn class_native_protocol_word(mask: u64) -> u64 {",
        "    assert!(mask & !CLASS_NATIVE_PROTOCOL_MASK == 0);",
        "    mask << CLASS_NATIVE_PROTOCOL_SHIFT",
        "}",
        "pub const fn class_native_protocol_mask(word: u64) -> u64 {",
        "    (word >> CLASS_NATIVE_PROTOCOL_SHIFT) & CLASS_NATIVE_PROTOCOL_MASK",
        "}",
        "",
        "pub const fn class_builtin_exception_code(word: u64) -> u16 {",
        "    (word >> CLASS_BUILTIN_EXCEPTION_SHIFT) as u16",
        "}",
        "pub const fn class_builtin_exception_word(kind: crate::exception_layout::BuiltinExc) -> u64 {",
        f"    (1 << {bits['BuiltinException']}) | ((kind as u64) << CLASS_BUILTIN_EXCEPTION_SHIFT)",
        "}",
        "",
        "#[macro_export]",
        "macro_rules! define_class_declarations {",
        "    () => {",
        "        #[derive(Clone, Copy)]",
        "        #[repr(u64)]",
        "        pub(crate) enum ClassDeclaration {",
        *(f"            {name} = 1 << {index}," for name, index in bits.items()),
        "        }",
        "    };",
        "}",
        "",
        "#[macro_export]",
        "macro_rules! define_class_native_protocol_slots {",
        "    () => {",
        "        #[repr(u8)]",
        "        #[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "        pub enum NativeProtocolSlot {",
        *(
            f"            {name} = {index},"
            for index, (name, _) in enumerate(native_slots)
        ),
        "        }",
        "        impl NativeProtocolSlot {",
        "            pub const fn bit(self) -> u64 { 1 << self as u8 }",
        "        }",
        "        #[derive(Clone, Copy)]",
        "        pub struct NativeProtocolMask(u64);",
        "        impl NativeProtocolMask {",
        "            pub const fn from_word(bits: u64) -> Option<Self> {",
        f"                if bits & !0x{all_native:x} == 0 {{ Some(Self(bits)) }} else {{ None }}",
        "            }",
        "            pub const fn bits(self) -> u64 { self.0 }",
        "            pub const fn contains(self, slot: NativeProtocolSlot) -> bool {",
        "                self.0 & slot.bit() != 0",
        "            }",
        "            pub const fn has_sequence(self) -> bool {",
        f"                self.0 & 0x{sequence:x} != 0",
        "            }",
        "        }",
        "    };",
        "}",
        "",
    ]
    identity = [
        *bits.values(),
        abstract,
        subclass,
        *(index for _, index in patterns),
        native_shift,
        all_native,
        sequence,
        exception_shift,
        exception_width,
    ]
    return lines, identity


def _class_field_layout(layout: dict) -> tuple[list[str], list[int]]:
    kinds = layout["field_kinds"]
    ordinary = [name for name, family, _ in kinds if family == "ordinary"]
    scalars = [name for name, family, _ in kinds if family == "scalar"]
    codes = [code for _, _, code in kinds]
    if (
        len(codes) != len(set(codes))
        or set(ordinary) != {"Inferred", "DeclaredSlot"}
        or set(scalars) != {"Int", "Float"}
        or len(kinds) != len(ordinary) + len(scalars)
        or not all(0 <= code < 128 for code in codes)
        or layout["intrinsic_scalar_byte_offset"] != 0
    ):
        raise WasmAbiManifestError("invalid managed class field kinds")
    lines = []
    identity = []
    for schema, fields, name, prefix in (
        (
            "field_row",
            ("name", "offset", "kind"),
            "ClassFieldRowSlot",
            "CLASS_FIELD_ROW",
        ),
        ("field_record", ("map", "rows"), "ClassFieldRecordSlot", "CLASS_FIELD_RECORD"),
    ):
        order = layout[schema]
        if len(order) != len(fields) or set(order) != set(fields):
            raise WasmAbiManifestError(f"invalid managed class {schema}")
        identity.extend(order.index(field) for field in fields)
        parameters = ", ".join(f"{field}: u64" for field in fields)
        lines.extend(
            [
                "#[repr(usize)]",
                f"pub enum {name} {{",
                *(
                    f"    {variant(field)} = {index},"
                    for index, field in enumerate(order)
                ),
                "}",
                f"pub const {prefix}_WORDS: usize = {len(order)};",
                f"pub const fn class_{schema}({parameters}) -> [u64; {prefix}_WORDS] {{",
                "    [" + ", ".join(order) + "]",
                "}",
                "",
            ]
        )
    variants = [
        (f"Intrinsic(ScalarValueKind::{name})" if family == "scalar" else name, code)
        for name, family, code in kinds
    ]
    lines.extend(
        [
            f"pub const CLASS_INTRINSIC_SCALAR_OFFSET: usize = {layout['intrinsic_scalar_byte_offset']};",
            "",
            "#[macro_export]",
            "macro_rules! define_class_field_kinds {",
            "    () => {",
            "        #[derive(Clone, Copy, Debug, Eq, PartialEq)]",
            "        pub(crate) enum ScalarValueKind {",
            *(f"            {name}," for name in scalars),
            "        }",
            "        #[derive(Clone, Copy, Debug, Eq, PartialEq)]",
            "        pub(crate) enum ClassFieldKind {",
            *(f"            {name}," for name in ordinary),
            "            Intrinsic(ScalarValueKind),",
            "        }",
            "        impl ClassFieldKind {",
            "            pub(crate) const fn code(self) -> i64 {",
            "                match self {",
            *(
                f"                    Self::{name} => {code},"
                for name, code in variants
            ),
            "                }",
            "            }",
            "            pub(crate) const fn from_code(code: i64) -> Option<Self> {",
            "                match code {",
            *(
                f"                    {code} => Some(Self::{name}),"
                for name, code in variants
            ),
            "                    _ => None,",
            "                }",
            "            }",
            "        }",
            "    };",
            "}",
            "",
        ]
    )
    identity.extend([*codes, layout["intrinsic_scalar_byte_offset"]])
    return lines, identity


def _builtin_type_tags(data: dict) -> list[tuple[str, int, str]]:
    layout = data["builtin_type_tags"]
    rows = [(name, tag, spelling) for name, tag, spelling in layout["tags"]]
    spellings = [spelling for _, _, spelling in rows if spelling]
    if (
        len({name for name, _, _ in rows}) != len(rows)
        or len({tag for _, tag, _ in rows}) != len(rows)
        or len(set(spellings)) != len(spellings)
        or any(
            not re.fullmatch(r"[A-Z][A-Za-z0-9]*", name)
            or (spelling and not re.fullmatch(r"[A-Za-z][A-Za-z0-9_]*", spelling))
            or type(tag) is not int
            or not 0 <= tag < 1 << 31
            or tag in layout["retired"]
            for name, tag, spelling in rows
        )
    ):
        raise WasmAbiManifestError("invalid builtin type tags")
    return rows


def render_rust_builtin_type_tags(data: dict) -> str:
    rows = _builtin_type_tags(data)
    return "\n".join(
        [
            "#[repr(i64)]",
            "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
            "pub enum BuiltinTypeTag {",
            *(f"    {name} = {tag}," for name, tag, _ in rows),
            "}",
            "",
            "impl BuiltinTypeTag {",
            "    pub const fn public_name(self) -> Option<&'static str> {",
            "        match self {",
            *(
                f'            Self::{name} => Some("{spelling}"),'
                for name, _, spelling in rows
                if spelling
            ),
            "            _ => None,",
            "        }",
            "    }",
            "",
            "    pub const fn from_abi(tag: i64) -> Option<Self> {",
            "        match tag {",
            *(f"            {tag} => Some(Self::{name})," for name, tag, _ in rows),
            "            _ => None,",
            "        }",
            "    }",
            "}",
            "",
            "pub const BUILTIN_TYPE_TAGS_ABI: u64 = crate::fingerprint_words([",
            *(f"    BuiltinTypeTag::{name} as u64," for name, _, _ in rows),
            "]);",
            "",
        ]
    )


def render_rust_type_parameter_kinds(data: dict) -> str:
    kinds = data["type_parameter_kinds"]["kinds"]
    if len(set(kinds)) != len(kinds) or not all(
        re.fullmatch(r"[A-Z][A-Za-z0-9]*", kind) for kind in kinds
    ):
        raise WasmAbiManifestError("invalid type parameter kinds")
    return "\n".join(
        [
            "/// What a PEP 695 declaration makes.",
            "#[repr(i64)]",
            "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
            "pub enum TypeParameterKind {",
            *(f"    {kind} = {index}," for index, kind in enumerate(kinds)),
            "}",
            "",
            "impl TypeParameterKind {",
            "    pub const fn from_abi(kind: i64) -> Option<Self> {",
            "        match kind {",
            *(
                f"            {index} => Some(Self::{kind}),"
                for index, kind in enumerate(kinds)
            ),
            "            _ => None,",
            "        }",
            "    }",
            "}",
            "",
            "pub const TYPE_PARAMETER_KINDS_ABI: u64 = crate::fingerprint_words([",
            *(f"    TypeParameterKind::{kind} as u64," for kind in kinds),
            "]);",
            "",
        ]
    )


def render_python_builtin_type_tags(data: dict) -> str:
    rows = _builtin_type_tags(data)
    return "\n".join(
        [
            "",
            "BUILTIN_TYPE_TAGS = {",
            *(f'    "{spelling}": {tag},' for _, tag, spelling in rows if spelling),
            "}",
            "",
        ]
    )


def render_rust_class_layout_policy(data: dict) -> str:
    layout = data["class_storage"]
    flags = layout["layout_policy_flags"]
    fields = layout["layout_policy_fields"]
    types = {
        "instance_shape": ("u16", 16),
        "exception_root": ("crate::exception_layout::ExceptionLayoutRoot", 8),
        "instance_kind": ("u32", 32),
    }
    if (
        len(flags) != len(set(flags))
        or any(not re.fullmatch(r"[A-Z][A-Za-z0-9]*", flag) for flag in flags)
        or [name for name, _, _ in fields] != list(types)
    ):
        raise WasmAbiManifestError("invalid class layout policy declarations")
    occupied = (1 << len(flags)) - 1
    for name, shift, width in fields:
        if shift < 0 or shift + width > 64 or width != types[name][1]:
            raise WasmAbiManifestError(f"invalid class layout policy field {name}")
        mask = ((1 << width) - 1) << shift
        if mask & occupied:
            raise WasmAbiManifestError(f"overlapping class layout policy field {name}")
        occupied |= mask
    flag_constants = {
        flag: "CLASS_POLICY_" + re.sub(r"(?<!^)(?=[A-Z])", "_", flag).upper()
        for flag in flags
    }
    lines = [
        *(
            f"const {flag_constants[flag]}: u64 = 1 << {index};"
            for index, flag in enumerate(flags)
        ),
        *(
            line
            for name, shift, width in fields
            for line in (
                f"const CLASS_POLICY_{name.upper()}_SHIFT: u32 = {shift};",
                f"const CLASS_POLICY_{name.upper()}_MASK: u64 = {((1 << width) - 1) << shift:#x};",
            )
        ),
        "",
        "/// Independently published flags of the class layout-policy word.",
        "#[repr(u64)]",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "pub enum ClassLayoutPolicyFlag {",
        *(f"    {flag} = {flag_constants[flag]}," for flag in flags),
        "}",
        "",
        "#[repr(transparent)]",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "pub struct ClassLayoutPolicy(u64);",
        "",
        "impl ClassLayoutPolicy {",
        "    pub const EMPTY: Self = Self(0);",
        "    pub const fn from_bits(bits: u64) -> Self { Self(bits) }",
        "    pub const fn bits(self) -> u64 { self.0 }",
        "",
        "    pub const fn contains(self, flag: ClassLayoutPolicyFlag) -> bool {",
        "        self.0 & flag as u64 != 0",
        "    }",
        "    pub const fn with(self, flag: ClassLayoutPolicyFlag) -> Self {",
        "        Self(self.0 | flag as u64)",
        "    }",
        "    pub const fn without(self, flag: ClassLayoutPolicyFlag) -> Self {",
        "        Self(self.0 & !(flag as u64))",
        "    }",
    ]
    for name, _, _ in fields:
        rust_type, _ = types[name]
        shift = f"CLASS_POLICY_{name.upper()}_SHIFT"
        mask = f"CLASS_POLICY_{name.upper()}_MASK"
        if name == "exception_root":
            return_type = f"Option<{rust_type}>"
            decode = f"{rust_type}::from_u8(((self.0 & {mask}) >> {shift}) as u8)"
        else:
            return_type = rust_type
            decode = f"((self.0 & {mask}) >> {shift}) as {rust_type}"
        lines.extend(
            [
                "",
                f"    pub const fn {name}(self) -> {return_type} {{ {decode} }}",
                f"    pub const fn with_{name}(self, value: {rust_type}) -> Self {{",
                f"        Self((self.0 & !{mask}) | ((value as u64) << {shift}))",
                "    }",
            ]
        )
    return "\n".join(lines + ["}", ""])


def _module_registry_policy(data: dict) -> dict:
    policy = data["module_registry_policy"]
    kinds = policy["kinds"]
    flags = policy["flags"]
    states = policy["module_states"]
    if (
        len(policy["magic"]) != 8
        or not policy["magic"].isalnum()
        or not policy["magic"].isascii()
        or not re.fullmatch(r"molt_[a-z0-9_]+", policy["source_digests_symbol"])
        or not 0 < policy["schema"] <= 0xFFFFFFFF
        or not 0 <= policy["absent_module"] <= 0xFFFFFFFF
        or not 0 <= policy["absent_root"] <= 0xFF
        or any(
            not tags or len(tags) != len(set(tags.values())) for tags in (kinds, states)
        )
        or any(
            type(tag) is not int or not 0 <= tag <= 0xFF
            for tags in (kinds, states)
            for tag in tags.values()
        )
        or not 0 < len(flags) <= 8
        or len(set(flags)) != len(flags)
        or any(
            not re.fullmatch(r"[a-z][a-z0-9_]*", name)
            for name in (*flags, *kinds, *states)
        )
    ):
        raise WasmAbiManifestError("invalid module registry policy")
    return policy


def render_python_registry_policy(data: dict) -> str:
    policy = _module_registry_policy(data)
    flags = policy["flags"]
    return "\n".join(
        [
            "",
            f"MODULE_REGISTRY_SCHEMA_VERSION = {policy['schema']}",
            f"NO_MODULE_ID = {policy['absent_module']:#x}",
            f"ModuleRegistryKind = Literal[{', '.join(repr(name) for name in policy['kinds'])}]",
            f"MODULE_KIND_CODES: Mapping[ModuleRegistryKind, int] = MappingProxyType({policy['kinds']!r})",
            *(
                f"MODULE_KIND_{name.upper()} = {value}"
                for name, value in policy["kinds"].items()
            ),
            *(
                f"MODULE_FLAG_{name.upper()} = {1 << bit:#04x}"
                for bit, name in enumerate(flags)
            ),
            f"MODULE_FLAG_KNOWN_MASK = {(1 << len(flags)) - 1:#04x}",
            "",
            "# The data object of the program's source digests: its symbol, its header",
            "# (registry digest prefix, count) and one row per module (row id, SHA-256,",
            "# whether the text is the bytes).",
            f"MODULE_SOURCE_DIGESTS_SYMBOL = {policy['source_digests_symbol']!r}",
            f"MODULE_SOURCE_DIGESTS_HEADER = Struct({_struct_format(data, 'source_digests')!r})",
            f"MODULE_SOURCE_DIGEST_ROW = Struct({_struct_format(data, 'source_digest')!r})",
            "",
        ]
    )


# One wire field: its width, its Rust type, and its ``struct`` format.
_REGISTRY_FIELDS = {
    "u8": (1, "u8", "B"),
    "u32": (4, "u32", "I"),
    "u64": (8, "u64", "Q"),
    "digest": (16, "[u8; 16]", "16s"),
    "sha256": (32, "[u8; 32]", "32s"),
}


def _struct_format(data: dict, record: str) -> str:
    fields = data["module_registry_records"][record]
    return "<" + "".join(_REGISTRY_FIELDS[kind][2] for _, kind in fields)


def _rust_byte_enum(name: str, tags: dict[str, int]) -> list[str]:
    return [
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "#[repr(u8)]",
        f"pub enum {name} {{",
        *(f"    {variant(tag_name)} = {tag}," for tag_name, tag in tags.items()),
        "}",
        f"impl {name} {{",
        "    pub const fn from_abi(tag: u8) -> Option<Self> {",
        "        match tag {",
        *(
            f"            {tag} => Some(Self::{variant(tag_name)}),"
            for tag_name, tag in tags.items()
        ),
        "            _ => None,",
        "        }",
        "    }",
        "    pub const fn code(self) -> u8 { self as u8 }",
        "}",
        "",
    ]


def render_rust_registry_policy(data: dict) -> str:
    policy = _module_registry_policy(data)
    kinds = policy["kinds"]
    flags = policy["flags"]
    return "\n".join(
        [
            f"pub const MODULE_REGISTRY_SCHEMA_VERSION: u32 = {policy['schema']};",
            f'pub const MODULE_REGISTRY_MAGIC: u64 = u64::from_le_bytes(*b"{policy["magic"]}");',
            "/// The data symbol of the program's source digests in a linked WASM program.",
            f'pub const MODULE_SOURCE_DIGESTS_SYMBOL: &str = "{policy["source_digests_symbol"]}";',
            f"pub const NO_MODULE_ID: u32 = {policy['absent_module']:#x};",
            f"pub const NO_RUNTIME_ROOT: u8 = {policy['absent_root']:#04x};",
            "",
            *_rust_byte_enum("RegistryKind", kinds),
            *_rust_byte_enum("ModuleLifecycleState", policy["module_states"]),
            *_rust_module_ready_word(policy["ready_word"]),
            "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
            "#[repr(u8)]",
            "pub enum RegistryFlag {",
            *(f"    {variant(name)} = 1 << {bit}," for bit, name in enumerate(flags)),
            "}",
            "impl RegistryFlag {",
            "    pub const fn mask(self) -> u8 { self as u8 }",
            "}",
            "",
            "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
            "pub struct RegistryFlags(u8);",
            "impl RegistryFlags {",
            f"    const MASK: u8 = {(1 << len(flags)) - 1:#04x};",
            "    pub const fn from_abi(flags: u8) -> Option<Self> {",
            "        if flags & !Self::MASK != 0 { return None; }",
            "        Some(Self(flags))",
            "    }",
            "    pub const fn code(self) -> u8 { self.0 }",
            "    pub const fn contains(self, flag: RegistryFlag) -> bool { self.0 & flag.mask() != 0 }",
            "    pub const fn without(self, flag: RegistryFlag) -> Self { Self(self.0 & !flag.mask()) }",
            "}",
            "",
        ]
    )


def _rust_module_ready_word(storage: str) -> list[str]:
    if storage != "u64":
        raise WasmAbiManifestError(
            "module ready storage must hold one boxed value word"
        )
    atomic = "::core::sync::atomic"
    ordering = f"{atomic}::Ordering"
    nonzero = "::core::num::NonZeroU64"
    return [
        "/// Borrowed module value from the application image's ready block.",
        "#[repr(transparent)]",
        "#[derive(Debug)]",
        f"pub struct ModuleReadyWord({atomic}::AtomicU64);",
        "impl ModuleReadyWord {",
        "    pub const BYTES: usize = ::core::mem::size_of::<Self>();",
        "    pub const ALIGNMENT: usize = ::core::mem::align_of::<Self>();",
        "    pub const SHIFT: u32 = Self::BYTES.ilog2();",
        "    pub const BITS: ::core::num::NonZeroU32 =",
        "        ::core::num::NonZeroU32::new(u64::BITS).unwrap();",
        "    pub const EMPTY_BITS: u64 = 0;",
        "    pub fn block_words(rows: usize) -> usize { rows.max(1) }",
        "    #[inline]",
        f"    pub fn load(&self, order: {ordering}) -> Option<{nonzero}> {{",
        f"        {nonzero}::new(self.0.load(order))",
        "    }",
        "    #[inline]",
        f"    pub fn publish(&self, value: {nonzero}) {{",
        f"        self.0.store(value.get(), {ordering}::Release);",
        "    }",
        "    #[inline]",
        "    pub fn clear(&self) {",
        f"        self.0.store(Self::EMPTY_BITS, {ordering}::Release);",
        "    }",
        "}",
        "",
    ]


def render_rust_registry_records(data: dict) -> str:
    records = data["module_registry_records"]
    if set(records) != {
        "header",
        "row",
        "displacement",
        "slot",
        "name_length",
        "source_digests",
        "source_digest",
    }:
        raise WasmAbiManifestError("invalid module registry record families")
    widths = {kind: width for kind, (width, _, _) in _REGISTRY_FIELDS.items()}
    lines = [
        "/// The linked initializer's word before target-specific pointer admission.",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "pub struct RegistryInitializerWord(u64);",
        "impl RegistryInitializerWord {",
        "    pub const EMPTY_BITS: u64 = 0;",
        "    pub const fn from_abi(bits: u64) -> Self { Self(bits) }",
        "    pub const fn is_empty(self) -> bool { self.0 == Self::EMPTY_BITS }",
        "    pub const fn bits(self) -> u64 { self.0 }",
        "}",
        "",
    ]
    for record, fields in records.items():
        if (
            not fields
            or len({field for field, _ in fields}) != len(fields)
            or any(
                not re.fullmatch(r"[a-z][a-z0-9_]*", field) or kind not in widths
                for field, kind in fields
            )
        ):
            raise WasmAbiManifestError(f"invalid module registry {record} fields")
        name = f"RegistryWire{variant(record)}"
        end = 0
        offsets = []
        for field, kind in fields:
            start = end
            end += widths[kind]
            offsets.append((field, kind, start, end))
        lines.extend(
            [
                "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
                f"pub struct {name} {{",
                *(
                    f"    pub {field}: {_REGISTRY_FIELDS[kind][1]},"
                    for field, kind, _, _ in offsets
                ),
                "}",
                f"impl {name} {{",
                f"    pub const BYTES: usize = {end};",
            ]
        )
        if record == "row":
            _, kind, start, stop = next(
                item for item in offsets if item[0] == "init_ptr"
            )
            header_bytes = sum(
                widths[field_kind] for _, field_kind in records["header"]
            )
            if (
                kind != "u64"
                or (header_bytes + start) % widths[kind]
                or end % widths[kind]
            ):
                raise WasmAbiManifestError(
                    "module initializer relocation must occupy an aligned u64"
                )
            lines.extend(
                [
                    f"    const INIT_PTR_OFFSET: usize = {start};",
                    f"    pub const INIT_PTR_BYTES: usize = {stop - start};",
                    "    pub const INIT_PTR_ALIGNMENT: usize = Self::INIT_PTR_BYTES;",
                    "",
                    "    pub fn init_ptr_relocation(row: usize) -> u64 {",
                    "        (RegistryWireHeader::BYTES + Self::INIT_PTR_OFFSET) as u64",
                    "            + row as u64 * Self::BYTES as u64",
                    "    }",
                    "",
                    "    pub fn row_at_init_ptr_relocation(offset: u64) -> Option<usize> {",
                    "        let relative = offset.checked_sub(Self::init_ptr_relocation(0))?;",
                    "        if !relative.is_multiple_of(Self::BYTES as u64) { return None; }",
                    "        usize::try_from(relative / Self::BYTES as u64).ok()",
                    "    }",
                ]
            )
        lines.extend(
            [
                "",
                "    #[inline]",
                "    pub fn decode(bytes: &[u8; Self::BYTES]) -> Self {",
                "        Self {",
            ]
        )
        for field, kind, start, end in offsets:
            encoded = f'bytes[{start}..{end}].try_into().expect("fixed wire field")'
            if kind not in ("digest", "sha256"):
                encoded = f"{kind}::from_le_bytes({encoded})"
            lines.append(f"            {field}: {encoded},")
        lines.extend(
            [
                "        }",
                "    }",
                "",
                "    pub fn encode(self) -> [u8; Self::BYTES] {",
                "        let mut bytes = [0; Self::BYTES];",
            ]
        )
        for field, kind, start, end in offsets:
            value = f"self.{field}" + (
                "" if kind in ("digest", "sha256") else ".to_le_bytes()"
            )
            lines.append(f"        bytes[{start}..{end}].copy_from_slice(&{value});")
        lines.extend(["        bytes", "    }", "}", ""])
    return "\n".join(lines)


def render_rust_class_storage(data: dict) -> str:
    layout = data["class_storage"]
    slots = {name: index for index, name in enumerate(layout["words"])}
    references = layout["reference_order"]
    optional = layout["optional_tail"]
    scalars = sorted(slots.keys() - set(references))
    storage = layout["scalar_words"]
    atomic = "::core::sync::atomic"
    scalar_types = {
        "atomic_u64": (f"{atomic}::AtomicU64", f"{atomic}::AtomicU64::new(0)", 1),
        "atomic_usize": (f"{atomic}::AtomicUsize", f"{atomic}::AtomicUsize::new(0)", 2),
        "declarations": ("$declarations", "declarations", 3),
        "layout_policy": ("$layout_policy", "layout_policy", 4),
    }
    if (
        len(slots) != len(layout["words"])
        or len(references) != len(set(references))
        or any(not re.fullmatch(r"[a-z][a-z0-9_]*", word) for word in slots)
        or not set(references) <= slots.keys()
        or optional not in references
        or slots[optional] != len(slots) - 1
        or not {"layout_version", "lifecycle_plan"} <= set(scalars)
        or set(storage) != set(scalars)
        or any(kind not in scalar_types for kind in storage.values())
    ):
        raise WasmAbiManifestError("invalid class_storage slots or reference order")
    declaration_lines, declaration_identity = _class_declaration_word(layout)
    field_lines, field_identity = _class_field_layout(layout)
    slot_record = layout["slot_record"]
    slot_flags = layout["slot_policy_flags"]
    if (
        len(slot_record) != 2
        or set(slot_record) != {"names", "policy"}
        or len(slot_flags) != 3
        or set(slot_flags) != {"allows_dict", "allows_weakref", "variable_sized"}
    ):
        raise WasmAbiManifestError("invalid class slot declaration fields")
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
        "pub const CLASS_PAYLOAD_BYTES: usize = CLASS_PAYLOAD_WORDS * SEQUENCE_STORAGE_WORD_BYTES;",
        f"pub const CLASS_STRUCT_SEQUENCE_PAYLOAD_BYTES: usize = {len(slots)} * SEQUENCE_STORAGE_WORD_BYTES;",
        "pub const CLASS_LAYOUT_VERSION_OFFSET: i32 = ClassScalarSlot::LayoutVersion.byte_offset() as i32;",
        "pub const CLASS_LIFECYCLE_PLAN_OFFSET: i32 = ClassScalarSlot::LifecyclePlan.byte_offset() as i32;",
        "pub const CLASS_PAYLOAD_ABI: u64 = crate::fingerprint_words([",
        *(f"    {slots[field]}," for field in references),
        *(f"    ClassScalarSlot::{variant(field)} as u64," for field in scalars),
        *(f"    {scalar_types[storage[field]][2]}," for field in scalars),
        "    SEQUENCE_STORAGE_WORD_BYTES as u64,",
        "    CLASS_PAYLOAD_WORDS as u64,",
        "    ClassSlotRecord::WORDS as u64,",
        *(f"    {slot_record.index(field)}," for field in sorted(slot_record)),
        *(f"    {1 << slot_flags.index(flag)}," for flag in sorted(slot_flags)),
        *(f"    {word}," for word in declaration_identity),
        *(f"    {word}," for word in field_identity),
        "]);",
        "",
        *declaration_lines,
        *field_lines,
        "",
        "/// The boxed fields of a sealed class slot declaration tuple.",
        "#[derive(Clone, Copy)]",
        f"pub struct ClassSlotRecord([u64; {len(slot_record)}]);",
        "impl ClassSlotRecord {",
        f"    pub const WORDS: usize = {len(slot_record)};",
        "    pub const fn new(names: u64, policy: u64) -> Self {",
        f"        Self([{', '.join(slot_record)}])",
        "    }",
        "    pub const fn words(self) -> [u64; Self::WORDS] { self.0 }",
        "    pub fn read(words: &[u64]) -> Option<Self> {",
        "        Some(Self(words.try_into().ok()?))",
        "    }",
        *(
            f"    pub const fn {field}(self) -> u64 {{ self.0[{index}] }}"
            for index, field in enumerate(slot_record)
        ),
        "}",
        "",
        "#[macro_export]",
        "macro_rules! define_class_slot_policy {",
        "    () => {",
        "        /// The sealed capability result of class slot admission.",
        "        #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]",
        "        pub(crate) struct ClassSlotPolicy {",
        *(f"            pub(crate) {flag}: bool," for flag in slot_flags),
        "        }",
        "        impl ClassSlotPolicy {",
        f"            const MASK: i64 = {(1 << len(slot_flags)) - 1};",
        "            const fn code(self) -> i64 {",
        "                "
        + " | ".join(
            f"((self.{flag} as i64) << {index})"
            for index, flag in enumerate(slot_flags)
        ),
        "            }",
        "            const fn from_code(flags: i64) -> Option<Self> {",
        "                if flags & !Self::MASK != 0 { return None; }",
        "                Some(Self {",
        *(
            f"                    {flag}: flags & (1 << {index}) != 0,"
            for index, flag in enumerate(slot_flags)
        ),
        "                })",
        "            }",
        "        }",
        "    };",
        "}",
        "",
        "/// Project exact storage types without extending the caller's borrow.",
        "#[macro_export]",
        "macro_rules! define_class_scalar_storage {",
        "    ($declarations:ty, $layout_policy:ty) => {",
        "        struct ClassScalarStorage;",
        "        impl ClassScalarStorage {",
        *(
            line
            for field in scalars
            for line in (
                "            #[inline]",
                f"            unsafe fn {field}(class: *mut u8) -> *mut {scalar_types[storage[field]][0]} {{",
                f"                unsafe {{ class.add($crate::ClassScalarSlot::{variant(field)}.byte_offset()).cast() }}",
                "            }",
            )
        ),
        "            /// Initialize every scalar exactly once while the class is unpublished.",
        "            unsafe fn initialize(",
        "                class: *mut u8, declarations: $declarations, layout_policy: $layout_policy,",
        "            ) {",
        "                unsafe {",
        *(
            f"                    Self::{field}(class).write({scalar_types[storage[field]][1]});"
            for field in scalars
        ),
        "                }",
        "            }",
        "        }",
        "        const _: () = {",
        "            use ::core::mem::{align_of, size_of};",
        *(
            line
            for rust_type, _, _ in scalar_types.values()
            for line in (
                f"            assert!(size_of::<{rust_type}>() <= $crate::SEQUENCE_STORAGE_WORD_BYTES);",
                f"            assert!(align_of::<{rust_type}>() <= $crate::SEQUENCE_STORAGE_WORD_BYTES);",
            )
        ),
        "        };",
        "    };",
        "}",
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
    generic = layout["generic_class"]
    lookups = layout["lookups"]
    names = load_names()
    if (
        len(fields) != len(set(fields))
        or any(not re.fullmatch(r"[a-z][a-z0-9_]*", field) for field in fields)
        or "defaults" not in fields
        or type(defaults) is not int
        or not 0 < defaults <= 0xFF
        or type(empty) is not int
        or not 0 < empty < (1 << 64)
        or type(generic) is not int
        or not 0 < generic < (1 << 64)
        or generic == empty
        or lookups.get("ordinary") != 0
        or any(
            type(value) is not int or not 0 <= value < 1 << 64
            for value in lookups.values()
        )
        or len(set(lookups.values())) != len(lookups)
    ):
        raise WasmAbiManifestError("invalid method_site_storage record")
    # The record word orders the lookups; the table is their one authority.
    lookup_order = tuple(sorted(lookups, key=lookups.__getitem__))
    lines = [
        f"pub const METHOD_SITE_MAX_DEFAULTS: usize = {defaults};",
        f"pub const METHOD_SITE_EMPTY_CLASS: u64 = {empty};",
        f"pub const METHOD_SITE_GENERIC_CLASS: u64 = {generic};",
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
            "    METHOD_SITE_GENERIC_CLASS,",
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
    anchors = plan["builtin_anchors"]
    phases = anchors["phases"]
    steps = anchors["steps"]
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
    if (
        not 1 < len(phases) <= 255
        or len(set(phases)) != len(phases)
        or len(steps) != len(phases) - 1
        or len({name for name, _ in steps}) != len(steps)
        or any(not re.fullmatch(r"[a-z][a-z0-9_]*", name) for name in phases)
        or any(
            not re.fullmatch(r"[a-z][a-z0-9_]*", name) or not label
            for name, label in steps
        )
    ):
        raise WasmAbiManifestError("invalid builtin class anchor lifecycle")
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
        "/// State of the canonical builtin class anchor bank.",
        "#[repr(u8)]",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "pub enum BuiltinClassAnchorPhase {",
        *(f"    {variant(phase)} = {index}," for index, phase in enumerate(phases, 1)),
        "}",
        "impl BuiltinClassAnchorPhase {",
        "    pub const fn code(self) -> u8 { self as u8 }",
        "}",
        "",
        "/// The legal adjacent transitions in the builtin anchor lifecycle.",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "pub enum BuiltinClassAnchorStep {",
        *(f"    {variant(name)}," for name, _ in steps),
        "}",
        "impl BuiltinClassAnchorStep {",
        "    pub const fn phases(self) -> (BuiltinClassAnchorPhase, BuiltinClassAnchorPhase) {",
        "        use BuiltinClassAnchorPhase::*;",
        "        match self {",
        *(
            f"            Self::{variant(name)} => ({variant(phases[index])}, {variant(phases[index + 1])}),"
            for index, (name, _) in enumerate(steps)
        ),
        "        }",
        "    }",
        "    pub const fn description(self) -> &'static str {",
        "        match self {",
        *(
            f"            Self::{variant(name)} => {json.dumps(label)},"
            for name, label in steps
        ),
        "        }",
        "    }",
        "}",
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
        *(
            f"    BuiltinClassAnchorPhase::{variant(phase)}.code() as u64,"
            for phase in sorted(phases)
        ),
        "]);",
    ]
    return "\n".join(lines) + "\n"


def render_rust_gc_layout(data: dict) -> str:
    layout = data["gc_layout"]
    generations = layout["generations"]
    generation_bits = layout["generation_bits"]
    tracked = layout["tracked_bit"]
    members = layout["member_words"]
    features = layout["target_features"]
    if (
        generation_bits not in range(1, 8)
        or not 0 < generations < 1 << generation_bits
        or not 0 <= tracked < 64 - generation_bits - 1
        or members != ["slot", "ordinal"]
        or set(features)
        != {"tracks_empty_dicts", "reports_collection_cost", "counts_trashcan_nesting"}
        or len(features) != len(set(features))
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
        "/// Target features in the runtime-only collector policy word.",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "#[repr(u64)]",
        "pub enum GcTargetFeature {",
        *(f"    {variant(name)} = 1 << {bit}," for bit, name in enumerate(features)),
        "}",
        "impl GcTargetFeature {",
        "    pub const fn mask(self) -> u64 { self as u64 }",
        "}",
        "",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "#[repr(transparent)]",
        "pub struct GcTargetFeatures(u64);",
        "impl GcTargetFeatures {",
        "    const KNOWN: u64 = "
        + " | ".join(f"GcTargetFeature::{variant(name)}.mask()" for name in features)
        + ";",
        "    pub const EMPTY: Self = Self(0);",
        "    pub const fn bits(self) -> u64 { self.0 }",
        "    pub const fn from_bits(bits: u64) -> Option<Self> {",
        "        if bits & !Self::KNOWN == 0 { Some(Self(bits)) } else { None }",
        "    }",
        "    pub const fn with(self, feature: GcTargetFeature) -> Self {",
        "        Self(self.0 | feature.mask())",
        "    }",
        "}",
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


def render_rust_spliced_home_key_space(data: dict) -> str:
    tags = data["frame_record"]["spliced_home_key_spaces"]
    if (
        set(tags) != {"code_slot", "stateful_offset"}
        or len(set(tags.values())) != len(tags)
        or any(not 0 <= tag <= 255 for tag in tags.values())
    ):
        raise WasmAbiManifestError("invalid spliced frame home key spaces")
    return "\n".join(_rust_byte_enum("SplicedHomeKeySpace", tags))


def render_rust_frame_record(data: dict) -> str:
    layout = data["frame_record"]
    header = layout["header"]
    flags = layout["flags"]
    home = layout["home"]
    kinds = layout["home_kinds"]
    reference_bit = layout["home_reference_bit"]
    retired_malformed = layout["retired_malformed_home_kind"]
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
        or not -(1 << 63) <= retired_malformed < 0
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
        "pub const FRAME_RECORD_HEADER_WORDS: usize = FRAME_RECORD_HEADER_BYTES as usize / ::core::mem::size_of::<u64>();",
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
        "    pub const fn word_index(self) -> usize {",
        "        (self.offset() as i64 + FRAME_RECORD_HEADER_BYTES) as usize / ::core::mem::size_of::<u64>()",
        "    }",
        "}",
        *(
            f"pub const FRAME_RECORD_{flag.upper()}: u64 = 1 << {index};"
            for index, flag in enumerate(flags)
        ),
        "",
        "/// A storage kind published by a live frame or a retired binding.",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "#[repr(i64)]",
        "pub enum FrameHomeKind {",
        *(f"    {variant(kind)} = {tag}," for kind, tag in sorted(kinds.items())),
        "}",
        "impl FrameHomeKind {",
        "    pub const fn code(self) -> i64 { self as i64 }",
        "    pub const fn from_code(code: i64) -> Option<Self> {",
        "        match code {",
        *(
            f"            {tag} => Some(Self::{variant(kind)}),"
            for kind, tag in sorted(kinds.items())
        ),
        "            _ => None,",
        "        }",
        "    }",
        "    pub const fn holds_reference(self) -> bool {",
        "        self.code() & FRAME_HOME_HOLDS_REFERENCE != 0",
        "    }",
        "}",
        "",
        "/// A physical binding-home pair. Kind is decoded before following a reference.",
        "#[derive(Clone, Copy)]",
        "#[repr(C)]",
        "pub struct FrameBindingHome {",
        *(
            f"    {'kind: i64' if field == 'kind' else 'pub bits: u64'},"
            for field in home
        ),
        "}",
        "impl FrameBindingHome {",
        "    pub const UNBOUND: Self = Self::new(FrameHomeKind::Unbound, 0);",
        f"    pub const RETIRED_MALFORMED: Self = Self {{ kind: {retired_malformed}, bits: 0 }};",
        "    pub const fn new(kind: FrameHomeKind, bits: u64) -> Self {",
        "        Self { kind: kind.code(), bits }",
        "    }",
        "    pub const fn kind(self) -> Option<FrameHomeKind> { FrameHomeKind::from_code(self.kind) }",
        "    pub const fn holds_reference(self) -> bool {",
        "        match self.kind() {",
        "            Some(kind) => kind.holds_reference(),",
        "            None => false,",
        "        }",
        "    }",
        "    pub const fn is_retired_malformed(self) -> bool { self.kind == Self::RETIRED_MALFORMED.kind }",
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
        f"pub const FRAME_HOME_HOLDS_REFERENCE: i64 = 1 << {reference_bit};",
        f"pub const ENTRY_CUSTODY_ADOPTS: u64 = {adopts};",
        "",
        render_rust_spliced_home_key_space(data),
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
        *(
            f"    FrameHomeKind::{variant(kind)}.code() as u64,"
            for kind in sorted(kinds)
        ),
        "    FRAME_HOME_HOLDS_REFERENCE as u64,",
        "    ENTRY_CUSTODY_ADOPTS,",
        "    FrameBindingHome::RETIRED_MALFORMED.kind as u64,",
        *(
            f"    SplicedHomeKeySpace::{variant(name)}.code() as u64,"
            for name in sorted(layout["spliced_home_key_spaces"])
        ),
        "]);",
    ]
    return "\n".join(lines) + "\n"


def _render_task_layout(layout: dict) -> list[str]:
    tasks = layout["task_kinds"]
    words = layout["asyncgen_words"]
    owned = layout["asyncgen_owned"]
    awaitable = layout["asyncgen_awaitable_words"]
    ops = layout["asyncgen_ops"]
    resume_states = layout["asyncgen_resume_states"]
    if (
        tasks != ["future", "generator", "coroutine"]
        or set(words) != {"generator", "running", "pending", "firstiter", "finalizer"}
        or len(words) != len(set(words))
        or len(owned) != len(set(owned))
        or set(owned) != set(words) - {"firstiter"}
        or set(awaitable) != {"generator", "op", "arg"}
        or len(awaitable) != len(set(awaitable))
        or ops != ["anext", "asend", "athrow", "aclose"]
        or resume_states != ["unstarted", "resuming"]
    ):
        raise WasmAbiManifestError("invalid task or asynchronous generator layout")
    return [
        "/// The typed task kind named by the constructor's raw ABI word.",
        "#[repr(u64)]",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "pub enum TaskRuntimeKind {",
        *(f"    {variant(name)} = {value}," for value, name in enumerate(tasks)),
        "}",
        "impl TaskRuntimeKind {",
        "    pub const fn bits(self) -> u64 { self as u64 }",
        "    pub const fn decode(bits: u64) -> Option<Self> {",
        "        match bits {",
        *(
            f"            {value} => Some(Self::{variant(name)}),"
            for value, name in enumerate(tasks)
        ),
        "            _ => None,",
        "        }",
        "    }",
        "}",
        *(
            f"pub const TASK_KIND_{name.upper()}: u64 = TaskRuntimeKind::{variant(name)}.bits();"
            for name in tasks
        ),
        "#[repr(C)]",
        "pub struct AsyncGeneratorPayload {",
        *(f"    pub {field}: u64," for field in words),
        "}",
        "",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "pub enum AsyncGeneratorSlot {",
        *(f"    {variant(field)}," for field in words),
        "}",
        "",
        "impl AsyncGeneratorSlot {",
        f"    pub const OWNED: [Self; {len(owned)}] = [",
        *(f"        Self::{variant(field)}," for field in owned),
        "    ];",
        "",
        "    #[inline]",
        "    pub const fn byte_offset(self) -> usize {",
        "        match self {",
        *(
            f"            Self::{variant(field)} => ::core::mem::offset_of!(AsyncGeneratorPayload, {field}),"
            for field in words
        ),
        "        }",
        "    }",
        "",
        "    /// # Safety",
        "    /// The pointer must address an admitted async generator payload.",
        "    #[inline]",
        "    pub unsafe fn at_payload(self, payload: *mut u8) -> *mut u64 {",
        "        unsafe { payload.add(self.byte_offset()).cast() }",
        "    }",
        "}",
        "",
        "/// The operation task holds boxed words for ordinary task tracing.",
        "#[repr(C)]",
        "pub struct AsyncGeneratorAwaitable {",
        *(f"    pub {field}: u64," for field in awaitable),
        "}",
        "",
        "impl AsyncGeneratorAwaitable {",
        "    pub const ARG_OFFSET: usize = ::core::mem::offset_of!(Self, arg);",
        "}",
        "",
        "#[repr(i64)]",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "pub enum AsyncGeneratorOperation {",
        *(f"    {variant(name)} = {index}," for index, name in enumerate(ops)),
        "}",
        "",
        "impl AsyncGeneratorOperation {",
        "    pub const fn is_asend(self) -> bool {",
        "        matches!(self, Self::Anext | Self::Asend)",
        "    }",
        "}",
        "",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "pub struct AsyncGeneratorOpWord {",
        "    pub operation: AsyncGeneratorOperation,",
        "    pub primed_throw: bool,",
        "}",
        "",
        "impl AsyncGeneratorOpWord {",
        f"    const THROWN: i64 = 1 << {(len(ops) - 1).bit_length()};",
        "",
        "    pub const fn new(operation: AsyncGeneratorOperation) -> Self {",
        "        Self { operation, primed_throw: false }",
        "    }",
        "",
        "    pub const fn mark_thrown(self) -> Self {",
        "        Self { primed_throw: true, ..self }",
        "    }",
        "",
        "    pub const fn encode(self) -> i64 {",
        "        self.operation as i64 | if self.primed_throw { Self::THROWN } else { 0 }",
        "    }",
        "",
        "    pub const fn decode(word: i64) -> Option<Self> {",
        "        let operation = match word & !Self::THROWN {",
        *(
            f"            {index} => AsyncGeneratorOperation::{variant(name)},"
            for index, name in enumerate(ops)
        ),
        "            _ => return None,",
        "        };",
        "        Some(Self { operation, primed_throw: word & Self::THROWN != 0 })",
        "    }",
        "}",
        "",
        "#[repr(i64)]",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "pub enum AsyncGeneratorResumeState {",
        *(
            f"    {variant(name)} = {index},"
            for index, name in enumerate(resume_states)
        ),
        "}",
        "",
        "pub const TASK_LAYOUT_ABI: u64 = crate::fingerprint_words([",
        *(f"    TASK_KIND_{name.upper()}," for name in tasks),
        "    ::core::mem::size_of::<AsyncGeneratorPayload>() as u64,",
        *(
            f"    AsyncGeneratorSlot::{variant(field)}.byte_offset() as u64,"
            for field in sorted(words)
        ),
        "    (::core::mem::size_of::<AsyncGeneratorAwaitable>() / ::core::mem::size_of::<u64>()) as u64,",
        *(
            f"    (::core::mem::offset_of!(AsyncGeneratorAwaitable, {field}) / ::core::mem::size_of::<u64>()) as u64,"
            for field in sorted(awaitable)
        ),
        *(f"    AsyncGeneratorOperation::{variant(name)} as u64," for name in ops),
        "    AsyncGeneratorOpWord::THROWN as u64,",
        "]);",
    ]


def render_python_generator_control(data: dict) -> str:
    layout = data["activation_layout"]
    width = data["sequence_storage"]["word_bytes"]
    words = layout["generator_words"]
    return "\n".join(
        [
            "",
            "# Owned generator control slots used during frontend lowering.",
            *(
                f"GEN_{field.upper()}_OFFSET = {words.index(field) * width}"
                for field in ("send", "throw", "yield_from")
            ),
            f"GEN_CONTROL_SIZE = {len(words) * width}",
            f"GEN_RESUME_RETURNED = {layout['generator_resume_returned']:_}",
            "",
        ]
    )


def _render_aux_sidecar(data: dict) -> list[str]:
    layout = data["activation_layout"]
    words = layout["sidecar_words"]
    tail = [(field["name"], field["storage"]) for field in layout["sidecar_tail"]]
    storage = {
        "target_extent": "usize",
        "target_pointer": "::core::sync::atomic::AtomicPtr<u8>",
        "boxed_word": "$word",
        "frame_record": "[$word; $crate::FRAME_RECORD_HEADER_WORDS]",
        "aux_word": "$word",
    }
    if (
        len(tail) != len(storage)
        or {kind for _, kind in tail} != storage.keys()
        or {name for name, _ in tail}
        != {
            "extent",
            "raised_exception",
            "frame_function",
            "frame_record",
            "class_edge",
        }
        or tail[-2:] != [("frame_record", "frame_record"), ("class_edge", "aux_word")]
    ):
        raise WasmAbiManifestError("invalid auxiliary sidecar tail")
    word_bytes = data["sequence_storage"]["word_bytes"]
    prefix_bytes = len(words) * word_bytes
    record_bytes = len(data["frame_record"]["header"]) * word_bytes
    alignment = data["object_header"]["alignment"]

    def for_target(pointer_bytes: int) -> dict[str, int]:
        position = prefix_bytes
        offsets = {}
        geometry = {
            "target_extent": (pointer_bytes, pointer_bytes),
            "target_pointer": (pointer_bytes, pointer_bytes),
            "boxed_word": (word_bytes, word_bytes),
            "frame_record": (record_bytes, word_bytes),
            "aux_word": (word_bytes, word_bytes),
        }
        for name, kind in tail:
            width, field_alignment = geometry[kind]
            position = _align(position, field_alignment)
            offsets[name] = position
            position += width
        if position % alignment:
            raise WasmAbiManifestError("the class edge must end at the GC head")
        return {"bytes": position, **offsets}

    layouts = [
        (pointer_bytes * 8, for_target(pointer_bytes)) for pointer_bytes in (4, 8)
    ]
    return [
        "/// A compiled poll record ends at the sidecar's class edge, the word",
        "/// immediately before the GC head of its task (the inline aux word's address).",
        "pub const STATEFUL_FRAME_BASE_FROM_TASK_PAYLOAD: i32 = inline_aux_payload_offset(true);",
        "",
        "/// Physical geometry of a task's auxiliary record for the compiled target.",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "pub struct AuxSidecarLayout {",
        "    pub bytes: usize,",
        *(f"    pub {name}: usize," for name, _ in tail),
        "}",
        "",
        "impl AuxSidecarLayout {",
        "    /// The coallocated sidecar and optional GC head precede the fixed header.",
        "    pub const fn object_prefix_bytes(self, has_gc_head: bool) -> usize {",
        "        self.bytes + if has_gc_head { GC_HEAD_BYTES } else { 0 }",
        "    }",
        "",
        "    const fn fingerprint(self) -> u64 {",
        "        crate::fingerprint_words([",
        "            self.bytes as u64,",
        "            self.object_prefix_bytes(true) as u64,",
        *(f"            self.{name} as u64," for name, _ in tail),
        "        ])",
        "    }",
        "}",
        "",
        "pub const fn aux_sidecar_layout(width: crate::PointerWidth) -> AuxSidecarLayout {",
        "    match width {",
        *(
            row
            for bits, facts in layouts
            for row in (
                f"        crate::PointerWidth::Bits{bits} => AuxSidecarLayout {{",
                *(f"            {name}: {offset}," for name, offset in facts.items()),
                "        },",
            )
        ),
        '        crate::PointerWidth::Unknown => panic!("auxiliary sidecar requires a target pointer width"),',
        "    }",
        "}",
        "",
        "/// Declare the auxiliary record with runtime-owned atomic storage.",
        "#[macro_export]",
        "macro_rules! define_aux_sidecar {",
        "    ($word:ty $(,)?) => {",
        "        #[repr(C)]",
        "        pub(crate) struct MoltAuxSidecar {",
        *(
            f"            {'pub(crate) ' if field in {'poll_fn', 'state', 'shape'} else ''}{field}: $word,"
            for field in words
        ),
        *(
            f"            {'pub(crate) ' if name == 'class_edge' else ''}{name}: {storage[kind]},"
            for name, kind in tail
        ),
        "        }",
        "        const _: () = {",
        "            use ::core::mem::{align_of, offset_of, size_of};",
        "            let layout = $crate::aux_sidecar_layout($crate::HOST_PLATFORM.pointer_width);",
        "            assert!(size_of::<$word>() == $crate::SEQUENCE_STORAGE_WORD_BYTES);",
        "            assert!(align_of::<MoltAuxSidecar>() <= $crate::HEADER_ALLOC_ALIGN_BYTES);",
        "            assert!(size_of::<MoltAuxSidecar>() == layout.bytes);",
        "            assert!(offset_of!(MoltAuxSidecar, frame_record)",
        "                + $crate::FRAME_RECORD_HEADER_BYTES as usize",
        "                == offset_of!(MoltAuxSidecar, class_edge));",
        "            assert!(offset_of!(MoltAuxSidecar, class_edge) + size_of::<$word>() == layout.bytes);",
        "            assert!(layout.bytes as i32 - offset_of!(MoltAuxSidecar, class_edge) as i32",
        "                == $crate::INLINE_AUX_WORD_BYTES as i32);",
        *(
            f"            assert!(offset_of!(MoltAuxSidecar, {name}) == layout.{name});"
            for name, _ in tail
        ),
        "        };",
        "    };",
        "}",
        "",
    ]


def render_rust_activation_layout(data: dict) -> str:
    layout = data["activation_layout"]
    sidecar = layout["sidecar_words"]
    generator = layout["generator_words"]
    edges = layout["generator_edges"]
    returned = layout["generator_resume_returned"]
    states = layout["generator_states"]
    phase_bit = layout["frame_locals_prestart_bit"]
    initial_phase = layout["frame_locals_initial_phase"]
    if (
        len(sidecar) != len(set(sidecar))
        or set(sidecar)
        != {
            "poll_fn",
            "state",
            "shape",
            "frame_globals",
            "frame_builtins",
            "frame_code",
            "frame_awaited",
            "frame_locals_phase",
            "frame_bindings",
            "frame_exceptions",
        }
        or len(generator) != len(set(generator))
        or set(generator)
        != {"send", "throw", "state", "name", "yield_from", "qualname"}
        or edges != [field for field in generator if field != "state"]
        or returned != -(1 << 63)
        or states != ["created", "suspended", "executing", "completed", "cleared"]
        or not 0 < phase_bit < 64
        or not 0 < initial_phase < (1 << phase_bit)
    ):
        raise WasmAbiManifestError("invalid suspended frame or generator layout")
    lines = [
        "/// The raw control prefix before the compiled generator's payload slots.",
        "#[repr(C)]",
        "struct GeneratorControl {",
        *(
            f"    {field}: "
            + ("::core::sync::atomic::AtomicU64," if field == "state" else "u64,")
            for field in generator
        ),
        "}",
        "pub const GENERATOR_CONTROL_BYTES: i32 = ::core::mem::size_of::<GeneratorControl>() as i32;",
        *(
            f"{'pub ' if field in {'send', 'throw', 'state'} else ''}"
            f"const GEN_{field.upper()}_OFFSET: usize = ::core::mem::offset_of!(GeneratorControl, {field});"
            for field in generator
        ),
        f"const _: () = assert!(GENERATOR_CONTROL_BYTES as usize == {len(generator)} * ::core::mem::size_of::<u64>());",
        "",
        "/// Only initialized boxed reference fields in the generator control prefix.",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "pub enum GeneratorEdgeSlot {",
        *(f"    {variant(field)}," for field in edges),
        "}",
        "",
        "impl GeneratorEdgeSlot {",
        f"    pub const ALL: [Self; {len(edges)}] = [",
        *(f"        Self::{variant(field)}," for field in edges),
        "    ];",
        "",
        "    #[inline]",
        "    pub const fn byte_offset(self) -> usize {",
        "        match self {",
        *(
            f"            Self::{variant(field)} => GEN_{field.upper()}_OFFSET,"
            for field in edges
        ),
        "        }",
        "    }",
        "",
        "    /// # Safety",
        "    /// The pointer must address a live generator control prefix.",
        "    #[inline]",
        "    pub unsafe fn at_payload(self, payload: *mut u8) -> *mut u64 {",
        "        unsafe { payload.add(self.byte_offset()).cast() }",
        "    }",
        "}",
        "",
        "/// The two generator fields accessible by Python attribute name.",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "pub enum GeneratorNameSlot {",
        "    Name,",
        "    Qualname,",
        "}",
        "",
        "impl GeneratorNameSlot {",
        "    pub const fn from_name(name: crate::NameId) -> Option<Self> {",
        "        match name {",
        "            crate::NameId::DunderName => Some(Self::Name),",
        "            crate::NameId::DunderQualname => Some(Self::Qualname),",
        "            _ => None,",
        "        }",
        "    }",
        "",
        "    pub const fn name(self) -> crate::NameId {",
        "        match self {",
        "            Self::Name => crate::NameId::DunderName,",
        "            Self::Qualname => crate::NameId::DunderQualname,",
        "        }",
        "    }",
        "",
        "    pub const fn edge(self) -> GeneratorEdgeSlot {",
        "        match self {",
        "            Self::Name => GeneratorEdgeSlot::Name,",
        "            Self::Qualname => GeneratorEdgeSlot::Qualname,",
        "        }",
        "    }",
        "}",
        "",
        "/// # Safety",
        "/// The pointer must address a generator control prefix.",
        "#[inline]",
        "pub unsafe fn generator_state_ptr(payload: *mut u8) -> *mut ::core::sync::atomic::AtomicU64 {",
        "    unsafe { &raw mut (*payload.cast::<GeneratorControl>()).state }",
        "}",
        "",
        "/// The resume label that reports a body return, outside both backend label domains.",
        f"pub const GENERATOR_RESUME_RETURNED: i64 = {returned:_};",
        "",
        "/// A stateful activation's ordered lifecycle. Completed and cleared are terminal.",
        "#[repr(u64)]",
        "#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]",
        "pub enum FrameState {",
        *(f"    {variant(name)} = {index}," for index, name in enumerate(states)),
        "}",
        "impl FrameState {",
        "    pub const fn decode(word: u64) -> Option<Self> {",
        "        match word {",
        *(
            f"            {index} => Some(Self::{variant(name)}),"
            for index, name in enumerate(states)
        ),
        "            _ => None,",
        "        }",
        "    }",
        "    pub const fn is_terminal(self) -> bool {",
        "        self as u64 >= Self::Completed as u64",
        "    }",
        "}",
        "",
        "/// An aligned offset into an admitted stateful payload, including its end.",
        "#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]",
        "#[repr(transparent)]",
        "pub struct StatefulBindingOffset(usize);",
        "impl StatefulBindingOffset {",
        "    pub const fn from_bytes(bytes: usize) -> Option<Self> {",
        "        if bytes.is_multiple_of(SEQUENCE_STORAGE_WORD_BYTES)",
        "            && bytes.checked_add(SEQUENCE_STORAGE_WORD_BYTES).is_some() {",
        "            Some(Self(bytes))",
        "        } else { None }",
        "    }",
        "    pub const fn bytes(self) -> usize { self.0 }",
        "    pub const fn end(self) -> usize { self.0 + SEQUENCE_STORAGE_WORD_BYTES }",
        "}",
        "",
        "/// Publication state of the body prefix and its cell bindings.",
        "#[derive(Clone, Copy, Debug, PartialEq, Eq)]",
        "#[repr(transparent)]",
        "pub struct FrameLocalsState(u64);",
        "impl FrameLocalsState {",
        f"    const PRESTART: u64 = 1 << {phase_bit};",
        f"    pub const INITIALIZED: Self = Self({initial_phase});",
        "    pub const CREATED: Self = Self(0);",
        "    pub const PROXY_INITIALIZED: Self = Self(Self::PRESTART | Self::INITIALIZED.0);",
        "    pub const fn from_word(word: u64) -> Option<Self> {",
        "        if word == Self::CREATED.0 || (word >= Self::INITIALIZED.0 && word < Self::PRESTART)",
        "            || word == Self::PROXY_INITIALIZED.0 { Some(Self(word)) } else { None }",
        "    }",
        "    pub const fn word(self) -> u64 { self.0 }",
        "    pub const fn has_published(self, ordinal: usize) -> bool {",
        "        let phase = (self.0 & !Self::PRESTART).saturating_sub(Self::INITIALIZED.0);",
        "        phase > ordinal as u64",
        "    }",
        "    pub const fn publish_cell(self, ordinal: usize) -> Option<Self> {",
        "        if self.0 < Self::INITIALIZED.0 || self.0 >= Self::PRESTART - 1",
        "            || self.0 - Self::INITIALIZED.0 != ordinal as u64 { return None; }",
        "        Some(Self(self.0 + 1))",
        "    }",
        "}",
        "",
        *_render_aux_sidecar(data),
        "pub const ACTIVATION_LAYOUT_ABI: u64 = crate::fingerprint_words([",
        "    GENERATOR_CONTROL_BYTES as u64,",
        *(f"    GEN_{field.upper()}_OFFSET as u64," for field in generator),
        *(f"    GEN_{field.upper()}_OFFSET as u64," for field in edges),
        *(f"    FrameState::{variant(name)} as u64," for name in states),
        "    GENERATOR_RESUME_RETURNED as u64,",
        "    FrameLocalsState::PRESTART,",
        "    FrameLocalsState::INITIALIZED.word(),",
        "    SEQUENCE_STORAGE_WORD_BYTES as u64,",
        "    STATEFUL_FRAME_BASE_FROM_TASK_PAYLOAD as u64,",
        "    aux_sidecar_layout(crate::PointerWidth::Bits32).fingerprint(),",
        "    aux_sidecar_layout(crate::PointerWidth::Bits64).fingerprint(),",
        "    ASYNC_IO_PAYLOAD_ABI,",
        "    IO_WAIT_PAYLOAD_ABI,",
        "    IO_READINESS_ABI,",
        "    FIXED_ACTIVATION_PAYLOAD_ABI,",
        "]);",
        "",
        *_render_task_layout(layout),
        *_render_async_io_payloads(layout["async_io_payloads"]),
        *_render_io_wait_payload(layout["io_wait"]),
        *_render_io_readiness(layout["io_readiness"]),
        *_render_fixed_activation_payloads(
            layout["fixed_payloads"], layout["fixed_payload_states"]
        ),
    ]
    return "\n".join(lines) + "\n"


def _render_async_io_payloads(layout: dict) -> list[str]:
    lines = [
        "#[repr(transparent)]",
        "#[derive(Clone, Copy)]",
        "pub struct AsyncIoWaitSlot(usize);",
        "",
        "impl AsyncIoWaitSlot {",
        "    pub const fn byte_offset(self) -> usize { self.0 }",
        "",
        "    /// # Safety",
        "    /// The caller holds the admitted async I/O payload that declares this waiter.",
        "    #[inline]",
        "    pub unsafe fn address(self, payload: *mut u8) -> *mut u64 {",
        "        unsafe { payload.add(self.0).cast() }",
        "    }",
        "}",
        "",
    ]
    facts = []
    for name, fields in sorted(layout.items()):
        if (
            not re.fullmatch(r"Async[A-Za-z]+Payload", name)
            or not fields
            or fields[-1] != "wait"
            or len(fields) != len(set(fields))
            or any(not re.fullmatch(r"[a-z][a-z_]*", field) for field in fields)
        ):
            raise WasmAbiManifestError(f"invalid async I/O payload: {name}")
        lines.extend(
            [
                "#[repr(C)]",
                f"pub struct {name} {{",
                *(f"    pub {field}: u64," for field in fields),
                "}",
                "",
                f"impl {name} {{",
                "    pub const BYTES: usize = ::core::mem::size_of::<Self>();",
                "    pub const WAIT: AsyncIoWaitSlot = AsyncIoWaitSlot(::core::mem::offset_of!(Self, wait));",
                *(
                    [
                        "    pub const TOTAL_OFFSET: usize = ::core::mem::offset_of!(Self, total);"
                    ]
                    if "total" in fields
                    else []
                ),
                "",
                "    #[inline]",
                f"    pub fn take_owned(&mut self, absent: u64) -> [u64; {len(fields)}] {{",
                "        [",
                *(
                    f"            ::core::mem::replace(&mut self.{field}, absent),"
                    for field in fields
                ),
                "        ]",
                "    }",
                "}",
                f"const _: () = assert!({name}::BYTES == {len(fields)} * SEQUENCE_STORAGE_WORD_BYTES);",
                "",
            ]
        )
        facts.append(f"{name}::BYTES")
        facts.extend(
            f"::core::mem::offset_of!({name}, {field})" for field in sorted(fields)
        )
    lines.extend(
        [
            "const ASYNC_IO_PAYLOAD_ABI: u64 = crate::fingerprint_words([",
            *(f"    {fact} as u64," for fact in facts),
            "]);",
            "",
        ]
    )
    return lines


def _render_io_wait_payload(layout: dict) -> list[str]:
    prefix = layout["prefix"]
    tail = layout["tail"]
    states = layout["states"]
    if (
        prefix != ["target", "events"]
        or tail != ["timeout_or_deadline"]
        or states
        != [
            "initial",
            "registered",
        ]
    ):
        raise WasmAbiManifestError("invalid shared readiness wait payload")
    return [
        "#[repr(C)]",
        "pub struct IoWaitPrefix {",
        *(f"    pub {field}: u64," for field in prefix),
        "}",
        "",
        "impl IoWaitPrefix {",
        "    pub const BYTES: usize = ::core::mem::size_of::<Self>();",
        "    pub const FIRST_PYTHON_WORD: usize =",
        "        ::core::mem::offset_of!(Self, events) / SEQUENCE_STORAGE_WORD_BYTES;",
        "",
        "    /// # Safety",
        "    /// The caller holds a readiness future's admitted payload.",
        "    #[inline]",
        "    pub unsafe fn target_slot(payload: *mut u8, bytes: usize) -> Option<*mut u64> {",
        "        if bytes < Self::FIRST_PYTHON_WORD * SEQUENCE_STORAGE_WORD_BYTES {",
        "            return None;",
        "        }",
        "        Some(unsafe { &raw mut (*payload.cast::<Self>()).target })",
        "    }",
        "}",
        "",
        "#[repr(C)]",
        "pub struct IoWaitPayload {",
        "    pub prefix: IoWaitPrefix,",
        *(f"    pub {field}: u64," for field in tail),
        "}",
        "",
        "impl IoWaitPayload {",
        "    pub const BYTES: usize = ::core::mem::size_of::<Self>();",
        "    pub const TIMEOUT_OFFSET: usize = ::core::mem::offset_of!(Self, timeout_or_deadline);",
        "",
        "    /// # Safety",
        "    /// The caller holds a readiness future's admitted payload.",
        "    #[inline]",
        "    pub unsafe fn timeout_bits(payload: *mut u8, bytes: usize) -> Option<u64> {",
        "        if bytes < Self::BYTES { return None; }",
        "        Some(unsafe { (*payload.cast::<Self>()).timeout_or_deadline })",
        "    }",
        "}",
        "",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "#[repr(i64)]",
        "pub enum IoWaitPhase {",
        *(f"    {variant(state)} = {index}," for index, state in enumerate(states)),
        "}",
        "",
        "const IO_WAIT_PAYLOAD_ABI: u64 = crate::fingerprint_words([",
        "    IoWaitPrefix::BYTES as u64,",
        "    IoWaitPayload::BYTES as u64,",
        "    IoWaitPayload::TIMEOUT_OFFSET as u64,",
        *(
            f"    ::core::mem::offset_of!(IoWaitPrefix, {field}) as u64,"
            for field in sorted(prefix)
        ),
        *(f"    IoWaitPhase::{variant(state)} as u64," for state in states),
        "]);",
        "",
    ]


def _render_io_readiness(layout: dict) -> list[str]:
    events = layout["events"]
    if len(events) != 3 or set(events) != {"read", "write", "error"}:
        raise WasmAbiManifestError("invalid readiness event bits")
    return [
        "/// Socket readiness bits shared with the Wasm host.",
        "#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]",
        "#[repr(transparent)]",
        "pub struct IoEvents(u32);",
        "",
        "impl IoEvents {",
        "    pub const NONE: Self = Self(0);",
        *(
            f"    pub const {event.upper()}: Self = Self(1 << {bit});"
            for bit, event in enumerate(events)
        ),
        "    pub const ALL: Self = Self::READ.union(Self::WRITE).union(Self::ERROR);",
        "",
        "    /// Retain extension bits supplied by a transport.",
        "    pub const fn from_bits(bits: u32) -> Self { Self(bits) }",
        "    pub const fn bits(self) -> u32 { self.0 }",
        "    pub const fn is_empty(self) -> bool { self.0 == 0 }",
        "    pub const fn intersects(self, other: Self) -> bool { self.0 & other.0 != 0 }",
        "    pub const fn union(self, other: Self) -> Self { Self(self.0 | other.0) }",
        "}",
        "",
        "impl ::core::ops::BitOr for IoEvents {",
        "    type Output = Self;",
        "    fn bitor(self, other: Self) -> Self { self.union(other) }",
        "}",
        "",
        "impl ::core::ops::BitOrAssign for IoEvents {",
        "    fn bitor_assign(&mut self, other: Self) { *self = self.union(other); }",
        "}",
        "",
        "impl ::core::fmt::Display for IoEvents {",
        "    fn fmt(&self, out: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {",
        "        self.0.fmt(out)",
        "    }",
        "}",
        "",
        "const IO_READINESS_ABI: u64 = crate::fingerprint_words([",
        *(f"    IoEvents::{event.upper()}.bits() as u64," for event in sorted(events)),
        "]);",
        "",
    ]


def _render_fixed_activation_payloads(records: dict, states: dict) -> list[str]:
    lines = [
        "/// A field tied to its admitted fixed activation payload.",
        "pub struct ActivationPayloadField<P>(usize, ::core::marker::PhantomData<fn() -> P>);",
        "",
        "impl<P> ActivationPayloadField<P> {",
        "    pub const fn byte_offset(&self) -> usize { self.0 }",
        "    pub const fn fits(&self, extent: usize) -> bool {",
        "        self.0 + SEQUENCE_STORAGE_WORD_BYTES <= extent",
        "    }",
        "",
        "    /// # Safety",
        "    /// The caller holds a live, aligned, admitted record.",
        "    #[inline]",
        "    pub unsafe fn address(&self, payload: *mut P) -> *mut u64 {",
        "        unsafe { payload.cast::<u8>().add(self.0).cast() }",
        "    }",
        "}",
        "",
    ]
    facts = []
    for name, fields in sorted(records.items()):
        if (
            not re.fullmatch(r"[A-Z][A-Za-z]+Payload", name)
            or not fields
            or len(fields) != len(set(fields))
            or any(not re.fullmatch(r"[a-z][a-z_]*", field) for field in fields)
        ):
            raise WasmAbiManifestError(f"invalid fixed activation payload: {name}")
        extent = (
            "SEQUENCE_STORAGE_WORD_BYTES"
            if len(fields) == 1
            else f"{len(fields)} * SEQUENCE_STORAGE_WORD_BYTES"
        )
        lines.extend(
            [
                "#[repr(C)]",
                f"pub struct {name} {{",
                *(f"    pub {field}: u64," for field in fields),
                "}",
                "",
                f"impl {name} {{",
                "    pub const BYTES: usize = ::core::mem::size_of::<Self>();",
                "    pub const WORDS: usize = Self::BYTES / SEQUENCE_STORAGE_WORD_BYTES;",
                *(
                    f"    pub const {field.upper()}: ActivationPayloadField<Self> = "
                    f"ActivationPayloadField(::core::mem::offset_of!(Self, {field}), ::core::marker::PhantomData);"
                    for field in fields
                ),
                "",
                "    pub const FIELDS: [ActivationPayloadField<Self>; Self::WORDS] = [",
                *(f"        Self::{field.upper()}," for field in fields),
                "    ];",
                "",
                "    #[inline]",
                "    pub const fn initialized(word: u64) -> Self {",
                "        Self {",
                *(f"            {field}: word," for field in fields),
                "        }",
                "    }",
                "}",
                f"const _: () = assert!({name}::BYTES == {extent});",
                "",
            ]
        )
        facts.append(f"{name}::BYTES")
        facts.extend(
            f"{name}::{field.upper()}.byte_offset()" for field in sorted(fields)
        )
    for name, variants in sorted(states.items()):
        if (
            not re.fullmatch(r"[A-Z][A-Za-z]+", name)
            or not variants
            or len(variants) != len(set(variants))
            or any(not re.fullmatch(r"[a-z]+", variant) for variant in variants)
        ):
            raise WasmAbiManifestError(f"invalid fixed activation state: {name}")
        lines.extend(
            [
                "#[repr(i64)]",
                "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
                f"pub enum {name} {{",
                *(
                    f"    {variant.capitalize()} = {slot},"
                    for slot, variant in enumerate(variants)
                ),
                "}",
                "",
                f"impl {name} {{",
                "    pub const fn word(self) -> i64 { self as i64 }",
                "    pub const fn decode(word: i64) -> Option<Self> {",
                "        match word {",
                *(
                    f"            {slot} => Some(Self::{variant.capitalize()}),"
                    for slot, variant in enumerate(variants)
                ),
                "            _ => None,",
                "        }",
                "    }",
                "}",
                "",
            ]
        )
        facts.extend(
            f"{name}::{variant.capitalize()}.word()" for variant in sorted(variants)
        )
    lines.extend(
        [
            "const FIXED_ACTIVATION_PAYLOAD_ABI: u64 = crate::fingerprint_words([",
            *(f"    {fact} as u64," for fact in facts),
            "]);",
            "",
        ]
    )
    return lines


def _render_word_slots(type_name: str, fields: list[str]) -> list[str]:
    if (
        not fields
        or len(fields) != len(set(fields))
        or any(not re.fullmatch(r"[a-z][a-z0-9_]*", field) for field in fields)
    ):
        raise WasmAbiManifestError(f"invalid {type_name} word layout")
    return [
        "#[repr(usize)]",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        f"pub enum {type_name} {{",
        *(f"    {variant(field)} = {index}," for index, field in enumerate(fields)),
        "}",
        f"impl {type_name} {{",
        "    pub const fn index(self) -> usize {",
        "        self as usize",
        "    }",
        "    pub const fn byte_offset(self) -> i32 {",
        "        (self.index() * ::core::mem::size_of::<u64>()) as i32",
        "    }",
        "    /// # Safety",
        "    /// The caller holds an admitted payload of this slot's layout.",
        "    #[inline]",
        "    pub unsafe fn address(self, payload: *mut u8) -> *mut u64 {",
        "        unsafe { payload.cast::<u64>().add(self.index()) }",
        "    }",
        "}",
    ]


def render_rust_function_payload(data: dict) -> str:
    layout = data["function_payload"]
    prefix = layout["prefix"]
    metadata = layout["metadata"]
    projections = layout["metadata_projections"]
    retire = layout["retire_prefix"]
    if (
        len(retire) != len(set(retire))
        or not set(retire) <= set(prefix)
        or len(metadata) != len(set(metadata))
        or len(projections) != len(set(projections))
        or not all(re.fullmatch(r"[a-z][a-z0-9_]*", field) for field in projections)
        or set(projections) & set(metadata)
        or any(not re.fullmatch(r"[a-z][a-z0-9_]*", field) for field in metadata)
    ):
        raise WasmAbiManifestError("invalid function payload custody")
    lines = [
        "/// Fixed words of the function object before its typed callable metadata.",
        *_render_word_slots("FunctionPayloadSlot", prefix),
        f"pub const FUNCTION_PAYLOAD_PREFIX_WORDS: usize = {len(prefix)};",
        f"pub const FUNCTION_PAYLOAD_WORDS: usize = FUNCTION_PAYLOAD_PREFIX_WORDS + {len(metadata)};",
        "pub const FUNCTION_PAYLOAD_BYTES: usize = FUNCTION_PAYLOAD_WORDS * SEQUENCE_STORAGE_WORD_BYTES;",
        f"pub const FUNCTION_RETIRE_PREFIX_SLOTS: [FunctionPayloadSlot; {len(retire)}] = [",
        *(f"    FunctionPayloadSlot::{variant(field)}," for field in retire),
        "];",
        "",
        "/// Declare the owned metadata slots and their native operation tags.",
        "#[macro_export]",
        "macro_rules! define_function_metadata_fields {",
        "    () => {",
        "        #[repr(u32)]",
        "        #[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "        pub(crate) enum FunctionMetadataField {",
        *(
            f"            {variant(field)} = {index},"
            for index, field in enumerate(metadata)
        ),
        "        }",
        "        impl FunctionMetadataField {",
        f"            pub(crate) const ALL: [Self; {len(metadata)}] = [",
        *(f"                Self::{variant(field)}," for field in metadata),
        "            ];",
        "",
        "            pub(crate) fn from_operation(operation: u32) -> Option<Self> {",
        "                Self::ALL.get(operation as usize).copied()",
        "            }",
        "            pub(crate) const fn byte_offset(self) -> usize {",
        "                ($crate::FUNCTION_PAYLOAD_PREFIX_WORDS + self as usize)",
        "                    * $crate::SEQUENCE_STORAGE_WORD_BYTES",
        "            }",
        "        }",
        "",
        "        /// Owned metadata and projections of already owned function fields.",
        "        #[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "        pub(crate) enum CallableMetadata {",
        "            Stored(FunctionMetadataField),",
        *(f"            {variant(field)}," for field in projections),
        "        }",
        "",
        "        impl CallableMetadata {",
        f"            pub(crate) const PROJECTIONS: [Self; {len(projections)}] = [",
        *(f"                Self::{variant(field)}," for field in projections),
        "            ];",
        "",
        "            pub(crate) const fn operation(self) -> u32 {",
        "                match self {",
        "                    Self::Stored(field) => field as u32,",
        *(
            f"                    Self::{variant(field)} => {tag},"
            for tag, field in enumerate(projections, len(metadata))
        ),
        "                }",
        "            }",
        "",
        "            pub(crate) fn from_operation(operation: u32) -> Option<Self> {",
        "                match operation {",
        *(
            f"                    {tag} => Some(Self::{variant(field)}),"
            for tag, field in enumerate(projections, len(metadata))
        ),
        "                    _ => FunctionMetadataField::from_operation(operation).map(Self::Stored),",
        "                }",
        "            }",
        "        }",
        "    };",
        "}",
        "",
        "pub const FUNCTION_PAYLOAD_ABI: u64 = crate::fingerprint_words([",
        "    FUNCTION_PAYLOAD_PREFIX_WORDS as u64,",
        *(
            f"    FunctionPayloadSlot::{variant(field)}.byte_offset() as u64,"
            for field in sorted(prefix)
        ),
        *(
            f"    FUNCTION_RETIRE_PREFIX_SLOTS[{index}].index() as u64,"
            for index in range(len(retire))
        ),
        *(f"    {metadata.index(field)}," for field in sorted(metadata)),
        *(
            f"    {len(metadata) + projections.index(field)},"
            for field in sorted(projections)
        ),
        "]);",
    ]
    return "\n".join(lines) + "\n"


def _render_code_word_kinds(data: dict) -> list[str]:
    scope = data["code_payload"]["scope_kinds"]
    call = data["function_payload"]["call_abi_kinds"]
    adopts = data["function_payload"]["adopting_custody_bit"]
    execution = data["compiled_declaration"]["execution_kinds"]
    if (
        set(scope) != {"function", "module", "class_body", "type_parameters"}
        or len(scope) != len(set(scope))
        or set(call) != {"positional", "lexical_closure_first", "opaque_context_first"}
        or len(call) != len(set(call))
        or not (len(call) - 1).bit_length() <= adopts < 64
    ):
        raise WasmAbiManifestError("invalid code scope or function call encoding")
    groups = (
        ("CodeScopeKind", [(variant(name), index) for index, name in enumerate(scope)]),
        (
            "FunctionCallAbi",
            [(variant(name), index) for index, name in enumerate(call)],
        ),
        ("CodeExecutionKind", [(row["rust"], row["value"]) for row in execution]),
    )
    execution_mask = 0
    for row in execution:
        execution_mask |= row["value"]
    lines = [
        f"pub const CALL_ABI_ADOPTING_BIT: u64 = 1 << {adopts};",
        f"pub const CODE_EXECUTION_KIND_MASK: u64 = {execution_mask};",
        "",
        "/// Define the closed runtime types of the code and function control words.",
        "#[macro_export]",
        "macro_rules! define_code_word_kinds {",
        "    () => {",
    ]
    for type_name, variants in groups:
        lines.extend(
            [
                "        #[derive(Clone, Copy, Debug, Eq, PartialEq)]",
                "        #[repr(u64)]",
                f"        pub(crate) enum {type_name} {{",
                *(f"            {name} = {value}," for name, value in variants),
                "        }",
                f"        impl {type_name} {{",
                "            pub(crate) const fn decode(word: u64) -> Option<Self> {",
                "                match word {",
                *(
                    f"                    {value} => Some(Self::{name}),"
                    for name, value in variants
                ),
                "                    _ => None,",
                "                }",
                "            }",
                "        }",
            ]
        )
    lines.extend(
        [
            "    };",
            "}",
            "",
            "pub const CODE_WORD_KINDS_ABI: u64 = crate::fingerprint_words([",
            "    CALL_ABI_ADOPTING_BIT,",
            "    CODE_EXECUTION_KIND_MASK,",
            *(
                f"    {value},"
                for _, variants in groups
                for _, value in sorted(variants)
            ),
            "]);",
        ]
    )
    return lines


def render_rust_code_payload(data: dict) -> str:
    layout = data["code_payload"]
    fields = layout["fields"]
    groups: tuple[tuple[str, list[str]], ...] = (
        ("OWNED", layout["owned"]),
        ("LEXICAL", layout["lexical"]),
        ("SIGNATURE", layout["signature"]),
    )
    if any(
        not slots or len(slots) != len(set(slots)) or not set(slots) <= set(fields)
        for _, slots in groups
    ):
        raise WasmAbiManifestError("invalid code payload slot groups")
    if any(not set(slots) <= set(layout["owned"]) for _, slots in groups[1:]):
        raise WasmAbiManifestError(
            "code signature and lexical fields must own their values"
        )
    lines = [
        "/// The code object's fixed-width payload slots.",
        *_render_word_slots("CodePayloadSlot", fields),
        f"pub const CODE_PAYLOAD_WORDS: usize = {len(fields)};",
        "pub const CODE_PAYLOAD_BYTES: usize = CODE_PAYLOAD_WORDS * SEQUENCE_STORAGE_WORD_BYTES;",
        "pub const CODE_FRAME_SLOT_UNPUBLISHED: u64 = 0;",
        "pub const CODE_FRAME_SLOT_BIAS: u64 = CODE_FRAME_SLOT_UNPUBLISHED + 1;",
        "pub const CODE_CALL_ABI_UNPUBLISHED: u64 = u64::MAX;",
        "pub const CODE_EXECUTION_KIND_UNPUBLISHED: u64 = u64::MAX;",
    ]
    for name, slots in groups:
        lines.extend(
            [
                f"pub const CODE_{name}_SLOTS: [CodePayloadSlot; {len(slots)}] = [",
                *(f"    CodePayloadSlot::{variant(field)}," for field in slots),
                "];",
            ]
        )
    lines.extend(
        [
            "pub const CODE_PAYLOAD_ABI: u64 = crate::fingerprint_words([",
            "    CODE_PAYLOAD_WORDS as u64,",
            *(
                f"    CodePayloadSlot::{variant(field)}.byte_offset() as u64,"
                for field in sorted(fields)
            ),
            *(
                f"    CODE_{name}_SLOTS[{index}].index() as u64,"
                for name, slots in groups
                for index in range(len(slots))
            ),
            "    CODE_FRAME_SLOT_UNPUBLISHED,",
            "    CODE_FRAME_SLOT_BIAS,",
            "    CODE_CALL_ABI_UNPUBLISHED,",
            "    CODE_EXECUTION_KIND_UNPUBLISHED,",
            "]);",
            "",
            *_render_code_word_kinds(data),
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
        or layout["dead"] != 0
        or layout["unique"] != 1
        or not layout["unique"] < layout["immortal"] < 1 << 32
    ):
        raise WasmAbiManifestError("invalid direct C-heap layout")
    return layout


def render_rust_c_heap_header(data: dict) -> str:
    layout = _c_heap_header(data)
    shift = layout["kind_tag_shift"]
    width = layout["kind_tag_width"]
    rust_types = {
        "u64": "u64",
        "count": "CHeapRefcount",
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
            "count": 4,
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
        f"const C_HEAP_KIND_TAG_MASK: u32 = 0x{((1 << width) - 1) << shift:08x};",
        f"const C_HEAP_OBJECT_KIND_TAG: u32 = 0x{layout['object_tag'] << shift:08x};",
        f"const C_HEAP_TYPE_KIND_TAG: u32 = 0x{layout['type_tag'] << shift:08x};",
        "",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "#[repr(transparent)]",
        "pub struct CHeapRefcount(u32);",
        "impl CHeapRefcount {",
        f"    pub const OWNED: Self = Self({layout['unique']});",
        f"    pub const IMMORTAL: Self = Self(0x{layout['immortal']:08x});",
        "    pub const fn is_immortal(self) -> bool {",
        "        self.0 == Self::IMMORTAL.0",
        "    }",
        "}",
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
        "    CHeapRefcount::IMMORTAL.0 as u64,",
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
        "count": "uint32_t",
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
            f"#define _MOLT_C_HEAP_REFCNT_DEAD UINT32_C({layout['dead']})",
            f"#define _MOLT_C_HEAP_REFCNT_UNIQUE UINT32_C({layout['unique']})",
            f"#define _MOLT_C_HEAP_REFCNT_IMMORTAL UINT32_C(0x{layout['immortal']:08x})",
            "static inline int _molt_c_heap_refcnt_is_immortal(const _MoltCHeapObject *header) {",
            "    return header->refcnt == _MOLT_C_HEAP_REFCNT_IMMORTAL;",
            "}",
            "",
            "#endif /* MOLT_C_HEAP_HEADER_H */",
            "",
        ]
    )


def _cpython_long(data: dict) -> dict:
    facts = data["cpython_long"]
    if (
        facts["digit_bytes"] != 4
        or not 8 <= facts["digit_bits"] < facts["digit_bytes"] * 8
        or facts["signs"] != ["positive", "zero", "negative"]
        or not len(facts["signs"]) < 1 << facts["sign_bits"]
        or facts["small_integer_bit"] != facts["sign_bits"]
        or not 0 < facts["small_negative_count"] < 1 << facts["digit_bits"]
        or not 1 < facts["small_nonnegative_count"] <= 1 << facts["digit_bits"]
    ):
        raise ValueError("invalid CPython long carrier width or tag encoding")
    return facts


def render_rust_cpython_long(data: dict) -> str:
    facts = _cpython_long(data)
    signs = "\n".join(
        f"    {name.title()} = {value}," for value, name in enumerate(facts["signs"])
    )
    return f"""
pub type CLongDigit = u{facts["digit_bytes"] * 8};
pub const CPYTHON_LONG_DIGIT_BITS: usize = {facts["digit_bits"]};
pub const CPYTHON_LONG_SIGN_MASK: usize = (1 << {facts["sign_bits"]}) - 1;
pub const CPYTHON_LONG_SMALL_BIT: usize = 1 << {facts["small_integer_bit"]};
pub const CPYTHON_LONG_TAG_BITS: usize = {facts["small_integer_bit"] + 1};
pub const CPYTHON_LONG_SMALL_MIN: i64 = -{facts["small_negative_count"]};
pub const CPYTHON_LONG_SMALL_MAX: i64 = {facts["small_nonnegative_count"] - 1};

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CLongSign {{
{signs}
}}

impl CLongSign {{
    pub const fn from_number(value: i64) -> Option<Self> {{
        match value {{
            -1 => Some(Self::Negative),
            0 => Some(Self::Zero),
            1 => Some(Self::Positive),
            _ => None,
        }}
    }}

    pub const fn as_number(self) -> i8 {{
        match self {{
            Self::Negative => -1,
            Self::Zero => 0,
            Self::Positive => 1,
        }}
    }}

    pub const fn from_tag(tag: usize) -> Option<Self> {{
        match tag & CPYTHON_LONG_SIGN_MASK {{
            {chr(10).join(f"{value} => Some(Self::{name.title()})," for value, name in enumerate(facts["signs"]))}
            _ => None,
        }}
    }}
}}
"""


def render_c_cpython_long(data: dict) -> str:
    facts = _cpython_long(data)
    bits = facts["digit_bytes"] * 8
    return f"""/* Generated by tools/gen_cpython_abi_layout.py. */
#ifndef MOLT_CPYTHON_LONG_GENERATED_H
#define MOLT_CPYTHON_LONG_GENERATED_H

typedef uint{bits}_t digit;
typedef int{bits}_t sdigit;
#define PYLONG_BITS_IN_DIGIT {facts["digit_bits"]}
#define PyLong_SHIFT PYLONG_BITS_IN_DIGIT
#define PyLong_BASE ((digit)1 << PyLong_SHIFT)
#define PyLong_MASK ((digit)(PyLong_BASE - 1))
#define _PyLong_SIGN_MASK {(1 << facts["sign_bits"]) - 1}
#define _PyLong_NON_SIZE_BITS {facts["small_integer_bit"] + 1}
#define _MOLT_CPYTHON_LONG_SMALL_BIT ((uintptr_t)1 << {facts["small_integer_bit"]})

#endif /* MOLT_CPYTHON_LONG_GENERATED_H */
"""


def _cpython_refcount(data: dict) -> tuple[list[dict], dict]:
    layout = data["cpython_refcount"]
    fields = layout["native_fields"]
    if (
        [(field["name"], field["bytes"]) for field in fields]
        != [("count", 4), ("overflow", 2), ("flags", 2)]
        or len({field["c"] for field in fields}) != len(fields)
        or not 0
        < layout["immortal_minimum_64"]
        <= layout["immortal_initial_64"]
        < 1 << 32
        or not 0
        < layout["immortal_minimum_32"]
        <= layout["immortal_initial_32"]
        <= layout["static_immortal_initial_32"]
        < 1 << 31
        or not 0 < layout["static_flags_64"] < 1 << 16
    ):
        raise WasmAbiManifestError("invalid CPython GIL reference count layout")
    return fields, layout


def render_rust_cpython_refcount(data: dict) -> str:
    fields, layout = _cpython_refcount(data)
    lines = [
        "/// Physical CPython 3.15 GIL count storage.",
        "/// The logical count is separate from overflow and object flags on LP64/LLP64.",
        '#[cfg(target_pointer_width = "64")]',
        "#[repr(C, align(8))]",
        "pub struct CObjectRefcount {",
    ]
    for endian, ordered in (("little", fields), ("big", reversed(fields))):
        for field in ordered:
            lines.append(f'    #[cfg(target_endian = "{endian}")]')
            lines.append(f"    {field['name']}: u{8 * field['bytes']},")
    lines.extend(
        [
            "}",
            "",
            '#[cfg(target_pointer_width = "32")]',
            "#[repr(transparent)]",
            "pub struct CObjectRefcount { count: isize }",
            "",
            "impl CObjectRefcount {",
            "    /// Match the target's C unsigned-count conversion on LP64/LLP64.",
            "    pub const fn normalize(count: isize) -> isize {",
            '        #[cfg(target_pointer_width = "64")]',
            "        { count as u32 as isize }",
            '        #[cfg(target_pointer_width = "32")]',
            "        { count }",
            "    }",
            "",
            "    pub const fn new(count: isize) -> Self {",
            '        #[cfg(target_pointer_width = "64")]',
            "        { Self { count: count as u32, overflow: 0, flags: 0 } }",
            '        #[cfg(target_pointer_width = "32")]',
            "        { Self { count } }",
            "    }",
            "",
            "    pub const fn static_immortal() -> Self {",
            '        #[cfg(target_pointer_width = "64")]',
            f"        {{ Self {{ count: IMMORTAL_REFCNT as u32, overflow: 0, flags: {layout['static_flags_64']} }} }}",
            '        #[cfg(target_pointer_width = "32")]',
            f"        {{ Self {{ count: {layout['static_immortal_initial_32']:#x} }} }}",
            "    }",
            "",
            "    pub const fn get(&self) -> isize {",
            '        #[cfg(target_pointer_width = "64")]',
            "        { self.count as isize }",
            '        #[cfg(target_pointer_width = "32")]',
            "        { self.count }",
            "    }",
            "",
            "    /// Ordinary ownership updates leave the adjoining fields alone.",
            "    pub fn set(&mut self, count: isize) {",
            '        #[cfg(target_pointer_width = "64")]',
            "        { self.count = count as u32; }",
            '        #[cfg(target_pointer_width = "32")]',
            "        { self.count = count; }",
            "    }",
            "}",
            "",
        ]
    )
    for width in (64, 32):
        lines.extend(
            [
                f'#[cfg(target_pointer_width = "{width}")]',
                f"pub const IMMORTAL_REFCNT: isize = {layout[f'immortal_initial_{width}']:#x};",
                f'#[cfg(target_pointer_width = "{width}")]',
                f"pub const MINIMUM_IMMORTAL_REFCNT: isize = {layout[f'immortal_minimum_{width}']:#x};",
            ]
        )
    return "\n".join(lines) + "\n"


def render_c_cpython_refcount(data: dict) -> str:
    fields, layout = _cpython_refcount(data)
    lines = [
        "/* @generated from runtime/runtime_abi.toml. CPython 3.15 GIL C-view prefix. */",
        "#ifndef MOLT_CPYTHON_REFCNT_H",
        "#define MOLT_CPYTHON_REFCNT_H",
        "",
        '#include "_c_data_model.h"',
        "",
        "#if SIZEOF_VOID_P == 8",
    ]
    for order, ordered in (
        (
            "#if defined(__BYTE_ORDER__) && (__BYTE_ORDER__ == __ORDER_BIG_ENDIAN__)",
            reversed(fields),
        ),
        (
            "#elif defined(_WIN32) || (defined(__BYTE_ORDER__) && (__BYTE_ORDER__ == __ORDER_LITTLE_ENDIAN__))",
            fields,
        ),
    ):
        ordered = list(ordered)
        lines.append(order)
        c_fields = " ".join(
            f"uint{field['bytes'] * 8}_t {field['c']};" for field in ordered
        )
        lines.append(f"#define _MOLT_CPYTHON_REFCNT_FIELDS struct {{ {c_fields} }};")
        offset = 0
        for field in ordered:
            lines.append(
                f"#define _MOLT_CPYTHON_{field['name'].upper()}_OFFSET {offset}u"
            )
            offset += field["bytes"]
    lines.extend(
        [
            "#else",
            '#error "Molt CPython ABI cannot determine the target byte order"',
            "#endif",
            *(
                f"#define _MOLT_CPYTHON_{field['name'].upper()}_WIDTH {field['bytes']}u"
                for field in fields
            ),
            "#define _MOLT_CPYTHON_REFCNT_PREFIX union { int64_t ob_refcnt_full; _MOLT_CPYTHON_REFCNT_FIELDS };",
            f"#define _Py_STATIC_IMMORTAL_INITIAL_REFCNT INT64_C(0x{(layout['static_flags_64'] << 48) | layout['immortal_initial_64']:016x})",
            f"#define _Py_IMMORTAL_INITIAL_REFCNT ((Py_ssize_t){layout['immortal_initial_64']:#x}u)",
            f"#define _Py_IMMORTAL_MINIMUM_REFCNT ((Py_ssize_t){layout['immortal_minimum_64']:#x}u)",
            "#define _MOLT_CPYTHON_REFCNT_INIT { _Py_STATIC_IMMORTAL_INITIAL_REFCNT }",
            "#else",
            "#define _MOLT_CPYTHON_REFCNT_PREFIX Py_ssize_t ob_refcnt;",
            "#define _MOLT_CPYTHON_COUNT_OFFSET 0u",
            "#define _MOLT_CPYTHON_COUNT_WIDTH SIZEOF_VOID_P",
            f"#define _Py_STATIC_IMMORTAL_INITIAL_REFCNT ((Py_ssize_t){layout['static_immortal_initial_32']:#x}u)",
            f"#define _Py_IMMORTAL_INITIAL_REFCNT ((Py_ssize_t){layout['immortal_initial_32']:#x}u)",
            f"#define _Py_IMMORTAL_MINIMUM_REFCNT ((Py_ssize_t){layout['immortal_minimum_32']:#x}u)",
            "#define _MOLT_CPYTHON_REFCNT_INIT _Py_STATIC_IMMORTAL_INITIAL_REFCNT",
            "#endif",
            "",
            "#define _Py_IsImmortal(op) (((Py_ssize_t)((PyObject *)(op))->ob_refcnt) >= _Py_IMMORTAL_MINIMUM_REFCNT)",
            "#define Py_IsImmortal(op) _Py_IsImmortal(op)",
            "#define PyObject_HEAD_INIT(type) _MOLT_CPYTHON_REFCNT_INIT, (type),",
            "#define PyVarObject_HEAD_INIT(type, size) PyObject_HEAD_INIT(type) (size),",
            "",
            "#endif /* MOLT_CPYTHON_REFCNT_H */",
            "",
        ]
    )
    return "\n".join(lines)


def _render_execution_custody(layout: dict) -> list[str]:
    gil_bits = layout["gil_lane_bits"]
    held = layout["held_gil"]
    logical = layout["logical_suspension"]
    fields = layout["flags"]
    lease_bit = gil_bits + len(fields)
    if (
        not 0 < gil_bits < 64
        or not 0 < held < 1 << gil_bits
        or logical != 0
        or len(fields) != len(set(fields))
        or set(fields)
        != {
            "clear_worker_state",
            "established_attachment",
            "destroy_thread_state",
            "established_cext_context",
            "resumed_attachment",
        }
        or lease_bit + 1 >= 64
    ):
        raise WasmAbiManifestError("invalid runtime execution custody carrier")
    return [
        "#[derive(Clone, Copy, Debug, PartialEq, Eq)]",
        "pub enum GilCustodyToken {",
        "    Held,",
        "}",
        "",
        "impl GilCustodyToken {",
        f"    const MASK: u64 = (1 << {gil_bits}) - 1;",
        f"    const HELD: u64 = {held};",
        "",
        "    const fn decode(word: u64) -> Option<Self> {",
        "        if word == Self::HELD { Some(Self::Held) } else { None }",
        "    }",
        "",
        "    const fn encode(self) -> u64 {",
        "        match self { Self::Held => Self::HELD }",
        "    }",
        "}",
        "",
        "#[derive(Clone, Copy, Debug, PartialEq, Eq)]",
        "pub enum GilSuspensionToken {",
        "    Logical,",
        "    Native(::core::num::NonZeroU64),",
        "}",
        "",
        "impl GilSuspensionToken {",
        f"    const LOGICAL: u64 = {logical};",
        "",
        "    pub const fn from_abi(word: u64) -> Self {",
        "        match ::core::num::NonZeroU64::new(word) {",
        "            None => Self::Logical,",
        "            Some(id) => Self::Native(id),",
        "        }",
        "    }",
        "",
        "    pub const fn encode(self) -> u64 {",
        "        match self {",
        "            Self::Logical => Self::LOGICAL,",
        "            Self::Native(id) => id.get(),",
        "        }",
        "    }",
        "}",
        "",
        "#[derive(Clone, Copy, Debug, PartialEq, Eq)]",
        "pub struct ExecutionCustodyFacts {",
        *(f"    pub {field}: bool," for field in fields),
        "}",
        "",
        "impl ExecutionCustodyFacts {",
        *(
            f"    const {field.upper()}: u64 = 1 << {gil_bits + index};"
            for index, field in enumerate(fields)
        ),
        "    const MASK: u64 = "
        + " | ".join(f"Self::{field.upper()}" for field in fields)
        + ";",
        "",
        "    pub const EMPTY: Self = Self {",
        *(f"        {field}: false," for field in fields),
        "    };",
        "",
        "    pub const fn is_empty(self) -> bool { self.encode() == 0 }",
        "",
        "    const fn encode(self) -> u64 {",
        "        "
        + " | ".join(
            f"(self.{field} as u64 * Self::{field.upper()})" for field in fields
        ),
        "    }",
        "",
        "    const fn decode(word: u64) -> Self {",
        "        Self {",
        *(
            f"            {field}: word & Self::{field.upper()} != 0,"
            for field in fields
        ),
        "        }",
        "    }",
        "}",
        "",
        "#[derive(Debug)]",
        "pub enum RuntimeExecutionToken {",
        "    Borrowed,",
        "    Owned {",
        "        gil: GilCustodyToken,",
        "        custody: ExecutionCustodyFacts,",
        "        active_lifecycle_lease: bool,",
        "    },",
        "}",
        "",
        "impl RuntimeExecutionToken {",
        f"    const LEASE: u64 = 1 << {lease_bit};",
        f"    const BORROWED: u64 = 1 << {lease_bit + 1};",
        "    const OWNED_MASK: u64 = GilCustodyToken::MASK | ExecutionCustodyFacts::MASK | Self::LEASE;",
        "",
        "    pub const fn from_abi(word: u64) -> Option<Self> {",
        "        if word == Self::BORROWED { return Some(Self::Borrowed); }",
        "        if word & !Self::OWNED_MASK != 0 { return None; }",
        "        let Some(gil) = GilCustodyToken::decode(word & GilCustodyToken::MASK) else { return None; };",
        "        Some(Self::Owned {",
        "            gil,",
        "            custody: ExecutionCustodyFacts::decode(word),",
        "            active_lifecycle_lease: word & Self::LEASE != 0,",
        "        })",
        "    }",
        "",
        "    pub const fn into_abi(self) -> u64 {",
        "        match self {",
        "            Self::Borrowed => Self::BORROWED,",
        "            Self::Owned { gil, custody, active_lifecycle_lease } =>",
        "                gil.encode() | custody.encode() | (active_lifecycle_lease as u64 * Self::LEASE),",
        "        }",
        "    }",
        "}",
        "",
        "/// Custody for a retained C thread record, independent of ordinary execution.",
        "pub struct RetainedThreadDropToken {",
        "    pub gil: GilCustodyToken,",
        "    pub active_lifecycle_lease: bool,",
        "}",
        "",
        "impl RetainedThreadDropToken {",
        f"    const LEASE: u64 = 1 << {gil_bits};",
        "",
        "    pub const fn from_abi(word: u64) -> Option<Self> {",
        "        if word & !(GilCustodyToken::MASK | Self::LEASE) != 0 { return None; }",
        "        let Some(gil) = GilCustodyToken::decode(word & GilCustodyToken::MASK) else { return None; };",
        "        Some(Self { gil, active_lifecycle_lease: word & Self::LEASE != 0 })",
        "    }",
        "",
        "    pub const fn into_abi(self) -> u64 {",
        "        self.gil.encode() | (self.active_lifecycle_lease as u64 * Self::LEASE)",
        "    }",
        "}",
        "",
        "const EXECUTION_CUSTODY_ABI: u64 = crate::fingerprint_words([",
        "    GilCustodyToken::MASK,",
        "    GilCustodyToken::HELD,",
        "    GilSuspensionToken::LOGICAL,",
        "    RuntimeExecutionToken::LEASE,",
        "    RuntimeExecutionToken::BORROWED,",
        "    RetainedThreadDropToken::LEASE,",
        *(f"    ExecutionCustodyFacts::{field.upper()}," for field in sorted(fields)),
        "]);",
        "",
    ]


def render_rust_thread_record(data: dict) -> str:
    layout = data["thread_record"]
    fields = layout["fields"]
    entries = layout["entry_words"]
    pending_work_bits = layout["pending_work_bits"]
    if (
        not pending_work_bits
        or any(
            type(bit) is not int or not 0 <= bit < 32
            for bit in pending_work_bits.values()
        )
        or len(set(pending_work_bits.values())) != len(pending_work_bits)
    ):
        raise WasmAbiManifestError("invalid pending-work lane allocation")
    admission = layout["refcount_admission"]
    if tuple(admission) != ("runtime", "attached_plain", "attached_frame_owners"):
        raise WasmAbiManifestError("invalid compiled refcount admission states")
    runtime, plain, frame = admission.values()
    extra = plain ^ frame
    if (
        runtime != 0
        or not 0 < plain < frame < 1 << 64
        or plain.bit_count() != 1
        or frame & plain != plain
        or extra.bit_count() != 1
    ):
        raise WasmAbiManifestError("invalid compiled refcount admission encoding")
    word = data["sequence_storage"]["word_bytes"]
    types = {
        "exception_pending": "::core::cell::Cell<bool>",
        "refcount_admission": "::core::cell::Cell<$crate::CompiledRefcountAdmission>",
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
        *_render_execution_custody(layout["execution_custody"]),
        "/// A snapshot borrowed for one compiled invocation. The runtime grants plain",
        "/// access only under complete execution attachment, lifecycle lease, and GIL,",
        "/// with transition diagnostics disabled. Suspension expires the grant.",
        "#[repr(u64)]",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "pub enum CompiledRefcountAdmission {",
        f"    Runtime = {runtime},",
        f"    AttachedPlain = {plain},",
        "    /// Frame owner transitions can omit debug pointer registration.",
        f"    AttachedFrameOwners = {frame},",
        "}",
        "",
        "/// Atomic eval-breaker word lent by the thread record.",
        "pub type PendingWorkWord = ::core::sync::atomic::AtomicU32;",
        "pub const THREAD_RECORD_PENDING_WORK_WORD_BYTES: u32 =",
        "    ::core::mem::size_of::<PendingWorkWord>() as u32;",
        "",
        "/// An independent source in the shared eval-breaker summary.",
        "#[repr(u32)]",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]",
        "pub enum PendingWorkKind {",
        *(
            f"    {variant(source)} = 1 << {bit},"
            for source, bit in pending_work_bits.items()
        ),
        "}",
        "impl PendingWorkKind {",
        "    pub const fn mask(self) -> u32 { self as u32 }",
        "}",
        "",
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
        "    EXECUTION_CUSTODY_ABI,",
        *(f"    {offsets[name]} as u64," for name in fields),
        "    THREAD_RECORD_BYTES as u64,",
        "    THREAD_RECORD_PENDING_WORK_WORD_BYTES as u64,",
        *(
            f"    PendingWorkKind::{variant(source)}.mask() as u64,"
            for source in sorted(pending_work_bits)
        ),
        "    ::core::mem::size_of::<bool>() as u64,",
        "    NO_VIRTUAL_EXCEPTION_DEPTH,",
        "    ::core::mem::size_of::<CompiledRefcountAdmission>() as u64,",
        *(
            f"    CompiledRefcountAdmission::{variant(name)} as u64,"
            for name in admission
        ),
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
            "            assert!(size_of::<::core::cell::Cell<$crate::CompiledRefcountAdmission>>()",
            "                == $crate::SEQUENCE_STORAGE_WORD_BYTES);",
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
