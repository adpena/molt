//! Core object representation for Molt.
//! Uses NaN-boxing to represent primitives and heap pointers in 64 bits.

const _: Option<&str> = option_env!("MOLT_CARGO_INPUT_MOLT_LANG_OBJ_MODEL");

pub mod address_hash;
pub mod argument_diagnostics;
mod attribute_lookup;
pub use attribute_lookup::AttributeLookup;

#[cfg(test)]
#[path = "../../test_support/kernel_cases.rs"]
mod kernel_cases;

pub mod byte_compare;
pub mod byte_replace;
/// The builtin exception layouts are ABI: codegen and the runtime read one table.
pub use molt_codegen_abi::exception_layout;
pub mod exception_render;
pub mod float_bits;
pub mod float_literal;
pub mod float_repr;
pub mod hash_policy;
pub mod hierarchy;
pub mod int_literal;
pub mod python_version;
pub mod python_version_generated;
pub mod scalar_repr;
pub use molt_text_storage as text_storage;
pub mod timsort;
pub mod type_name_form;
pub use type_name_form::TypeNameForm;
pub mod unicode;
pub mod unicode_escape;

pub use exception_layout::{
    BuiltinExc, BuiltinExceptionSpec, ExcKind, ExceptionAttributeDeclaration,
    ExceptionAttributeField, ExceptionBaseSpec, ExceptionDescriptorKind, ExceptionFieldPolicy,
    ExceptionFieldStorage, ExceptionLayoutKind, ExceptionLayoutRoot, ExceptionMissingRead,
    ExceptionNewSlot, ExceptionNewStores, ExceptionReprSlot, ExceptionStrSlot, ExceptionTypedField,
    MAX_EXCEPTION_TYPED_FIELDS, MAX_EXCEPTION_TYPED_TAIL_WORDS, MODULE_EXCEPTION_SPECS, ModuleExc,
    ModuleExcOwner, ModuleExceptionSpec, builtin_exception_spec, builtin_exception_specs,
};

use std::backtrace::Backtrace;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{OnceLock, RwLock};

pub use molt_codegen_abi::{INT_MAX_INLINE as INLINE_INT_MAX, INT_MIN_INLINE as INLINE_INT_MIN};
use molt_codegen_abi::{
    box_bool_bits, box_float_bits, box_int_bits, box_none_bits, box_pending_bits, box_ptr_bits,
    fits_inline_int, is_bool_bits, is_float_bits, is_int_bits, is_none_bits, is_pending_bits,
    is_ptr_bits, ptr_payload_bits, unbox_bool_bits, unbox_inline_int_bits,
};

#[derive(Copy, Clone, Debug, PartialEq)]
#[repr(transparent)]
pub struct MoltObject(u64);

const PTR_REGISTRY_SHARDS: usize = 64;
const OPAQUE_SHARD_BITS: u32 = 6;
const OPAQUE_SLOT_BITS: u32 = 24;
const OPAQUE_SLOT_MASK: u64 = (1_u64 << OPAQUE_SLOT_BITS) - 1;
const OPAQUE_GENERATION_SHIFT: u32 = OPAQUE_SHARD_BITS + OPAQUE_SLOT_BITS;

struct PtrRegistry {
    shards: Vec<RwLock<HashMap<u64, PtrSlot>>>,
    opaque_shards: Vec<RwLock<OpaqueShard>>,
}

#[derive(Default)]
struct OpaqueShard {
    slots: Vec<OpaqueSlot>,
    free_slots: Vec<u32>,
    by_ptr: HashMap<usize, u64>,
}

#[derive(Copy, Clone, Debug)]
struct OpaqueSlot {
    ptr: Option<PtrSlot>,
    generation: u16,
}

impl PtrRegistry {
    fn new() -> Self {
        let mut shards = Vec::with_capacity(PTR_REGISTRY_SHARDS);
        let mut opaque_shards = Vec::with_capacity(PTR_REGISTRY_SHARDS);
        for _ in 0..PTR_REGISTRY_SHARDS {
            shards.push(RwLock::new(HashMap::new()));
            opaque_shards.push(RwLock::new(OpaqueShard::default()));
        }
        Self {
            shards,
            opaque_shards,
        }
    }

    fn shard_index(addr: u64) -> usize {
        // Bit-mix hash to distribute aligned pointers across shards.
        // Allocators return 16-byte aligned addresses, so naive modular
        // hashing (addr % 64) clusters into 4 of 64 shards. This
        // multiply-shift distributes evenly regardless of alignment.
        let mixed = addr.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 58;
        mixed as usize & (PTR_REGISTRY_SHARDS - 1)
    }

    fn shard(&self, addr: u64) -> &RwLock<HashMap<u64, PtrSlot>> {
        &self.shards[Self::shard_index(addr)]
    }

    fn opaque_shard_for_ptr(&self, addr: u64) -> (usize, &RwLock<OpaqueShard>) {
        let index = Self::shard_index(addr);
        (index, &self.opaque_shards[index])
    }

    fn opaque_shard_for_handle(&self, handle: u64) -> &RwLock<OpaqueShard> {
        &self.opaque_shards[handle as usize & (PTR_REGISTRY_SHARDS - 1)]
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct PtrSlot(*mut u8);

// Raw pointers are guarded by the registry lock; it is safe to share slots.
unsafe impl Send for PtrSlot {}
unsafe impl Sync for PtrSlot {}

static PTR_REGISTRY: OnceLock<PtrRegistry> = OnceLock::new();
static PTR_REG_COUNT: AtomicU64 = AtomicU64::new(0);
static PTR_REG_BACKTRACE_PRINTED: AtomicU64 = AtomicU64::new(0);

fn ptr_registry() -> &'static PtrRegistry {
    PTR_REGISTRY.get_or_init(PtrRegistry::new)
}

pub fn trace_ptr_registry() -> bool {
    static TRACE: OnceLock<bool> = OnceLock::new();
    *TRACE.get_or_init(|| {
        matches!(
            std::env::var("MOLT_TRACE_PTR_REGISTRY").ok().as_deref(),
            Some("1")
        )
    })
}

pub fn register_ptr(ptr: *mut u8) -> u64 {
    if ptr.is_null() {
        return 0;
    }
    let count = PTR_REG_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
    if trace_ptr_registry() {
        if count.is_multiple_of(100_000) {
            eprintln!("ptr_registry register count={count}");
        }
        if count >= 1_000_000
            && PTR_REG_BACKTRACE_PRINTED
                .compare_exchange(0, 1, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            eprintln!(
                "ptr_registry backtrace at count={count}:\n{}",
                Backtrace::capture()
            );
        }
    }
    let slot = PtrSlot(ptr);
    let addr = ptr.expose_provenance() as u64;
    let shard = ptr_registry().shard(addr);
    if let Ok(guard) = shard.read()
        && guard.get(&addr).copied() == Some(slot)
    {
        return addr;
    }
    let mut guard = shard.write().expect("pointer registry lock poisoned");
    guard.insert(addr, slot);
    addr
}

pub fn opaque_handle_bits(ptr: *mut u8) -> u64 {
    if ptr.is_null() {
        return MoltObject::from_int(0).bits();
    }
    let addr = ptr.expose_provenance() as u64;
    let registry = ptr_registry();
    let (shard_index, shard) = registry.opaque_shard_for_ptr(addr);
    let mut shard = shard
        .write()
        .expect("opaque pointer registry lock poisoned");
    if let Some(&handle) = shard.by_ptr.get(&(addr as usize)) {
        return MoltObject::from_int(handle as i64).bits();
    }

    let (slot_index, generation) = if let Some(slot_index) = shard.free_slots.pop() {
        let slot = &mut shard.slots[slot_index as usize];
        assert!(slot.ptr.is_none(), "opaque free-list slot remains live");
        assert_ne!(
            slot.generation,
            u16::MAX,
            "retired opaque slot returned to the free list"
        );
        slot.generation += 1;
        slot.ptr = Some(PtrSlot(ptr));
        (slot_index, slot.generation)
    } else {
        let slot_index =
            u32::try_from(shard.slots.len()).expect("opaque runtime handle slot index exceeds u32");
        assert!(
            u64::from(slot_index) <= OPAQUE_SLOT_MASK,
            "opaque runtime handle shard exhausted its slot domain"
        );
        shard.slots.push(OpaqueSlot {
            ptr: Some(PtrSlot(ptr)),
            generation: 1,
        });
        (slot_index, 1)
    };
    let handle = (u64::from(generation) << OPAQUE_GENERATION_SHIFT)
        | (u64::from(slot_index) << OPAQUE_SHARD_BITS)
        | shard_index as u64;
    debug_assert!(handle <= INLINE_INT_MAX as u64);
    let previous_ptr = shard.by_ptr.insert(addr as usize, handle);
    assert!(
        previous_ptr.is_none(),
        "opaque pointer registry publication collision"
    );
    MoltObject::from_int(handle as i64).bits()
}

pub fn resolve_opaque_ptr(handle: u64) -> Option<*mut u8> {
    if handle == 0 {
        return None;
    }
    let shard = ptr_registry().opaque_shard_for_handle(handle);
    let guard = shard.read().expect("opaque pointer registry lock poisoned");
    let slot_index = (handle >> OPAQUE_SHARD_BITS) & OPAQUE_SLOT_MASK;
    let generation = handle >> OPAQUE_GENERATION_SHIFT;
    guard
        .slots
        .get(slot_index as usize)
        .filter(|slot| u64::from(slot.generation) == generation)
        .and_then(|slot| slot.ptr)
        .map(|slot| slot.0)
}

pub fn is_registered_ptr(ptr: *mut u8) -> bool {
    if ptr.is_null() {
        return false;
    }
    let addr = ptr.expose_provenance() as u64;
    let registry = ptr_registry();
    let (_, opaque_shard) = registry.opaque_shard_for_ptr(addr);
    if opaque_shard
        .read()
        .expect("opaque pointer registry lock poisoned")
        .by_ptr
        .contains_key(&(addr as usize))
    {
        return true;
    }
    resolve_ptr(addr).is_some()
}

pub fn resolve_ptr(addr: u64) -> Option<*mut u8> {
    if addr == 0 {
        return None;
    }
    let shard = ptr_registry().shard(addr);
    let guard = shard.read().expect("pointer registry lock poisoned");
    guard.get(&addr).map(|slot| slot.0)
}

pub fn release_ptr(ptr: *mut u8) -> Option<u64> {
    if ptr.is_null() {
        return None;
    }
    let addr = ptr.expose_provenance() as u64;
    if let Some(registry) = PTR_REGISTRY.get() {
        let (_, opaque_shard) = registry.opaque_shard_for_ptr(addr);
        let mut opaque = opaque_shard
            .write()
            .expect("opaque pointer registry lock poisoned");
        if let Some(handle) = opaque.by_ptr.remove(&(addr as usize)) {
            let slot_index = ((handle >> OPAQUE_SHARD_BITS) & OPAQUE_SLOT_MASK) as usize;
            let generation = handle >> OPAQUE_GENERATION_SHIFT;
            let slot = opaque
                .slots
                .get_mut(slot_index)
                .expect("opaque reverse index points outside its shard");
            assert_eq!(u64::from(slot.generation), generation);
            assert_eq!(slot.ptr.take(), Some(PtrSlot(ptr)));
            if slot.generation != u16::MAX {
                opaque.free_slots.push(slot_index as u32);
            }
            return Some(handle);
        }
        drop(opaque);
        let shard = registry.shard(addr);
        let mut guard = shard.write().expect("pointer registry lock poisoned");
        if guard.remove(&addr).is_some() {
            return Some(addr);
        }
    }
    Some(addr)
}

pub fn reset_ptr_registry() {
    if let Some(registry) = PTR_REGISTRY.get() {
        for shard in &registry.shards {
            if let Ok(mut guard) = shard.write() {
                guard.clear();
            }
        }
        for shard in &registry.opaque_shards {
            if let Ok(mut guard) = shard.write() {
                guard.slots.clear();
                guard.free_slots.clear();
                guard.by_ptr.clear();
            }
        }
    }
    PTR_REG_COUNT.store(0, Ordering::Relaxed);
    PTR_REG_BACKTRACE_PRINTED.store(0, Ordering::Relaxed);
}

impl MoltObject {
    #[inline(always)]
    pub fn from_bits(bits: u64) -> Self {
        Self(bits)
    }

    #[inline(always)]
    pub fn bits(self) -> u64 {
        self.0
    }

    #[inline(always)]
    pub fn from_float(f: f64) -> Self {
        Self(box_float_bits(f) as u64)
    }

    /// Construct an INLINE NaN-boxed int. CONTRACT: `i` must fit the 47-bit
    /// inline window `[-2^46, 2^46)`. Values outside it need a heap BigInt —
    /// use the runtime's `int_bits_from_i128` (or `molt_int_from_i64` at the
    /// C ABI), which dispatches inline-vs-BigInt correctly. The masking below
    /// would otherwise silently truncate mod 2^47 — the silent-integer
    /// miscompile class (this exact stub truncated the overflow_peel
    /// accumulator's exit boxing before `molt_int_from_i64` was fixed).
    #[inline(always)]
    pub fn from_int(i: i64) -> Self {
        debug_assert!(
            fits_inline_int(i),
            "MoltObject::from_int: {i} is outside the 47-bit inline window; \
             callers must route non-inline values through int_bits_from_i128"
        );
        Self(box_int_bits(i) as u64)
    }

    #[inline(always)]
    pub fn try_from_int(i: i64) -> Option<Self> {
        fits_inline_int(i).then(|| Self::from_int(i))
    }

    #[inline(always)]
    pub fn try_from_uint(i: u64) -> Option<Self> {
        (i <= INLINE_INT_MAX as u64).then(|| Self::from_int(i as i64))
    }

    #[inline(always)]
    pub fn from_bool(b: bool) -> Self {
        let val = if b { 1 } else { 0 };
        Self(box_bool_bits(val) as u64)
    }

    #[inline(always)]
    pub fn none() -> Self {
        Self(box_none_bits() as u64)
    }

    #[inline(always)]
    pub fn pending() -> Self {
        Self(box_pending_bits() as u64)
    }

    #[inline(always)]
    pub fn from_ptr(ptr: *mut u8) -> Self {
        // Address representability is checked before publication in every profile.
        // Debug membership supports explicit diagnostics and raw-address consumers;
        // it does not own the encoding or ordinary object-word decoding.
        let bits = box_ptr_bits(ptr.expose_provenance() as u64) as u64;
        #[cfg(debug_assertions)]
        register_ptr(ptr);
        Self(bits)
    }

    #[inline(always)]
    pub fn is_float(&self) -> bool {
        is_float_bits(self.0)
    }

    #[inline(always)]
    pub fn as_float(&self) -> Option<f64> {
        if self.is_float() {
            Some(f64::from_bits(self.0))
        } else {
            None
        }
    }

    #[inline(always)]
    pub fn is_int(&self) -> bool {
        is_int_bits(self.0)
    }

    #[inline(always)]
    pub fn is_bool(&self) -> bool {
        is_bool_bits(self.0)
    }

    #[inline(always)]
    pub fn as_bool(&self) -> Option<bool> {
        if self.is_bool() {
            Some(unbox_bool_bits(self.0) == 1)
        } else {
            None
        }
    }

    #[inline(always)]
    pub fn is_none(&self) -> bool {
        is_none_bits(self.0)
    }

    #[inline(always)]
    pub fn is_pending(&self) -> bool {
        is_pending_bits(self.0)
    }

    #[inline(always)]
    pub fn is_ptr(&self) -> bool {
        is_ptr_bits(self.0)
    }

    #[inline(always)]
    pub fn as_ptr(&self) -> Option<*mut u8> {
        if self.is_ptr() {
            let addr = ptr_payload_bits(self.0);
            // Object words carry their address, not a registry handle. from_ptr
            // exposes provenance before boxing; generated words obey the same
            // ABI obligation. Decode directly in every profile. The old debug
            // registry lookup accepted misses through this same reconstruction,
            // so it validated neither lifetime nor aliasing and only added a
            // lock/hash lookup to every object access. Explicit raw-pointer and
            // opaque-handle consumers still use their registries.
            usize::try_from(addr)
                .ok()
                .map(std::ptr::with_exposed_provenance_mut)
        } else {
            None
        }
    }

    #[inline(always)]
    pub fn as_int(&self) -> Option<i64> {
        if self.is_int() {
            Some(unbox_inline_int_bits(self.0))
        } else {
            None
        }
    }

    #[inline(always)]
    pub fn as_int_unchecked(&self) -> i64 {
        unbox_inline_int_bits(self.0)
    }

    /// Returns `true` if this object is immortal — i.e. it must never be
    /// refcounted because it represents an eternal constant.
    ///
    /// Immortal objects (mirroring CPython 3.12+ PEP 683):
    /// - `None`
    /// - `True` / `False`
    /// - Small integers in `[-5, 256]` (the CPython interned range)
    ///
    /// For `None` and bools the check is a single tag comparison (O(1)).
    /// For integers, after confirming the tag, a range check on the
    /// sign-extended 47-bit payload determines immortality.
    #[inline(always)]
    pub fn is_immortal(&self) -> bool {
        // None and Bool are unconditionally immortal — single comparison each.
        if self.is_none() || self.is_bool() {
            return true;
        }

        // Small integers in [-5, 256].
        if self.is_int() {
            let i = self.as_int_unchecked();
            return (-5..=256).contains(&i);
        }

        false
    }
}

/// C ABI entry point for the compiler to check immortality before
/// emitting IncRef/DecRef calls. Returns 1 if immortal, 0 otherwise.
#[unsafe(no_mangle)]
pub extern "C" fn molt_is_immortal(bits: u64) -> u64 {
    if MoltObject::from_bits(bits).is_immortal() {
        1
    } else {
        0
    }
}

#[cfg(test)]
mod bit_layout_contract {
    //! # NaN-Boxing Bit Layout Contract
    //!
    //! All `MoltObject` instances encode their type and payload in a single `u64`
    //! using the NaN-boxing technique.  The 64-bit IEEE 754 double format reserves
    //! a range of bit patterns for NaN values; Molt repurposes that space to store
    //! non-float types.
    //!
    //! ## Encoding Scheme
    //!
    //! | Type        | Bit pattern                                         |
    //! |-------------|-----------------------------------------------------|
    //! | **Float**   | Raw `f64` bits. A NaN with a set tag field (bits    |
    //! |             | 48-50) boxes to the default NaN with its sign.      |
    //! | **Int**     | `QNAN \| TAG_INT \| (sign-extended 47-bit payload)`. |
    //! |             | Range: `[-(2^46), 2^46 - 1]`.                        |
    //! | **Bool**    | `QNAN \| TAG_BOOL \| (0 or 1)`.                     |
    //! | **None**    | `QNAN \| TAG_NONE \| 0`.                            |
    //! | **Pending** | `QNAN \| TAG_PENDING \| 0`.                         |
    //! | **Ptr**     | `QNAN \| TAG_PTR \| (48-bit masked address)`.        |
    //!
    //! Tag constants occupy bits 48..50 (`TAG_MASK = 0x0007_0000_0000_0000`):
    //!   - `TAG_INT     = 0x0001_...`
    //!   - `TAG_BOOL    = 0x0002_...`
    //!   - `TAG_NONE    = 0x0003_...`
    //!   - `TAG_PTR     = 0x0004_...`
    //!   - `TAG_PENDING = 0x0005_...`
    //!
    //! ## Float Detection
    //!
    //! A value is a float if and only if its exponent and tag field are below the
    //! first tag (runtime spec 2.1.1): `bits & 0x7fff_0000_0000_0000 <
    //! QNAN | 1 << 48`. Every `f64` whose NaN tag field (bits 48-50) is clear is
    //! stored verbatim, the default NaNs included; tagged types (int, bool, none,
    //! ptr, pending) are `QNAN | tag << 48` with tag 1-5. A NaN with a nonzero
    //! tag field is a heap float.
    //!
    //! ## Cross-Architecture Guarantees
    //!
    //! - **NaN payloads** survive moves as CPython's do: a NaN keeps its sign,
    //!   quiet bit and payload whenever its tag field is clear. The runtime
    //!   heap-boxes a NaN whose tag field is set (runtime spec 2.1.1).
    //! - **Unsigned 48-bit user addresses** preserve every payload bit, including
    //!   bit 47 on AArch64. Boxing rejects wider addresses in every profile;
    //!   decoding never sign-extends a pointer or consults the compiler host.
    //! - **Integer range** is bounded by the 47-bit inline representation width.
    //!   Values outside `[-(2^46), 2^46 - 1]` must be routed through heap BigInt
    //!   constructors instead of `from_int`.
    //!   The sign extension logic in `as_int()` recovers the original value for
    //!   any input within the valid range.
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_float() {
        let obj = MoltObject::from_float(std::f64::consts::PI);
        assert!(obj.is_float());
    }

    #[test]
    fn test_int() {
        let obj = MoltObject::from_int(42);
        assert!(obj.is_int());
        assert_eq!(obj.as_int(), Some(42));
    }

    #[test]
    fn test_try_from_int_rejects_non_inline_values() {
        assert_eq!(
            MoltObject::try_from_int(INLINE_INT_MIN).and_then(|obj| obj.as_int()),
            Some(INLINE_INT_MIN)
        );
        assert_eq!(
            MoltObject::try_from_int(INLINE_INT_MAX).and_then(|obj| obj.as_int()),
            Some(INLINE_INT_MAX)
        );
        assert!(MoltObject::try_from_int(INLINE_INT_MIN - 1).is_none());
        assert!(MoltObject::try_from_int(INLINE_INT_MAX + 1).is_none());
    }

    #[test]
    fn test_try_from_uint_rejects_non_inline_values() {
        assert_eq!(
            MoltObject::try_from_uint(0).and_then(|obj| obj.as_int()),
            Some(0)
        );
        assert_eq!(
            MoltObject::try_from_uint(INLINE_INT_MAX as u64).and_then(|obj| obj.as_int()),
            Some(INLINE_INT_MAX)
        );
        assert!(MoltObject::try_from_uint(INLINE_INT_MAX as u64 + 1).is_none());
    }

    #[test]
    fn test_negative_int() {
        let obj = MoltObject::from_int(-1);
        assert!(obj.is_int());
        assert_eq!(obj.as_int(), Some(-1));
    }

    #[test]
    fn none_is_immortal() {
        assert!(MoltObject::none().is_immortal());
    }

    #[test]
    fn bools_are_immortal() {
        assert!(MoltObject::from_bool(true).is_immortal());
        assert!(MoltObject::from_bool(false).is_immortal());
    }

    #[test]
    fn small_ints_are_immortal() {
        // Boundary: -5 is the lowest immortal int
        assert!(MoltObject::from_int(-5).is_immortal());
        assert!(MoltObject::from_int(-4).is_immortal());
        assert!(MoltObject::from_int(-1).is_immortal());
        assert!(MoltObject::from_int(0).is_immortal());
        assert!(MoltObject::from_int(1).is_immortal());
        assert!(MoltObject::from_int(100).is_immortal());
        assert!(MoltObject::from_int(255).is_immortal());
        assert!(MoltObject::from_int(256).is_immortal());
    }

    #[test]
    fn out_of_range_ints_are_not_immortal() {
        assert!(!MoltObject::from_int(-6).is_immortal());
        assert!(!MoltObject::from_int(257).is_immortal());
        assert!(!MoltObject::from_int(1000).is_immortal());
        assert!(!MoltObject::from_int(-1000).is_immortal());
    }

    #[test]
    fn floats_are_not_immortal() {
        assert!(!MoltObject::from_float(0.0).is_immortal());
        assert!(!MoltObject::from_float(1.0).is_immortal());
        assert!(!MoltObject::from_float(std::f64::consts::PI).is_immortal());
    }

    #[test]
    fn pointers_are_not_immortal() {
        let boxed = Box::new(42u8);
        let ptr = Box::into_raw(boxed);
        let obj = MoltObject::from_ptr(ptr);
        assert!(!obj.is_immortal());
        release_ptr(ptr);
        unsafe {
            drop(Box::from_raw(ptr));
        }
    }

    #[test]
    fn molt_is_immortal_c_abi() {
        assert_eq!(super::molt_is_immortal(MoltObject::none().bits()), 1);
        assert_eq!(
            super::molt_is_immortal(MoltObject::from_bool(true).bits()),
            1
        );
        assert_eq!(super::molt_is_immortal(MoltObject::from_int(0).bits()), 1);
        assert_eq!(super::molt_is_immortal(MoltObject::from_int(257).bits()), 0);
        assert_eq!(
            super::molt_is_immortal(MoltObject::from_float(1.0).bits()),
            0
        );
    }

    #[test]
    fn test_ptr_roundtrip() {
        let boxed = Box::new(123u8);
        let ptr = Box::into_raw(boxed);
        let obj = MoltObject::from_ptr(ptr);
        assert!(obj.is_ptr());
        assert_eq!(obj.as_ptr(), Some(ptr));
        release_ptr(ptr);
        assert_eq!(resolve_ptr(ptr.expose_provenance() as u64), None);
        // Removing registry membership does not end this allocation's lifetime.
        // Decoding an object word must remain independent of that membership.
        let recovered = obj.as_ptr().expect("live object address");
        unsafe {
            assert_eq!(recovered.read(), 123);
            recovered.write(45);
            assert_eq!(ptr.read(), 45);
            drop(Box::from_raw(ptr));
        }
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn pointer_payload_preserves_unsigned_high_half_addresses() {
        // Literal wire words are independent of the boxing helper. These are
        // numeric identity checks only: synthetic addresses are not dereferenced.
        for (bits, address) in [
            (
                box_ptr_bits(0x0000_0000_0000_0000) as u64,
                0x0000_0000_0000_0000,
            ),
            (
                box_ptr_bits(0x0000_7fff_ffff_fff8) as u64,
                0x0000_7fff_ffff_fff8,
            ),
            (
                box_ptr_bits(0x0000_8000_0000_0000) as u64,
                0x0000_8000_0000_0000,
            ),
            (
                box_ptr_bits(0x0000_fa89_0c6a_ca20) as u64,
                0x0000_fa89_0c6a_ca20,
            ),
            (
                box_ptr_bits(0x0000_ffff_ffff_fff8) as u64,
                0x0000_ffff_ffff_fff8,
            ),
        ] {
            let decoded = MoltObject::from_bits(bits).as_ptr().expect("pointer tag");
            assert_eq!(decoded.addr() as u64, address);
            let pointer = std::ptr::without_provenance_mut(address as usize);
            let boxed = MoltObject::from_ptr(pointer);
            assert_eq!(boxed.bits(), bits);
            assert_eq!(boxed.as_ptr().unwrap().addr() as u64, address);
            release_ptr(pointer);
        }
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn pointer_boxing_rejects_wide_addresses_before_aliasing() {
        for address in [
            0x0001_0000_0000_0000usize,
            0xffff_8000_0000_0000,
            usize::MAX,
        ] {
            let pointer = std::ptr::without_provenance_mut(address);
            assert!(std::panic::catch_unwind(|| MoltObject::from_ptr(pointer)).is_err());
        }
    }

    #[test]
    fn as_ptr_recovers_address_for_compiled_minted_box() {
        // Pointer words crossing the ABI need not pass through `from_ptr`.
        // A debug provenance registry miss must still decode the canonical
        // address, exactly as it does in release builds.
        reset_ptr_registry();
        let boxed = Box::new(0xABu8);
        let ptr = Box::into_raw(boxed);
        let addr = ptr.expose_provenance() as u64;
        // Build the TAG_PTR box exactly as `box_ptr_value` does in codegen,
        // bypassing `from_ptr`/`register_ptr`.
        let obj = MoltObject(box_ptr_bits(addr) as u64);
        assert!(obj.is_ptr());
        let recovered = obj.as_ptr().expect("unregistered TAG_PTR must recover");
        assert_eq!(recovered.expose_provenance() as u64, addr);
        unsafe {
            assert_eq!(recovered.read(), 0xAB);
            recovered.write(0xCD);
            assert_eq!(ptr.read(), 0xCD);
            drop(Box::from_raw(ptr));
        }
        reset_ptr_registry();
    }

    #[test]
    #[cfg(target_pointer_width = "32")]
    fn as_ptr_rejects_tagged_addresses_outside_the_target_width() {
        reset_ptr_registry();
        let malformed = u64::from(u32::MAX) + 1;
        let obj = MoltObject(box_ptr_bits(malformed) as u64);
        assert!(obj.is_ptr());
        assert_eq!(obj.as_ptr(), None);
    }

    #[test]
    fn opaque_handle_bits_registers_inline_handle() {
        reset_ptr_registry();
        let boxed = Box::new(17_u8);
        let ptr = Box::into_raw(boxed);
        let bits = opaque_handle_bits(ptr);
        let handle = MoltObject::from_bits(bits)
            .as_int()
            .expect("opaque handles are inline-int bits");
        let addr = ptr.expose_provenance() as u64;
        assert!(handle <= INLINE_INT_MAX);
        assert_eq!(resolve_ptr(addr), None);
        assert!(is_registered_ptr(ptr));
        assert_eq!(resolve_opaque_ptr(handle as u64), Some(ptr));
        assert_eq!(release_ptr(ptr), Some(handle as u64));
        assert_eq!(resolve_opaque_ptr(handle as u64), None);
        assert!(!is_registered_ptr(ptr));
        let replacement = MoltObject::from_bits(opaque_handle_bits(ptr))
            .as_int()
            .expect("replacement opaque handle must remain inline")
            as u64;
        assert_ne!(replacement, handle as u64);
        assert_eq!(resolve_opaque_ptr(handle as u64), None);
        assert_eq!(resolve_opaque_ptr(replacement), Some(ptr));
        assert_eq!(release_ptr(ptr), Some(replacement));
        unsafe {
            drop(Box::from_raw(ptr));
        }
        reset_ptr_registry();
    }

    #[test]
    fn release_ptr_removes_registered_entry() {
        reset_ptr_registry();
        let boxed = Box::new(123u8);
        let ptr = Box::into_raw(boxed);
        let addr = register_ptr(ptr);
        assert_eq!(resolve_ptr(addr), Some(ptr));

        assert_eq!(release_ptr(ptr), Some(addr));
        assert_eq!(resolve_ptr(addr), None);

        unsafe {
            drop(Box::from_raw(ptr));
        }
        reset_ptr_registry();
    }
}
