use crate::RuntimeName;
use crate::TypeNameForm;
use crate::builtins::type_names::object_type_name;
mod class_cache;
use crate::BuiltinExc;
use crate::PyToken;

pub(crate) use molt_obj_model::AttributeLookup;

pub(crate) use class_cache::ClassLookupCache;
#[cfg(test)]
mod foreign_descriptor_tests;
use crate::builtins::functions::native_callable::NativeCallableSpec;
use crate::object::ops::{dict_get_with_hash_in_place, dict_key_hash};
use std::cell::RefCell;

use molt_obj_model::{ExceptionTypedField, MoltObject};

use crate::builtins::annotations::pep649_enabled;
use crate::builtins::exceptions::{
    exception_matches_kind, exception_typed_fields_replace_internal,
    molt_exception_last_pending_attached_body,
};
use crate::{
    FIELD_OFFSET_IC_HIT_COUNT, FIELD_OFFSET_IC_MISS_COUNT, TYPE_ID_CALL_ITER, TYPE_ID_CLASSMETHOD,
    TYPE_ID_DICT, TYPE_ID_ENUMERATE, TYPE_ID_FILE_HANDLE, TYPE_ID_FILTER, TYPE_ID_FOREIGN,
    TYPE_ID_FUNCTION, TYPE_ID_GENERATOR, TYPE_ID_GLOB_ITER, TYPE_ID_ITER, TYPE_ID_MAP,
    TYPE_ID_NATIVE_DESCRIPTOR, TYPE_ID_PROPERTY, TYPE_ID_REVERSED, TYPE_ID_STATICMETHOD,
    TYPE_ID_STRING, TYPE_ID_TYPE, TYPE_ID_ZIP, alloc_dict_with_pairs, alloc_string, alloc_tuple,
    builtin_class_method_bits, builtin_classes, builtin_func_bits, call_callable0, call_callable1,
    call_callable2, call_callable3, class_bases_bits, class_bases_vec, class_dict_bits,
    class_layout_version_bits, class_mro_pinned, class_mro_view, class_name_bits, clear_exception,
    dec_ref_bits, dict_get_in_place, dict_set_in_place, exception_last_bits_noinc,
    exception_pending, inc_ref_bits, init_atomic_bits, is_builtin_class_bits, maybe_ptr_from_bits,
    module_dict_bits, molt_bound_method_new_attached_body, obj_from_bits, object_class_bits,
    object_type_id, profile_hit_unchecked, raise_exception, runtime_state, string_bytes,
    string_len, string_obj_to_owned, type_of_bits,
};

const ATTR_NAME_INLINE_CAP: usize = 32;

pub(super) enum AttrNameCacheKey {
    Inline {
        len: u8,
        bytes: [u8; ATTR_NAME_INLINE_CAP],
    },
    Heap(Vec<u8>),
}

impl AttrNameCacheKey {
    pub(super) fn new(bytes: &[u8]) -> Self {
        if bytes.len() <= ATTR_NAME_INLINE_CAP {
            let mut inline = [0u8; ATTR_NAME_INLINE_CAP];
            inline[..bytes.len()].copy_from_slice(bytes);
            Self::Inline {
                len: bytes.len() as u8,
                bytes: inline,
            }
        } else {
            Self::Heap(bytes.to_vec())
        }
    }

    pub(super) fn as_slice(&self) -> &[u8] {
        match self {
            Self::Inline { len, bytes } => &bytes[..usize::from(*len)],
            Self::Heap(bytes) => bytes.as_slice(),
        }
    }
}

#[cfg(test)]
mod descriptor_tests;

#[cfg(test)]
mod tests;

struct AttrNameCacheEntry {
    key: AttrNameCacheKey,
    bits: u64,
}

/// Direct-mapped cache with 16 slots for attribute name -> string bits.
/// Keyed by a simple hash of the byte slice.  This replaces the previous
/// single-entry cache that thrashed on every alternating attribute name
/// (e.g. `__iter__` / `__next__` in a for-loop body caused 2M+ allocs in
/// bench_sum_list).
const ATTR_NAME_CACHE_SIZE: usize = 16; // must be power of 2

struct AttrNameCache {
    slots: [Option<AttrNameCacheEntry>; ATTR_NAME_CACHE_SIZE],
}

impl AttrNameCache {
    const fn new() -> Self {
        // Work around const-init limitations: build the array element-by-element.
        const NONE: Option<AttrNameCacheEntry> = None;
        Self {
            slots: [NONE; ATTR_NAME_CACHE_SIZE],
        }
    }

    #[inline]
    fn slot_index(bytes: &[u8]) -> usize {
        // FNV-1a-inspired fast hash – only needs to spread common dunder
        // names across 16 buckets.
        let mut h: u32 = 0x811c_9dc5;
        for &b in bytes {
            h ^= b as u32;
            h = h.wrapping_mul(0x0100_0193);
        }
        (h as usize) & (ATTR_NAME_CACHE_SIZE - 1)
    }

    fn lookup(&self, bytes: &[u8]) -> Option<u64> {
        let idx = Self::slot_index(bytes);
        self.slots[idx]
            .as_ref()
            .filter(|e| e.key.as_slice() == bytes)
            .map(|e| e.bits)
    }

    fn insert(&mut self, _py: &PyToken<'_>, bytes: &[u8], bits: u64) -> Option<u64> {
        let idx = Self::slot_index(bytes);
        let previous = self.slots[idx].take().map(|entry| entry.bits);
        inc_ref_bits(_py, bits);
        self.slots[idx] = Some(AttrNameCacheEntry {
            key: AttrNameCacheKey::new(bytes),
            bits,
        });
        previous
    }

    fn take_entries(&mut self) -> [Option<AttrNameCacheEntry>; ATTR_NAME_CACHE_SIZE] {
        std::mem::replace(&mut self.slots, AttrNameCache::new().slots)
    }
}

/// Pins the initial class lookup across callbacks and cache eviction. It has
/// no lookup key: consumers must not revalidate or repeat the MRO lookup after
/// an observable callback changes the class dictionary.
pub(crate) struct DescriptorSnapshot {
    pub(crate) class_bits: u64,
    pub(crate) data_desc_bits: Option<u64>,
    pub(crate) class_attr_bits: Option<u64>,
}

impl DescriptorSnapshot {
    fn retain(
        _py: &PyToken<'_>,
        class_bits: u64,
        data_desc_bits: Option<u64>,
        class_attr_bits: Option<u64>,
    ) -> Self {
        if class_bits != 0 {
            inc_ref_bits(_py, class_bits);
        }
        if let Some(bits) = data_desc_bits
            && bits != 0
        {
            inc_ref_bits(_py, bits);
        }
        if let Some(bits) = class_attr_bits
            && bits != 0
        {
            inc_ref_bits(_py, bits);
        }
        Self {
            class_bits,
            data_desc_bits,
            class_attr_bits,
        }
    }

    pub(crate) fn release(self, _py: &PyToken<'_>) {
        if self.class_bits != 0 {
            dec_ref_bits(_py, self.class_bits);
        }
        if let Some(bits) = self.data_desc_bits
            && bits != 0
        {
            dec_ref_bits(_py, bits);
        }
        if let Some(bits) = self.class_attr_bits
            && bits != 0
        {
            dec_ref_bits(_py, bits);
        }
    }
}

// ---------------------------------------------------------------------------
// Field-offset inline cache (IC) — CPython 3.12 LOAD_ATTR_INSTANCE_VALUE
// ---------------------------------------------------------------------------
// Direct-mapped, 32-slot TLS cache keyed by (class_bits, attr_name hash).
// On hit we skip the sealed inferred-field lookup and go
// straight to a single `object_field_get_ptr_raw` call.  Invalidated via the
// global type version counter (bumped when any class __dict__ is modified).

const FIELD_OFFSET_IC_SIZE: usize = 32; // must be power of 2

#[derive(Clone, Copy)]
struct FieldOffsetICEntry {
    /// NaN-boxed class bits (identity of the type object)
    class_bits: u64,
    /// Hash of the attribute name bytes (for fast comparison)
    name_hash: u64,
    /// Global type version when this entry was populated
    type_version: u64,
    /// Cached field offset within the object's field storage
    field_offset: u32,
    /// Length of the attribute name (for collision disambiguation)
    name_len: u32,
}

impl FieldOffsetICEntry {
    const EMPTY: Self = Self {
        class_bits: 0,
        name_hash: 0,
        type_version: 0,
        field_offset: 0,
        name_len: 0,
    };
}

struct FieldOffsetIC {
    slots: [FieldOffsetICEntry; FIELD_OFFSET_IC_SIZE],
}

impl FieldOffsetIC {
    const fn new() -> Self {
        Self {
            slots: [FieldOffsetICEntry::EMPTY; FIELD_OFFSET_IC_SIZE],
        }
    }

    /// FNV-1a hash of attr name bytes — same family as `AttrNameCache::slot_index`.
    #[inline]
    fn hash_name(bytes: &[u8]) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for &b in bytes {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        h
    }

    #[inline]
    fn slot_index(class_bits: u64, name_hash: u64) -> usize {
        // Mix class identity with name hash to spread across slots.
        let mixed = class_bits.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ name_hash;
        (mixed as usize) & (FIELD_OFFSET_IC_SIZE - 1)
    }

    /// Try to look up a cached field offset.  Returns `Some(offset)` on hit.
    #[inline]
    fn lookup(&self, class_bits: u64, name_bytes: &[u8], current_version: u64) -> Option<usize> {
        let name_hash = Self::hash_name(name_bytes);
        let idx = Self::slot_index(class_bits, name_hash);
        let entry = &self.slots[idx];
        if entry.class_bits == class_bits
            && entry.name_hash == name_hash
            && entry.type_version == current_version
            && entry.name_len == name_bytes.len() as u32
        {
            Some(entry.field_offset as usize)
        } else {
            None
        }
    }

    /// Populate (or overwrite) a cache slot after a successful field-offset
    /// resolution via the sealed inferred-field projection.
    #[inline]
    fn insert(
        &mut self,
        class_bits: u64,
        name_bytes: &[u8],
        current_version: u64,
        field_offset: usize,
    ) {
        let name_hash = Self::hash_name(name_bytes);
        let idx = Self::slot_index(class_bits, name_hash);
        self.slots[idx] = FieldOffsetICEntry {
            class_bits,
            name_hash,
            type_version: current_version,
            field_offset: field_offset as u32,
            name_len: name_bytes.len() as u32,
        };
    }

    fn clear(&mut self) {
        self.slots = [FieldOffsetICEntry::EMPTY; FIELD_OFFSET_IC_SIZE];
    }
}

thread_local! {
    static ATTR_NAME_TLS: std::mem::ManuallyDrop<RefCell<AttrNameCache>> = const { std::mem::ManuallyDrop::new(RefCell::new(AttrNameCache::new())) };
    static FIELD_OFFSET_IC_TLS: RefCell<FieldOffsetIC> = const { RefCell::new(FieldOffsetIC::new()) };
}

/// Detach this thread's owned attribute-cache edges and report whether any existed.
/// The field-offset cache is non-owning and therefore does not affect the result.
pub(crate) fn clear_attr_tls_caches(_py: &PyToken<'_>) -> bool {
    crate::gil_assert();
    let attr_entries = ATTR_NAME_TLS
        .try_with(|cell| cell.borrow_mut().take_entries())
        .ok();
    let _ = FIELD_OFFSET_IC_TLS.try_with(|cell| {
        cell.borrow_mut().clear();
    });

    // Every TLS borrow is gone before a release can run Python and repopulate
    // one of these caches. The outer shutdown quiescence loop observes that
    // reentry as owned work on its next pass.
    let mut detached = false;
    if let Some(entries) = attr_entries {
        for entry in entries.into_iter().flatten() {
            detached = true;
            dec_ref_bits(_py, entry.bits);
        }
    }
    detached
}

/// Probe the field-offset IC for a cached (class, attr) -> offset mapping.
/// Returns `Some(offset)` on hit, `None` on miss.
#[inline]
pub(crate) fn field_offset_ic_lookup(
    class_bits: u64,
    attr_name_bytes: &[u8],
    current_version: u64,
) -> Option<usize> {
    FIELD_OFFSET_IC_TLS.with(|cell| {
        cell.borrow()
            .lookup(class_bits, attr_name_bytes, current_version)
    })
}

/// Populate the field-offset IC after a slow-path resolution.
#[inline]
pub(crate) fn field_offset_ic_insert(
    class_bits: u64,
    attr_name_bytes: &[u8],
    current_version: u64,
    field_offset: usize,
) {
    let _ = FIELD_OFFSET_IC_TLS.try_with(|cell| {
        cell.borrow_mut()
            .insert(class_bits, attr_name_bytes, current_version, field_offset);
    });
}

pub(crate) fn debug_last_attr_name() -> Option<String> {
    // Return the first populated slot for debugging purposes.
    ATTR_NAME_TLS
        .try_with(|cell| {
            let cache = cell.borrow();
            if let Some(entry) = cache.slots.iter().flatten().next() {
                return Some(String::from_utf8_lossy(entry.key.as_slice()).into_owned());
            }
            None
        })
        .ok()
        .flatten()
}

// Attribute APIs transport boxed values on both success and failure. Keep this
// result unsigned so raise_exception selects boxed None, never the raw signed
// status sentinel used by numeric/status APIs.
pub(crate) fn attr_error(_py: &PyToken<'_>, type_label: impl AsRef<str>, attr_name: &str) -> u64 {
    crate::gil_assert();
    let msg = format!(
        "'{}' object has no attribute '{}'",
        type_label.as_ref(),
        attr_name
    );
    raise_exception(_py, BuiltinExc::AttributeError, &msg)
}

/// CPython 3.13 added a trailing clause to the AttributeError raised when
/// SETTING (or deleting) an attribute on an object that has no `__dict__` and no
/// slot to hold it: `'X' object has no attribute 'Y' and no __dict__ for setting
/// new attributes`. The GET path keeps the bare `'X' object has no attribute
/// 'Y'` on every version, so this suffix is exclusive to the set/del-failure
/// path. Version-gate it via `runtime_target_at_least(3, 13)` so molt matches
/// CPython 3.12 (no suffix) and 3.13/3.14 (suffix) exactly.
fn setattr_no_dict_suffix(_py: &PyToken<'_>) -> &'static str {
    if crate::object::ops_sys::runtime_target_at_least(_py, 3, 13) {
        " and no __dict__ for setting new attributes"
    } else {
        ""
    }
}

/// [`attr_error_with_obj`] for the set/del-failure path: appends the
/// version-gated `and no __dict__ for setting new attributes` clause (3.13+) and
/// records the `name`/`obj` members on the raised `AttributeError`.
pub(crate) fn setattr_no_attr_error_with_obj(
    _py: &PyToken<'_>,
    type_label: impl AsRef<str>,
    attr_name: &str,
    obj_bits: u64,
) -> u64 {
    crate::gil_assert();
    let msg = format!(
        "'{}' object has no attribute '{}'{}",
        type_label.as_ref(),
        attr_name,
        setattr_no_dict_suffix(_py),
    );
    // CPython 3.13 started recording `name` and `obj` on this failure.
    if !crate::object::ops_sys::runtime_target_at_least(_py, 3, 13) {
        return raise_exception(_py, BuiltinExc::AttributeError, &msg);
    }
    attr_error_with_message_obj(_py, &msg, attr_name, obj_bits)
}

/// Raise `AttributeError(msg)` with its `name` and `obj` members recorded.
pub(crate) fn attr_error_with_message_obj(
    _py: &PyToken<'_>,
    msg: &str,
    attr_name: &str,
    obj_bits: u64,
) -> u64 {
    crate::gil_assert();
    let res = raise_exception(_py, BuiltinExc::AttributeError, msg);
    let exc_bits = exception_last_bits_noinc(_py).unwrap_or_else(|| MoltObject::none().bits());
    if !obj_from_bits(exc_bits).is_none()
        && set_attribute_error_members(_py, exc_bits, attr_name, obj_bits).is_err()
    {
        return res;
    }
    res
}

/// A required read failed with an error that Python code raised. Record the
/// object and the name on an AttributeError that has neither of them.
pub(crate) fn complete_read_error(py: &PyToken<'_>, object: u64, name: u64) {
    use molt_obj_model::ExceptionTypedField::{AttributeErrorName, AttributeErrorObject};
    let Some(error) = exception_last_bits_noinc(py) else {
        return;
    };
    let Some(ptr) = obj_from_bits(error).as_ptr() else {
        return;
    };
    let unset = |field| unsafe {
        crate::builtins::exceptions::exception_typed_field_raw_bits(ptr, field)
            .is_some_and(crate::builtins::exceptions::exception_field_is_missing)
    };
    if exception_is_attribute_error(py, error)
        && unsafe { crate::object_type_id(ptr) } == crate::TYPE_ID_EXCEPTION
        && unset(AttributeErrorName)
        && unset(AttributeErrorObject)
    {
        let fields = [(AttributeErrorName, name), (AttributeErrorObject, object)];
        if let Err(message) = exception_typed_fields_replace_internal(py, error, &fields) {
            raise_exception::<u64>(py, BuiltinExc::SystemError, message);
        }
    }
}

fn set_attribute_error_members(
    _py: &PyToken<'_>,
    exc_bits: u64,
    attr_name: &str,
    obj_bits: u64,
) -> Result<(), &'static str> {
    crate::gil_assert();
    let name_ptr = alloc_string(_py, attr_name.as_bytes());
    if name_ptr.is_null() {
        return Err("failed to allocate AttributeError.name");
    };
    let name_bits = MoltObject::from_ptr(name_ptr).bits();
    let result = exception_typed_fields_replace_internal(
        _py,
        exc_bits,
        &[
            (ExceptionTypedField::AttributeErrorName, name_bits),
            (ExceptionTypedField::AttributeErrorObject, obj_bits),
        ],
    );
    dec_ref_bits(_py, name_bits);
    result
}

pub(crate) fn attr_error_with_obj(
    _py: &PyToken<'_>,
    type_label: impl AsRef<str>,
    attr_name: &str,
    obj_bits: u64,
) -> u64 {
    crate::gil_assert();
    let msg = format!(
        "'{}' object has no attribute '{}'",
        type_label.as_ref(),
        attr_name
    );
    let res = raise_exception(_py, BuiltinExc::AttributeError, &msg);
    let exc_bits = exception_last_bits_noinc(_py).unwrap_or_else(|| MoltObject::none().bits());
    if !obj_from_bits(exc_bits).is_none()
        && set_attribute_error_members(_py, exc_bits, attr_name, obj_bits).is_err()
    {
        return res;
    }
    res
}

pub(crate) fn attr_error_with_message(_py: &PyToken<'_>, msg: &str) -> u64 {
    crate::gil_assert();
    raise_exception(_py, BuiltinExc::AttributeError, msg)
}

pub(crate) fn attr_error_with_obj_message(
    _py: &PyToken<'_>,
    msg: &str,
    attr_name: &str,
    obj_bits: u64,
) -> u64 {
    crate::gil_assert();
    let res = raise_exception(_py, BuiltinExc::AttributeError, msg);
    let exc_bits = exception_last_bits_noinc(_py).unwrap_or_else(|| MoltObject::none().bits());
    if !obj_from_bits(exc_bits).is_none()
        && set_attribute_error_members(_py, exc_bits, attr_name, obj_bits).is_err()
    {
        return res;
    }
    res
}

pub(crate) fn dynamic_attr_name_bits(_py: &PyToken<'_>, slice: &[u8]) -> Option<u64> {
    crate::gil_assert();
    if let Some(bits) = ATTR_NAME_TLS.with(|cell| cell.borrow().lookup(slice)) {
        inc_ref_bits(_py, bits);
        return Some(bits);
    }
    let ptr = alloc_string(_py, slice);
    if ptr.is_null() {
        return None;
    }
    let bits = MoltObject::from_ptr(ptr).bits();
    let previous = ATTR_NAME_TLS.with(|cell| cell.borrow_mut().insert(_py, slice, bits));
    if let Some(previous) = previous {
        dec_ref_bits(_py, previous);
    }
    Some(bits)
}

/// Release an owned temporary attribute name without disturbing raised errors.
#[inline]
pub(crate) fn release_dynamic_attr_name(py: &PyToken<'_>, bits: u64) {
    let Some(ptr) = obj_from_bits(bits).as_ptr() else {
        return;
    };
    // Interned names are immortal. Their release cannot run cleanup, so leave
    // both error channels in place and keep the caller's attached execution.
    if unsafe {
        (*crate::object::header_from_obj_ptr(ptr)).has_flag(crate::object::HEADER_FLAG_IMMORTAL)
    } {
        return;
    }
    molt_cpython_abi::api::errors::with_preserved_error(|| unsafe {
        crate::object::dec_ref_ptr(py, ptr)
    });
}

pub(crate) fn raise_attr_name_type_error(_py: &PyToken<'_>, name_bits: u64) -> u64 {
    crate::gil_assert();
    let msg = format!(
        "attribute name must be string, not '{}'",
        object_type_name(_py, TypeNameForm::TpName200, name_bits)
    );
    raise_exception(_py, BuiltinExc::TypeError, &msg)
}

pub(crate) fn exception_is_attribute_error(_py: &PyToken<'_>, exc_bits: u64) -> bool {
    crate::gil_assert();
    exception_matches_kind(_py, exc_bits, crate::BuiltinExc::AttributeError)
}

pub(crate) fn clear_attribute_error_if_pending(_py: &PyToken<'_>) -> bool {
    crate::gil_assert();
    if !exception_pending(_py) {
        return false;
    }
    let exc_bits = molt_exception_last_pending_attached_body(_py);
    let is_attr = exception_is_attribute_error(_py, exc_bits);
    if is_attr {
        clear_exception(_py);
        dec_ref_bits(_py, exc_bits);
        return true;
    }
    dec_ref_bits(_py, exc_bits);
    false
}

#[derive(Clone, Copy)]
enum ModuleLookupPolicy<'a> {
    Default,
    Normal(AttributeLookupMode<'a>),
}

impl ModuleLookupPolicy<'_> {
    /// The answer of an import that this lookup ran. Its failure is never a
    /// missing attribute, whatever its class is.
    fn imported(self, result: Result<Option<u64>, ()>) -> Result<Option<u64>, ()> {
        if let (Self::Normal(AttributeLookupMode::Optional(import_failed)), Err(())) =
            (self, &result)
        {
            import_failed.set(true);
        }
        result
    }
}

unsafe fn module_attr_lookup_impl(
    py: &PyToken<'_>,
    object: *mut u8,
    name: u64,
    policy: ModuleLookupPolicy<'_>,
) -> Result<Option<u64>, ()> {
    unsafe {
        if let Some(value) = object_attr_lookup_raw(py, object, name).into_result()? {
            return policy.imported(super::deferred::read_binding(
                py,
                module_dict_bits(object),
                name,
                value,
            ));
        }
        let Some(dictionary) = obj_from_bits(module_dict_bits(object)).as_ptr() else {
            return Ok(None);
        };
        if object_type_id(dictionary) != TYPE_ID_DICT {
            return Ok(None);
        }
        let annotations = crate::NameId::DunderAnnotations.bits(py);
        if annotations == 0 {
            return Err(());
        }
        if crate::object::ops_compare::string_storage_equal(name, annotations) {
            if let Some(value) = dict_get_in_place(py, dictionary, annotations)? {
                inc_ref_bits(py, value);
                return Ok(Some(value));
            }
            // From 3.14, a module whose body still runs does not keep the result.
            let keep = !pep649_enabled(py) || {
                let key = crate::NameId::DunderSpec.bits(py);
                if key == 0 {
                    return Err(());
                }
                match dict_get_in_place(py, dictionary, key)? {
                    None => true,
                    // The flag read can run Python that deletes `__spec__`.
                    Some(spec) => {
                        let spec = crate::builtins::exceptions::ExceptionValue::pin(py, spec);
                        !crate::builtins::platform::spec_is_initializing(
                            py,
                            spec.bits(),
                            crate::builtins::module_table::ModuleImportPolicy::CImport,
                        )
                        .map_err(|_| ())?
                    }
                }
            };
            let annotate = if pep649_enabled(py) {
                let key = crate::NameId::DunderAnnotate.bits(py);
                if key == 0 {
                    return Err(());
                }
                dict_get_in_place(py, dictionary, key)?
                    .filter(|bits| !obj_from_bits(*bits).is_none())
            } else {
                None
            };
            let result = if let Some(annotate) = annotate {
                inc_ref_bits(py, annotate);
                let result = call_callable1(py, annotate, MoltObject::from_int(1).bits());
                let failed = exception_pending(py);
                dec_ref_bits(py, annotate);
                if failed {
                    dec_ref_bits(py, result);
                    return Err(());
                }
                if !obj_from_bits(result)
                    .as_ptr()
                    .is_some_and(|ptr| object_type_id(ptr) == TYPE_ID_DICT)
                {
                    // An `__annotate__` text names no owner type.
                    crate::builtins::classes::raise_slot_result_type_error::<()>(
                        py,
                        molt_cpython_abi::slot_result::SlotResult::Annotate,
                        MoltObject::none().bits(),
                        result,
                    );
                    dec_ref_bits(py, result);
                    return Err(());
                }
                result
            } else {
                let ptr = alloc_dict_with_pairs(py, &[]);
                if ptr.is_null() {
                    return Err(());
                }
                MoltObject::from_ptr(ptr).bits()
            };
            let mut result_owner =
                crate::PtrDropGuard::new(py, obj_from_bits(result).as_ptr().unwrap());
            if keep && !dict_set_in_place(py, dictionary, annotations, result) {
                return Err(());
            }
            result_owner.release();
            return Ok(Some(result));
        }
        let annotate = crate::NameId::DunderAnnotate.bits(py);
        if annotate == 0 {
            return Err(());
        }
        if crate::object::ops_compare::string_storage_equal(name, annotate) {
            let value = dict_get_in_place(py, dictionary, annotate)?
                .unwrap_or_else(|| MoltObject::none().bits());
            inc_ref_bits(py, value);
            return Ok(Some(value));
        }
        let ModuleLookupPolicy::Normal(mode) = policy else {
            return Ok(None);
        };
        let getattr = crate::NameId::DunderGetattr.bits(py);
        if getattr == 0 {
            return Err(());
        }
        let method = if crate::object::ops_compare::string_storage_equal(name, getattr) {
            None
        } else {
            dict_get_in_place(py, dictionary, getattr)?
        }
        .map(|method| super::exceptions::ExceptionValue::pin(py, method));
        let read = match (mode, &method) {
            (AttributeLookupMode::Value | AttributeLookupMode::Method(_), None) => {
                super::deferred::ChildRead::Import
            }
            _ => super::deferred::ChildRead::Probe,
        };
        let child = super::module_table::lazy_import_policy(py).child_on_miss(
            py,
            module_dict_bits(object),
            name,
            read,
        );
        if let Some(child) = policy.imported(child)? {
            return Ok(Some(child));
        }
        if let Some(method) = method {
            let result = call_callable1(py, method.bits(), name);
            if exception_pending(py) {
                dec_ref_bits(py, result);
                return Err(());
            }
            return Ok(Some(result));
        }
        Ok(None)
    }
}

pub(crate) unsafe fn module_attr_lookup(
    _py: &PyToken<'_>,
    ptr: *mut u8,
    attr_bits: u64,
    mode: AttributeLookupMode<'_>,
) -> AttributeLookup {
    unsafe {
        AttributeLookup::from_result(module_attr_lookup_impl(
            _py,
            ptr,
            attr_bits,
            ModuleLookupPolicy::Normal(mode),
        ))
    }
}

pub(crate) unsafe fn module_attr_lookup_default(
    py: &PyToken<'_>,
    ptr: *mut u8,
    name: u64,
) -> AttributeLookup {
    unsafe {
        AttributeLookup::from_result(module_attr_lookup_impl(
            py,
            ptr,
            name,
            ModuleLookupPolicy::Default,
        ))
    }
}

pub(crate) unsafe fn instance_bits_for_call(ptr: *mut u8) -> u64 {
    MoltObject::from_ptr(ptr).bits()
}

fn weakref_callback_descriptor_bits(py: &PyToken<'_>) -> u64 {
    init_atomic_bits(
        py,
        &runtime_state(py).special_cache.weakref_callback_descriptor,
        || {
            let getter_ptr = crate::builtins::functions::alloc_runtime_function_obj(
                py,
                fn_ref!(molt_weakref_callback_get),
                2,
            );
            if getter_ptr.is_null() {
                return 0;
            }
            let getter = MoltObject::from_ptr(getter_ptr).bits();
            let Some(name) = crate::NameId::DunderCallback.owned_bits(py) else {
                dec_ref_bits(py, getter);
                return 0;
            };
            let none = MoltObject::none().bits();
            let descriptor = crate::builtins::types::alloc_native_descriptor(
                py,
                crate::builtins::types::NativeDescriptorSpec {
                    flavor: crate::builtins::types::NativeDescriptorFlavor::GetSet,
                    operation: crate::builtins::types::NativeDescriptorSelector::NoSelector,
                    owner: builtin_classes(py).reference_type,
                    name,
                    doc: none,
                    getter,
                    setter: none,
                    deleter: none,
                },
            );
            dec_ref_bits(py, name);
            dec_ref_bits(py, getter);
            if exception_pending(py) { 0 } else { descriptor }
        },
    )
}

/// Publish the native ``ReferenceType.__callback__`` descriptor into the
/// canonical builtin class dictionary after the builtin-class anchor family
/// itself has been published.
///
/// The descriptor depends on the already-published native descriptor and builtin
/// function classes, so it cannot be constructed while the class graph is
/// still being assembled.  Keeping it only as a lookup-time synthetic value
/// made ``ReferenceType.__dict__`` and static descriptor inspection disagree
/// with ordinary MRO lookup.  This post-publication step leaves one class-dict
/// authority for get, set, delete, ``dir``, and introspection.
pub(crate) fn install_weakref_callback_descriptor(_py: &PyToken<'_>) -> bool {
    let descriptor_bits = weakref_callback_descriptor_bits(_py);
    if descriptor_bits == 0 || exception_pending(_py) {
        return false;
    }
    let reference_bits = builtin_classes(_py).reference_type;
    let Some(reference_ptr) = obj_from_bits(reference_bits).as_ptr() else {
        return false;
    };
    let dict_bits = unsafe { class_dict_bits(reference_ptr) };
    let Some(dict_ptr) = obj_from_bits(dict_bits).as_ptr() else {
        return false;
    };
    if unsafe { object_type_id(dict_ptr) } != TYPE_ID_DICT {
        return false;
    }
    let Some(name_bits) = crate::NameId::DunderCallback.owned_bits(_py) else {
        return false;
    };
    let stored = unsafe { dict_set_in_place(_py, dict_ptr, name_bits, descriptor_bits) };
    dec_ref_bits(_py, name_bits);
    stored
}

/// Dictionary probing and lazy runtime declaration preparation have different
/// error contracts: CPython type MRO lookup suppresses only the former. Raw
/// namespace and super lookups still propagate their actual dictionary failure.
#[derive(Clone, Copy)]
enum ClassNamespaceFailure {
    Dictionary,
    Preparation,
}

pub(crate) unsafe fn class_namespace_lookup_raw(
    py: &PyToken<'_>,
    class: *mut u8,
    name: u64,
) -> Result<Option<u64>, ()> {
    unsafe {
        let hash = dict_key_hash(py, name).ok_or(())?;
        class_namespace_lookup_stage(py, class, name, hash).map_err(|_| ())
    }
}

/// Borrow one member of the actual declaring namespace. Native declarations
/// materialize only the requested name into that same dictionary. `hash` is
/// the name's: an MRO walk asks a name of a `str` subclass for it only once.
unsafe fn class_namespace_lookup_stage(
    py: &PyToken<'_>,
    class: *mut u8,
    name: u64,
    hash: u64,
) -> Result<Option<u64>, ClassNamespaceFailure> {
    unsafe {
        crate::gil_assert();
        // Internal name interning reports allocation failure with raw zero.
        // It is never an admitted attribute name or an ordinary absence.
        if name == 0 {
            return Err(ClassNamespaceFailure::Preparation);
        }
        let Some(dictionary) = obj_from_bits(class_dict_bits(class)).as_ptr() else {
            return Ok(None);
        };
        if object_type_id(dictionary) != TYPE_ID_DICT {
            return Ok(None);
        }
        if let Some(value) = dict_get_with_hash_in_place(py, dictionary, name, hash)
            .map_err(|()| ClassNamespaceFailure::Dictionary)?
        {
            return Ok(Some(value));
        }
        let bits = MoltObject::from_ptr(class).bits();
        let builtin_namespace = !crate::object::class_storage::class_declares(
            class,
            crate::object::class_storage::ClassDeclaration::NativeNamespacePublished,
        ) && (is_builtin_class_bits(py, bits)
            || crate::builtins::exceptions::is_builtin_exception_class_bits(py, bits));
        // Published class dictionaries already hold their declared descriptors.
        if !builtin_namespace {
            return Ok(None);
        }
        let Some(identity) = crate::NameId::from_bits(py, name) else {
            return Ok(None);
        };
        builtin_class_method_bits(py, bits, identity)
            .map_err(|()| ClassNamespaceFailure::Preparation)
    }
}

/// Native declarations are queried only by the effectful resolver. Its completed
/// result permits a subsequent observer to certify native absence as well.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum NamespacePreparation {
    Unresolved,
    Resolved,
}

/// Cache-only observation. Unknown includes a colliding callback key, native
/// namespace, unfinished MRO, or a declaration not yet physically published.
/// The real lookup remains the sole owner of callbacks and lazy publication.
pub(crate) unsafe fn class_namespace_lookup_mro_pure(
    py: &PyToken<'_>,
    class: *mut u8,
    name: u64,
    start_after: Option<u64>,
    preparation: NamespacePreparation,
) -> Option<Option<u64>> {
    use crate::object::ops::{ExactStringLookup, dict_exact_string_lookup};
    unsafe {
        // Only callback-free observations certify optional pure clients.
        // Effectful type lookup also caches callback-dependent results, as
        // CPython does, but those cannot establish an inline-cache premise.
        // do not run the effectful resolver merely to answer a cache probe.
        if start_after.is_none()
            && let Some(key) = class_cache::LookupKey::new(py, class, name)
            && let Some(value) = runtime_state(py).attributes.class_lookup.lookup(py, key)
            && value.purity == class_cache::LookupPurity::CallbackFree
        {
            return Some(value.value);
        }
        crate::object::ops_format::with_string_bytes(obj_from_bits(name), |name| {
            let mro = crate::class_mro_pinned(py, class)?;
            let hash = crate::object::ops::hash_string_bytes(py, name) as u64;
            let mut admitted = start_after.is_none();
            for &bits in mro.iter() {
                if !admitted {
                    admitted = Some(bits) == start_after;
                    continue;
                }
                let owner = obj_from_bits(bits).as_ptr()?;
                if object_type_id(owner) != TYPE_ID_TYPE {
                    return None;
                }
                let dictionary = obj_from_bits(class_dict_bits(owner)).as_ptr()?;
                if object_type_id(dictionary) != TYPE_ID_DICT {
                    return None;
                }
                match dict_exact_string_lookup(py, dictionary, name, hash) {
                    ExactStringLookup::Found(index) => {
                        return Some(Some(crate::dict_entries(dictionary)[index].value));
                    }
                    ExactStringLookup::Undecided => return None,
                    ExactStringLookup::Absent => {}
                }
                if preparation == NamespacePreparation::Unresolved
                    && (is_builtin_class_bits(py, bits)
                        || crate::builtins::exceptions::is_builtin_exception_class_bits(py, bits))
                    && !crate::object::class_storage::class_declares(
                        owner,
                        crate::object::class_storage::ClassDeclaration::NativeNamespacePublished,
                    )
                {
                    return None;
                }
            }
            Some(None)
        })
        .flatten()
    }
}

/// Raw MRO lookup returns a namespace-owned value without descriptor binding.
/// Consumers retaining it across user code must establish an owned reference.
enum MroResolution {
    Complete(Option<u64>),
    Uncacheable(Option<u64>),
    DictionaryFailure,
}

unsafe fn resolve_class_namespace_mro(
    py: &PyToken<'_>,
    class: *mut u8,
    name: u64,
) -> Result<MroResolution, ()> {
    unsafe {
        crate::gil_assert();
        // Internal name interning reports allocation failure with raw zero.
        // It is never an admitted attribute name or an ordinary absence.
        if name == 0 {
            return Err(());
        }
        let Some(hash) = dict_key_hash(py, name) else {
            crate::clear_exception(py);
            return Ok(MroResolution::DictionaryFailure);
        };
        if let Some(mro) = class_mro_pinned(py, class) {
            for bits in mro.iter() {
                let Some(owner) = obj_from_bits(*bits).as_ptr() else {
                    continue;
                };
                if object_type_id(owner) != TYPE_ID_TYPE {
                    continue;
                }
                if let Some(value) = match class_namespace_lookup_stage(py, owner, name, hash) {
                    Ok(value) => value,
                    Err(ClassNamespaceFailure::Dictionary) => {
                        // _PyType_Lookup stops the MRO and clears a probing error;
                        // instance dictionaries and lazy declaration preparation do not.
                        crate::clear_exception(py);
                        return Ok(MroResolution::DictionaryFailure);
                    }
                    Err(ClassNamespaceFailure::Preparation) => return Err(()),
                } {
                    return Ok(MroResolution::Complete(Some(value)));
                }
            }
            return Ok(MroResolution::Complete(None));
        }
        let mut current = class;
        for _ in 0..=64 {
            if let Some(value) = match class_namespace_lookup_stage(py, current, name, hash) {
                Ok(value) => value,
                Err(ClassNamespaceFailure::Dictionary) => {
                    // _PyType_Lookup stops the MRO and clears a probing error;
                    // instance dictionaries and lazy declaration preparation do not.
                    crate::clear_exception(py);
                    return Ok(MroResolution::DictionaryFailure);
                }
                Err(ClassNamespaceFailure::Preparation) => return Err(()),
            } {
                return Ok(MroResolution::Uncacheable(Some(value)));
            }
            let bases = class_bases_vec(class_bases_bits(current));
            let Some(next) = bases.first().and_then(|bits| obj_from_bits(*bits).as_ptr()) else {
                return Ok(MroResolution::Uncacheable(None));
            };
            if object_type_id(next) != TYPE_ID_TYPE || next == current {
                return Ok(MroResolution::Uncacheable(None));
            }
            current = next;
        }
        Ok(MroResolution::Uncacheable(None))
    }
}

unsafe fn cached_class_namespace_mro(
    py: &PyToken<'_>,
    class: *mut u8,
    name: u64,
) -> Result<class_cache::LookupValue, ()> {
    use class_cache::{LookupKey, LookupPurity, LookupValue};
    unsafe {
        crate::gil_assert();
        if name == 0 {
            return Err(());
        }
        let cache = &runtime_state(py).attributes.class_lookup;
        let key = LookupKey::new(py, class, name);
        if let Some(key) = key
            && let Some(value) = cache.lookup(py, key)
        {
            return Ok(value);
        }
        // The hash and equality of a name can run code that drops the class.
        let _class = molt_runtime_core::ProtectedRuntimeValue::retain(
            py.core_token(),
            MoltObject::from_ptr(class).bits(),
        );
        let (value, complete) = match resolve_class_namespace_mro(py, class, name)? {
            MroResolution::Complete(value) => (value, true),
            MroResolution::Uncacheable(value) => (value, false),
            MroResolution::DictionaryFailure => (None, false),
        };
        // Successful type lookup results, including misses reached through
        // dictionary equality, follow CPython's versioned method-cache rule.
        // A separate purity fact admits optional callback-free IC consumers.
        let purity = if complete
            && class_namespace_lookup_mro_pure(
                py,
                class,
                name,
                None,
                NamespacePreparation::Resolved,
            ) == Some(value)
        {
            LookupPurity::CallbackFree
        } else {
            LookupPurity::CallbackDependent
        };
        let result = LookupValue {
            value,
            name: crate::NameId::from_bits(py, name),
            purity,
        };
        if complete
            && let Some(key) = key
            && LookupKey::new(py, class, name) == Some(key)
        {
            cache.publish(py, key, result);
        }
        Ok(result)
    }
}

/// Raw C lookup omits the runtime's synthetic default __doc__ value.
pub(crate) unsafe fn class_namespace_lookup_mro(
    py: &PyToken<'_>,
    class: *mut u8,
    name: u64,
) -> Result<Option<u64>, ()> {
    unsafe { cached_class_namespace_mro(py, class, name).map(|result| result.value) }
}

/// Runtime class metadata has a default __doc__ value; the underlying raw
/// namespace/MRO authority stays suitable for C lookup without synthesis.
pub(crate) unsafe fn class_attr_lookup_raw_mro(
    py: &PyToken<'_>,
    class: *mut u8,
    name: u64,
) -> Result<Option<u64>, ()> {
    unsafe {
        let result = cached_class_namespace_mro(py, class, name)?;
        Ok(result.value.or_else(|| {
            (result.name == Some(crate::NameId::DunderDoc)).then(|| MoltObject::none().bits())
        }))
    }
}

/// Physical string lookup in a sealed offsets map. Sealing validated every
/// key/value pair, so the probe allocates nothing and runs no Python equality,
/// which keeps it safe for GC-adjacent physical-layout consumers. An exact
/// `str` name probes with its cached hash.
unsafe fn field_offset_in_map(
    py: &PyToken<'_>,
    offsets_bits: u64,
    attr_bits: u64,
) -> Option<usize> {
    unsafe {
        let offsets_ptr = obj_from_bits(offsets_bits).as_ptr()?;
        // Method-cache shadow checks run this on every hit: probe with the
        // name's cached hash instead of rehashing its bytes (HF-812).
        crate::object::ops::dict_get_str_borrowed(py, offsets_ptr, attr_bits)
            .and_then(|bits| obj_from_bits(bits).as_int())
            .and_then(|offset| usize::try_from(offset).ok())
    }
}

pub(crate) unsafe fn class_field_offset(
    _py: &PyToken<'_>,
    class_ptr: *mut u8,
    attr_bits: u64,
) -> Option<usize> {
    unsafe {
        crate::gil_assert();
        crate::object::class_finish_definition(_py, class_ptr).ok()?;
        field_offset_in_map(
            _py,
            crate::object::layout::class_field_offsets_bits(class_ptr),
            attr_bits,
        )
    }
}

/// Ordinary attribute fallback admits inferred storage only. Declared slots
/// execute their namespace descriptor; rebinding/deleting that descriptor does
/// not leave an independent physical-slot lookup path behind.
pub(crate) unsafe fn class_inferred_field_offset(
    py: &PyToken<'_>,
    class: *mut u8,
    name: u64,
) -> Result<Option<usize>, ()> {
    unsafe {
        crate::object::class_finish_definition(py, class)?;
        let Some(offset) = field_offset_in_map(
            py,
            crate::object::layout::class_field_offsets_bits(class),
            name,
        ) else {
            return Ok(None);
        };
        Ok(crate::object::class_layout::field_at_offset(class, offset)
            .filter(|field| field.kind.is_inferred())
            .map(|field| field.offset))
    }
}

/// Slot names are validated strings in a private immutable tuple. Compare their
/// physical text without invoking user equality or rereading __slots__.
unsafe fn slot_declaration_contains(names: u64, attr_bits: u64) -> bool {
    unsafe {
        let Some(names) = obj_from_bits(names).as_ptr() else {
            return false;
        };
        crate::object::seq_access::with_immutable_tuple_slice(names, |names| {
            names
                .iter()
                .copied()
                .any(|name| crate::object::ops_compare::string_storage_equal(name, attr_bits))
        })
        .unwrap_or(false)
    }
}

pub(crate) unsafe fn class_own_slot_field_offset(
    _py: &PyToken<'_>,
    class_ptr: *mut u8,
    attr_bits: u64,
) -> Option<usize> {
    unsafe {
        crate::gil_assert();
        if class_ptr.is_null() || object_type_id(class_ptr) != TYPE_ID_TYPE {
            return None;
        }
        let crate::object::layout::ClassSlotDeclaration::Names(names) =
            crate::object::layout::class_slot_declaration(class_ptr)
        else {
            return None;
        };
        if !slot_declaration_contains(names, attr_bits) {
            return None;
        }
        class_field_offset(_py, class_ptr, attr_bits)
    }
}

/// Probe a type slot without invoking its descriptor. Protocol admission must
/// not bind a method that is only observed when the operation executes.
pub(crate) unsafe fn has_special_method(
    py: &PyToken<'_>,
    bits: u64,
    name: crate::NameId,
) -> Result<bool, ()> {
    unsafe {
        if let Some(instance) = obj_from_bits(bits).as_ptr()
            && crate::object_type_id(instance) == crate::TYPE_ID_FOREIGN
        {
            use molt_cpython_abi::bridge::GLOBAL_BRIDGE;
            let native = std::ptr::with_exposed_provenance_mut(
                crate::object::foreign::foreign_ptr_from_obj(instance),
            );
            let name_bits = name.owned_bits(py).ok_or(())?;
            let c_name = GLOBAL_BRIDGE.handle_to_borrowed_pyobj(name_bits);
            let result = if c_name.is_null() {
                Err(molt_cpython_abi::ErrorIndicatorSet)
            } else {
                molt_cpython_abi::api::object::has_type_special(native, c_name)
            };
            let result = result.map_err(|_| {
                crate::cpython_abi_hooks::propagate_native_failure(
                    py,
                    "special-method presence lookup",
                );
            });
            molt_cpython_abi::api::errors::with_preserved_error(|| dec_ref_bits(py, name_bits));
            return result;
        }
        let Some(class) = obj_from_bits(type_of_bits(py, bits)).as_ptr() else {
            return Ok(false);
        };
        let name_bits = name.owned_bits(py).ok_or(())?;
        let present = class_attr_lookup_raw_mro(py, class, name_bits).map(|value| value.is_some());
        dec_ref_bits(py, name_bits);
        present
    }
}

/// CPython's `Py_TPFLAGS_METHOD_DESCRIPTOR`: a call can pass the receiver as
/// the first argument instead of binding.
unsafe fn is_method_descriptor(py: &PyToken<'_>, value: u64) -> bool {
    use crate::builtins::functions::native_callable::NativeCallableKind;
    let Some(pointer) = maybe_ptr_from_bits(value) else {
        return false;
    };
    unsafe {
        match object_type_id(pointer) {
            TYPE_ID_FUNCTION => NativeCallableKind::from_class(py, object_class_bits(pointer))
                .is_some_and(NativeCallableKind::is_method_descriptor),
            crate::TYPE_ID_FOREIGN => molt_cpython_abi::bridge::foreign_is_method_descriptor(
                crate::object::foreign::foreign_ptr_from_obj(pointer),
            ),
            _ => false,
        }
    }
}

/// Prepare the class member `value` for one call of a slot function. A method
/// descriptor is not bound: its call checks the receiver.
pub(crate) unsafe fn bind_slot_method(
    py: &PyToken<'_>,
    value: u64,
    owner: u64,
    receiver: u64,
    policy: DescriptorCallPolicy,
) -> Result<Option<u64>, ()> {
    unsafe {
        if !is_method_descriptor(py, value) {
            return bind_descriptor(py, value, Some(owner), Some(receiver), policy);
        }
        let callable = crate::alloc_bound_method_obj(py, value, receiver);
        if callable.is_null() {
            return Err(());
        }
        Ok(Some(MoltObject::from_ptr(callable).bits()))
    }
}

/// What the class of a receiver gives a slot function for one name.
pub(crate) enum SlotMethod {
    /// One owned callable.
    Found(u64),
    /// The class declares the name and its descriptor gives no method. The slot
    /// function of the name runs without it.
    Absent,
    /// No class declares the name, so its slot function does not run.
    Undeclared,
}

/// Special methods bypass instance attributes and use a closed runtime protocol identity.
/// `slot_lookup` states how each operation treats the descriptor it finds.
/// Found is distinct from Missing, including a descriptor result of float +0.0.
pub(crate) unsafe fn lookup_special_method(
    py: &PyToken<'_>,
    bits: u64,
    name: crate::NameId,
) -> AttributeLookup {
    match unsafe { lookup_slot_method(py, bits, name, DescriptorCallPolicy::of_slot(name)) } {
        Ok(SlotMethod::Found(method)) => AttributeLookup::Found(method),
        Ok(SlotMethod::Absent | SlotMethod::Undeclared) => AttributeLookup::Missing,
        Err(()) => AttributeLookup::Error,
    }
}

/// `lookup_special_method` for an operation that treats the two ways to have
/// no method apart. The class is read once: a descriptor can change it.
pub(crate) unsafe fn lookup_slot_method(
    py: &PyToken<'_>,
    bits: u64,
    name: crate::NameId,
    policy: DescriptorCallPolicy,
) -> Result<SlotMethod, ()> {
    unsafe {
        let modern = crate::object::ops_sys::runtime_target_at_least(py, 3, 14);
        let unbound = molt_cpython_abi::slot_lookup::calls_unbound(name, modern);
        let name = name.bits(py);
        if name == 0 {
            return Err(());
        }
        let bound = |result: Result<Option<u64>, ()>| {
            result.map(|method| method.map_or(SlotMethod::Absent, SlotMethod::Found))
        };
        let Some(instance) = obj_from_bits(bits).as_ptr() else {
            return Ok(SlotMethod::Undeclared);
        };
        if crate::object_type_id(instance) == crate::TYPE_ID_FOREIGN {
            use molt_cpython_abi::bridge::GLOBAL_BRIDGE;
            let native = std::ptr::with_exposed_provenance_mut(
                crate::object::foreign::foreign_ptr_from_obj(instance),
            );
            let c_name = GLOBAL_BRIDGE.handle_to_borrowed_pyobj(name);
            if c_name.is_null() {
                crate::cpython_abi_hooks::propagate_native_failure(
                    py,
                    "special-method name projection",
                );
                return Err(());
            }
            let found =
                molt_cpython_abi::api::object::lookup_type_callable(native, c_name, unbound);
            return match found {
                Ok(Some(method)) => {
                    let method =
                        crate::object::foreign::NativeObjectOwner::from_owned(method.into_ptr());
                    match GLOBAL_BRIDGE.molt_value_for_pyobj(method.as_ptr()) {
                        Some(result) => Ok(SlotMethod::Found(result)),
                        None => {
                            crate::cpython_abi_hooks::propagate_native_failure(
                                py,
                                "special-method result projection",
                            );
                            Err(())
                        }
                    }
                }
                Ok(None) => Ok(SlotMethod::Undeclared),
                Err(molt_cpython_abi::ErrorIndicatorSet) => {
                    crate::cpython_abi_hooks::propagate_native_failure(
                        py,
                        "special-method descriptor lookup",
                    );
                    bound(descriptor_hook_result(py, Err(()), policy))
                }
            };
        }
        let Some(class) = obj_from_bits(type_of_bits(py, bits)).as_ptr() else {
            return Ok(SlotMethod::Undeclared);
        };
        let Some(method) = class_attr_lookup_raw_mro(py, class, name)? else {
            return Ok(SlotMethod::Undeclared);
        };
        let owner = MoltObject::from_ptr(class).bits();
        bound(if unbound {
            bind_slot_method(py, method, owner, bits, policy)
        } else {
            bind_descriptor(py, method, Some(owner), Some(bits), policy)
        })
    }
}

/// Invoke an implicit type protocol without materializing a bound method.
/// Raw MRO lookup and descriptor invocation remain the shared authorities;
/// instance attributes and custom __getattribute__ do not participate.
/// Foreign receivers retain their C-API type-only lookup and binding contract.
/// The result owns a value, reports absence, or preserves the pending error.
///
/// # Safety
/// The receiver must remain owned by the caller while Python callbacks run.
pub(crate) unsafe fn invoke_special_method(
    py: &PyToken<'_>,
    receiver: u64,
    name: crate::NameId,
    args: DescriptorArguments,
) -> AttributeLookup {
    AttributeLookup::from_result((|| unsafe {
        let name_bits = name.owned_bits(py).ok_or(())?;
        let result = (|| {
            let Some(instance) = obj_from_bits(receiver).as_ptr() else {
                return Ok(None);
            };
            if object_type_id(instance) == TYPE_ID_FOREIGN {
                let Some(callable) = lookup_special_method(py, receiver, name).into_result()?
                else {
                    return Ok(None);
                };
                let result = args.call(py, callable);
                dec_ref_bits(py, callable);
                return result.map(Some);
            }
            let Some(class) = obj_from_bits(type_of_bits(py, receiver)).as_ptr() else {
                return Ok(None);
            };
            let Some(value) = class_attr_lookup_raw_mro(py, class, name_bits)? else {
                return Ok(None);
            };
            descriptor_invoke(
                py,
                value,
                class,
                Some(receiver),
                args,
                DescriptorCallPolicy::of_slot(name),
            )
        })();
        molt_cpython_abi::api::errors::with_preserved_error(|| dec_ref_bits(py, name_bits));
        result
    })())
}

/// An async slot function reports a method that is absent on the object with
/// its own text. `Missing` is left for a class without the method.
pub(crate) unsafe fn lookup_async_special_method(
    py: &PyToken<'_>,
    bits: u64,
    name: crate::NameId,
) -> AttributeLookup {
    unsafe {
        match lookup_slot_method(py, bits, name, DescriptorCallPolicy::of_slot(name)) {
            Ok(SlotMethod::Found(method)) => return AttributeLookup::Found(method),
            Ok(SlotMethod::Undeclared) => return AttributeLookup::Missing,
            Ok(SlotMethod::Absent) => {
                let class = object_type_name(py, TypeNameForm::TpName50, bits);
                let message = format!("object {class} does not have {} method", name.as_str());
                raise_exception::<()>(py, BuiltinExc::AttributeError, &message);
            }
            Err(()) => {}
        }
        AttributeLookup::Error
    }
}

pub(crate) unsafe fn is_iterator_bits(_py: &PyToken<'_>, bits: u64) -> Result<bool, ()> {
    unsafe {
        crate::gil_assert();
        let Some(ptr) = maybe_ptr_from_bits(bits) else {
            return Ok(false);
        };
        match object_type_id(ptr) {
            TYPE_ID_ITER | TYPE_ID_GENERATOR | TYPE_ID_ENUMERATE | TYPE_ID_CALL_ITER
            | TYPE_ID_REVERSED | TYPE_ID_ZIP | TYPE_ID_MAP | TYPE_ID_FILTER | TYPE_ID_GLOB_ITER
            | TYPE_ID_FILE_HANDLE => return Ok(true),
            _ => {}
        }
        has_special_method(_py, bits, crate::NameId::DunderNext)
    }
}

/// Retain the initial class lookup across callbacks in the instance tier.
/// Both a hit and a miss are a snapshot: dictionary equality cannot replace
/// the selected descriptor or cause this operation to search the MRO again.
unsafe fn with_class_descriptor_snapshot<R>(
    py: &PyToken<'_>,
    class_bits: u64,
    attr_bits: u64,
    lookup: impl FnOnce(Option<&DescriptorSnapshot>) -> Result<R, ()>,
) -> Result<R, ()> {
    unsafe {
        let snapshot = if class_bits != 0
            && let Some(class_ptr) = obj_from_bits(class_bits).as_ptr()
            && object_type_id(class_ptr) == TYPE_ID_TYPE
        {
            let Some(attr_ptr) = obj_from_bits(attr_bits).as_ptr() else {
                return lookup(None);
            };
            if object_type_id(attr_ptr) != TYPE_ID_STRING {
                return lookup(None);
            }
            let mut entry = DescriptorSnapshot::retain(py, class_bits, None, None);
            let selected = match class_attr_lookup_raw_mro(py, class_ptr, attr_bits) {
                Ok(selected) => selected,
                Err(()) => {
                    entry.release(py);
                    return Err(());
                }
            };
            if let Some(bits) = selected {
                // Pin before classification can call back and replace the owner.
                inc_ref_bits(py, bits);
                entry.class_attr_bits = Some(bits);
                let readable_data = descriptor_has_get(py, bits).and_then(|has_get| {
                    if has_get {
                        descriptor_is_data(py, bits)
                    } else {
                        Ok(false)
                    }
                });
                match readable_data {
                    Ok(true) => entry.data_desc_bits = entry.class_attr_bits.take(),
                    Ok(false) => {}
                    Err(()) => {
                        entry.release(py);
                        return Err(());
                    }
                }
            }
            Some(entry)
        } else {
            None
        };
        let result = lookup(snapshot.as_ref());
        if let Some(snapshot) = snapshot {
            snapshot.release(py);
        }
        result
    }
}

/// Special methods belong to the receiver's type, including the metaclass of
/// a class object. Never inspect the receiver's own namespace for this protocol.
unsafe fn descriptor_type_ptr(_py: &PyToken<'_>, val_bits: u64) -> Option<*mut u8> {
    unsafe {
        let ptr = obj_from_bits(type_of_bits(_py, val_bits)).as_ptr()?;
        (object_type_id(ptr) == TYPE_ID_TYPE).then_some(ptr)
    }
}

/// Query the same binding protocol used by bind_descriptor without binding or
/// consulting the descriptor instance's attributes.
pub(crate) unsafe fn descriptor_has_get(py: &PyToken<'_>, value: u64) -> Result<bool, ()> {
    unsafe {
        let Some(pointer) = maybe_ptr_from_bits(value) else {
            return Ok(false);
        };
        match object_type_id(pointer) {
            crate::TYPE_ID_FOREIGN => {
                Ok(molt_cpython_abi::bridge::molt_foreign_descriptor_has_get(
                    crate::object::foreign::foreign_ptr_from_obj(pointer),
                ))
            }
            TYPE_ID_FUNCTION => Ok(
                crate::builtins::functions::native_callable::NativeCallableKind::from_class(
                    py,
                    object_class_bits(pointer),
                )
                .is_none_or(|kind| kind.is_descriptor()),
            ),
            TYPE_ID_NATIVE_DESCRIPTOR
            | TYPE_ID_CLASSMETHOD
            | TYPE_ID_STATICMETHOD
            | TYPE_ID_PROPERTY => Ok(true),
            _ => match descriptor_type_ptr(py, value) {
                Some(owner) => {
                    Ok(
                        class_attr_lookup_raw_mro(py, owner, DescriptorHook::Get.name_bits(py))?
                            .is_some(),
                    )
                }
                None => Ok(false),
            },
        }
    }
}

pub(crate) unsafe fn descriptor_is_data(py: &PyToken<'_>, value: u64) -> Result<bool, ()> {
    unsafe {
        crate::gil_assert();
        let Some(pointer) = maybe_ptr_from_bits(value) else {
            return Ok(false);
        };
        if object_type_id(pointer) == crate::TYPE_ID_FOREIGN {
            return Ok(molt_cpython_abi::bridge::molt_foreign_descriptor_is_data(
                crate::object::foreign::foreign_ptr_from_obj(pointer),
            ));
        }
        if matches!(
            object_type_id(pointer),
            TYPE_ID_PROPERTY | TYPE_ID_NATIVE_DESCRIPTOR
        ) {
            return Ok(true);
        }
        let Some(owner) = descriptor_type_ptr(py, value) else {
            return Ok(false);
        };
        let set = crate::NameId::DunderSet.bits(py);
        let delete = crate::NameId::DunderDelete.bits(py);
        Ok(class_attr_lookup_raw_mro(py, owner, set)?.is_some()
            || class_attr_lookup_raw_mro(py, owner, delete)?.is_some())
    }
}

/// Optional normal lookup differs only in its AttributeError policy. Physical
/// storage and dictionary availability never select whether user hooks run.
/// Implicit type protocols use lookup_special_method instead.
pub(crate) fn lookup_attribute(py: &PyToken<'_>, object: u64, name: u64) -> AttributeLookup {
    let import_failed = std::cell::Cell::new(false);
    let result = crate::builtins::attributes::lookup_attribute_with_mode(
        py,
        object,
        name,
        AttributeLookupMode::Optional(&import_failed),
    );
    match result {
        AttributeLookup::Error if !import_failed.get() && clear_attribute_error_if_pending(py) => {
            AttributeLookup::Missing
        }
        result => result,
    }
}

/// Actual callable identity governs both materialized and immediate binding.
unsafe fn function_descriptor_receiver<'guard>(
    py: &'guard PyToken<'guard>,
    function_ptr: *mut u8,
    owner: Option<u64>,
    instance: Option<u64>,
) -> Result<Option<crate::builtins::functions::native_callable::NativeDescriptorReceiver<'guard>>, ()>
{
    unsafe {
        if let Some(kind) =
            crate::builtins::functions::native_callable::NativeCallableKind::from_class(
                py,
                object_class_bits(function_ptr),
            )
        {
            crate::builtins::functions::native_callable::native_descriptor_receiver(
                py,
                function_ptr,
                kind,
                crate::builtins::functions::native_callable::NativeDescriptorContext::Binding,
                owner,
                instance,
            )
        } else {
            Ok(instance.map(
                crate::builtins::functions::native_callable::NativeDescriptorReceiver::borrowed,
            ))
        }
    }
}

/// Attribute loads bind descriptors; method loads may carry an unbound function
/// and its receiver separately. Each lookup owns its stack-local output, so a
/// nested Python lookup cannot publish into the outer instruction's result.
#[derive(Clone, Copy)]
pub(crate) enum AttributeLookupMode<'a> {
    Value,
    Method(&'a std::cell::Cell<Option<u64>>),
    /// The caller accepts a miss, and takes an AttributeError as one. The cell
    /// tells it that the import of a child failed, which is never a miss.
    Optional(&'a std::cell::Cell<bool>),
}

/// Functions that method-form attribute lookup can return with a separate
/// receiver. Native descriptors still validate that receiver during CALL.
#[derive(Clone, Copy)]
pub(crate) enum MethodLoadKind {
    PythonFunction,
    NativeDescriptor,
}

impl MethodLoadKind {
    pub(crate) unsafe fn from_value(py: &PyToken<'_>, value: u64) -> Option<Self> {
        use crate::builtins::functions::native_callable::NativeCallableKind;
        unsafe {
            let function = maybe_ptr_from_bits(value)?;
            if object_type_id(function) != TYPE_ID_FUNCTION {
                return None;
            }
            match NativeCallableKind::from_class(py, object_class_bits(function)) {
                None => Some(Self::PythonFunction),
                Some(NativeCallableKind::MethodDescriptor) => Some(Self::NativeDescriptor),
                Some(_) => None,
            }
        }
    }
}

impl AttributeLookupMode<'_> {
    pub(crate) unsafe fn bind(
        self,
        py: &PyToken<'_>,
        value: u64,
        owner: Option<u64>,
        instance: Option<u64>,
        policy: DescriptorCallPolicy,
    ) -> Result<Option<u64>, ()> {
        unsafe {
            if let Self::Method(receiver) = self
                && let Some(instance) = instance
                && MethodLoadKind::from_value(py, value).is_some()
            {
                // Like _PyObject_GetMethod, leave receiver validation to CALL:
                // argument expressions run after LOAD_ATTR selects its callable.
                inc_ref_bits(py, value);
                receiver.set(Some(instance));
                return Ok(Some(value));
            }
            bind_descriptor(py, value, owner, instance, policy)
        }
    }
}

/// Bind a descriptor without suppressing its exception. Both instance and owner
/// preserve exact tagged values; None means that argument is absent. Attribute
/// fallback belongs to the complete lookup transaction, never this primitive.
pub(crate) unsafe fn descriptor_bind(
    py: &PyToken<'_>,
    value: u64,
    owner: Option<u64>,
    instance: Option<u64>,
) -> Result<Option<u64>, ()> {
    unsafe { bind_descriptor(py, value, owner, instance, DescriptorCallPolicy::Required) }
}

pub(crate) use molt_cpython_abi::slot_lookup::DescriptorCallPolicy;

fn descriptor_hook_result(
    py: &PyToken<'_>,
    result: Result<u64, ()>,
    policy: DescriptorCallPolicy,
) -> Result<Option<u64>, ()> {
    if let Ok(value) = result {
        return Ok(Some(value));
    }
    let modern = crate::object::ops_sys::runtime_target_at_least(py, 3, 14);
    let dropped = policy.drops(modern, || {
        let class = crate::builtins::exceptions::exception_class_bits(
            py,
            crate::BuiltinExc::AttributeError,
        );
        crate::builtins::exceptions::pending_exception_matches_type(py, class)
    });
    if !dropped {
        return Err(());
    }
    clear_exception(py);
    Ok(None)
}

unsafe fn bind_descriptor(
    py: &PyToken<'_>,
    value: u64,
    owner: Option<u64>,
    instance: Option<u64>,
    policy: DescriptorCallPolicy,
) -> Result<Option<u64>, ()> {
    unsafe {
        crate::gil_assert();
        let Some(pointer) = maybe_ptr_from_bits(value) else {
            inc_ref_bits(py, value);
            return Ok(Some(value));
        };
        inc_ref_bits(py, value);
        if let Some(instance) = instance {
            inc_ref_bits(py, instance);
        }
        if let Some(owner) = owner {
            inc_ref_bits(py, owner);
        }
        let result = (|| match object_type_id(pointer) {
            TYPE_ID_FUNCTION => match function_descriptor_receiver(py, pointer, owner, instance) {
                Ok(Some(receiver)) => {
                    let bound = molt_bound_method_new_attached_body(py, value, receiver.bits());
                    if obj_from_bits(bound).is_none() {
                        Err(())
                    } else {
                        Ok(Some(bound))
                    }
                }
                Ok(None) => {
                    inc_ref_bits(py, value);
                    Ok(Some(value))
                }
                Err(()) => Err(()),
            },
            TYPE_ID_NATIVE_DESCRIPTOR => {
                crate::builtins::types::native_descriptor_get(py, value, instance, owner).map(Some)
            }
            crate::TYPE_ID_FOREIGN => {
                let result = molt_cpython_abi::bridge::molt_foreign_descriptor_get(
                    crate::object::foreign::foreign_ptr_from_obj(pointer),
                    instance,
                    owner,
                );
                match result.decode() {
                    molt_cpython_abi::hooks::DecodedHandleResult::Ok(bits) => Ok(Some(bits)),
                    molt_cpython_abi::hooks::DecodedHandleResult::Missing => {
                        inc_ref_bits(py, value);
                        Ok(Some(value))
                    }
                    molt_cpython_abi::hooks::DecodedHandleResult::Error => {
                        crate::cpython_abi_hooks::propagate_native_failure(py, "native descriptor");
                        Err(())
                    }
                }
            }
            type_id => {
                if matches!(
                    type_id,
                    TYPE_ID_CLASSMETHOD | TYPE_ID_STATICMETHOD | TYPE_ID_PROPERTY
                ) && crate::builtins::types::wrappers::wrapper_uses_default_method(
                    py,
                    pointer,
                    crate::NameId::DunderGet,
                    match type_id {
                        TYPE_ID_CLASSMETHOD => fn_key!(molt_classmethod_get),
                        TYPE_ID_STATICMETHOD => fn_key!(molt_staticmethod_get),
                        _ => fn_key!(molt_property_get),
                    },
                )? {
                    return crate::builtins::types::wrappers::wrapper_get(
                        py, value, instance, owner,
                    )
                    .map(Some);
                }
                let result = call_descriptor_method(
                    py,
                    value,
                    DescriptorHook::Get,
                    DescriptorArguments::Two(
                        instance.unwrap_or_else(|| MoltObject::none().bits()),
                        owner.unwrap_or_else(|| MoltObject::none().bits()),
                    ),
                );
                match result {
                    Ok(Some(bits)) => Ok(Some(bits)),
                    Ok(None) => {
                        inc_ref_bits(py, value);
                        Ok(Some(value))
                    }
                    Err(()) => Err(()),
                }
            }
        })();
        // Apply the lookup's policy once, while the selected descriptor and
        // both receiver pins still exist. Every binding failure shares this
        // boundary, including receiver preparation and wrapper classification.
        let result = match result {
            Err(()) => descriptor_hook_result(py, Err(()), policy),
            value => value,
        };
        if let Some(owner) = owner {
            dec_ref_bits(py, owner);
        }
        if let Some(instance) = instance {
            dec_ref_bits(py, instance);
        }
        dec_ref_bits(py, value);
        result
    }
}

/// Invoke a descriptor with one explicit argument, retaining the same receiver
/// policy as `descriptor_bind` without allocating a transient bound method for
/// exact functions. Raw lookup values are borrowed; both invocation paths pin
/// the callable before user code can mutate its lookup source.
pub(crate) unsafe fn descriptor_call1(
    _py: &PyToken<'_>,
    val_bits: u64,
    owner_ptr: *mut u8,
    instance_bits: Option<u64>,
    arg_bits: u64,
) -> Result<Option<u64>, ()> {
    unsafe {
        descriptor_special_call1(
            _py,
            val_bits,
            owner_ptr,
            instance_bits,
            arg_bits,
            DescriptorCallPolicy::Required,
        )
    }
}

pub(crate) unsafe fn descriptor_special_call1(
    _py: &PyToken<'_>,
    val_bits: u64,
    owner_ptr: *mut u8,
    instance_bits: Option<u64>,
    arg_bits: u64,
    policy: DescriptorCallPolicy,
) -> Result<Option<u64>, ()> {
    unsafe {
        descriptor_invoke(
            _py,
            val_bits,
            owner_ptr,
            instance_bits,
            DescriptorArguments::One(arg_bits),
            policy,
        )
    }
}

/// Positional arguments for one immediate descriptor invocation.
#[derive(Clone, Copy)]
pub(crate) enum DescriptorArguments {
    Zero,
    One(u64),
    Two(u64, u64),
}

/// Two-argument counterpart for special methods such as __setattr__. Both
/// arities share the same callable ownership, receiver and exception policy.
pub(crate) unsafe fn descriptor_call2(
    py: &PyToken<'_>,
    value: u64,
    owner_ptr: *mut u8,
    instance: Option<u64>,
    first: u64,
    second: u64,
) -> Result<Option<u64>, ()> {
    unsafe {
        descriptor_invoke(
            py,
            value,
            owner_ptr,
            instance,
            DescriptorArguments::Two(first, second),
            DescriptorCallPolicy::Required,
        )
    }
}

impl DescriptorArguments {
    unsafe fn call(self, py: &PyToken<'_>, callable: u64) -> Result<u64, ()> {
        unsafe {
            let value = match self {
                Self::Zero => call_callable0(py, callable),
                Self::One(arg) => call_callable1(py, callable, arg),
                Self::Two(first, second) => call_callable2(py, callable, first, second),
            };
            if exception_pending(py) {
                dec_ref_bits(py, value);
                Err(())
            } else {
                Ok(value)
            }
        }
    }
    unsafe fn call_with_receiver(
        self,
        py: &PyToken<'_>,
        callable: u64,
        receiver: u64,
    ) -> Result<u64, ()> {
        unsafe {
            let value = match self {
                Self::Zero => call_callable1(py, callable, receiver),
                Self::One(arg) => call_callable2(py, callable, receiver, arg),
                Self::Two(first, second) => call_callable3(py, callable, receiver, first, second),
            };
            if exception_pending(py) {
                dec_ref_bits(py, value);
                Err(())
            } else {
                Ok(value)
            }
        }
    }
}

pub(crate) unsafe fn descriptor_invoke(
    py: &PyToken<'_>,
    value: u64,
    owner: *mut u8,
    instance: Option<u64>,
    args: DescriptorArguments,
    policy: DescriptorCallPolicy,
) -> Result<Option<u64>, ()> {
    unsafe {
        crate::gil_assert();
        if let Some(receiver) = instance
            && is_method_descriptor(py, value)
        {
            // CPython lookup_maybe_method/call_attribute leave admission
            // to CALL for METHOD_DESCRIPTOR; binding has a different error
            // protocol. Ordinary descriptor __get__ hooks still run below.
            inc_ref_bits(py, value);
            inc_ref_bits(py, receiver);
            let result = args.call_with_receiver(py, value, receiver);
            dec_ref_bits(py, receiver);
            dec_ref_bits(py, value);
            return result.map(Some);
        }
        if let Some(pointer) = maybe_ptr_from_bits(value)
            && object_type_id(pointer) == TYPE_ID_FUNCTION
        {
            inc_ref_bits(py, value);
            let result = match function_descriptor_receiver(
                py,
                pointer,
                (!owner.is_null()).then(|| MoltObject::from_ptr(owner).bits()),
                instance,
            ) {
                Ok(Some(receiver)) => {
                    inc_ref_bits(py, receiver.bits());
                    let result = args.call_with_receiver(py, value, receiver.bits());
                    dec_ref_bits(py, receiver.bits());
                    result
                }
                Ok(None) => args.call(py, value),
                Err(()) => Err(()),
            };
            dec_ref_bits(py, value);
            return result.map(Some);
        }
        let _guard = crate::state::recursion::RecursionGuard::enter_with_message(
            py,
            "maximum recursion depth exceeded while binding a descriptor",
        )
        .ok_or(())?;
        let Some(bound) = bind_descriptor(
            py,
            value,
            (!owner.is_null()).then(|| MoltObject::from_ptr(owner).bits()),
            instance,
            policy,
        )?
        else {
            return Ok(None);
        };
        let result = args.call(py, bound);
        dec_ref_bits(py, bound);
        result.map(Some)
    }
}

#[derive(Clone, Copy)]
enum DescriptorHook {
    Get,
    Set,
    Delete,
}

impl DescriptorHook {
    fn name_bits(self, py: &PyToken<'_>) -> u64 {
        match self {
            Self::Get => crate::NameId::DunderGet.bits(py),
            Self::Set => crate::NameId::DunderSet.bits(py),
            Self::Delete => crate::NameId::DunderDelete.bits(py),
        }
    }
}

/// Resolve hooks only on the descriptor's type. CPython deliberately calls
/// `__get__` raw with explicit descriptor self, but binds mutation hooks first.
/// Keep that protocol distinction here, independent of function arity or caller.
unsafe fn call_descriptor_method(
    py: &PyToken<'_>,
    descriptor: u64,
    hook: DescriptorHook,
    args: DescriptorArguments,
) -> Result<Option<u64>, ()> {
    unsafe {
        let Some(owner) = descriptor_type_ptr(py, descriptor) else {
            return Ok(None);
        };
        let owner_bits = MoltObject::from_ptr(owner).bits();
        inc_ref_bits(py, owner_bits);
        let result = match class_attr_lookup_raw_mro(py, owner, hook.name_bits(py)) {
            Ok(Some(raw)) => match hook {
                DescriptorHook::Get => {
                    inc_ref_bits(py, raw);
                    let result = args.call_with_receiver(py, raw, descriptor);
                    dec_ref_bits(py, raw);
                    result.map(Some)
                }
                DescriptorHook::Set | DescriptorHook::Delete => descriptor_invoke(
                    py,
                    raw,
                    owner,
                    Some(descriptor),
                    args,
                    DescriptorCallPolicy::Required,
                ),
            },
            Ok(None) => Ok(None),
            Err(()) => Err(()),
        };
        dec_ref_bits(py, owner_bits);
        result
    }
}

#[derive(Clone, Copy)]
pub(crate) enum DescriptorMutation {
    Set(u64),
    Delete,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DescriptorMutationOutcome {
    Applied,
    NotDescriptor,
    Error,
}

/// Execute one descriptor-owned write. Contextual attribute diagnostics stay at
/// the attribute boundary; hook lookup, callable binding and all callback pins
/// are shared by ordinary, dataclass and metaclass consumers.
pub(crate) unsafe fn descriptor_mutate(
    py: &PyToken<'_>,
    descriptor: u64,
    instance: u64,
    mutation: DescriptorMutation,
) -> DescriptorMutationOutcome {
    unsafe {
        crate::gil_assert();
        let Some(ptr) = maybe_ptr_from_bits(descriptor) else {
            return DescriptorMutationOutcome::NotDescriptor;
        };
        inc_ref_bits(py, descriptor);
        inc_ref_bits(py, instance);
        let value = match mutation {
            DescriptorMutation::Set(value) => Some(value),
            DescriptorMutation::Delete => None,
        };
        let result = (|| -> Result<bool, ()> {
            if object_type_id(ptr) == crate::TYPE_ID_FOREIGN {
                let result = molt_cpython_abi::bridge::molt_foreign_descriptor_set(
                    crate::object::foreign::foreign_ptr_from_obj(ptr),
                    instance,
                    value,
                );
                return match result.decode() {
                    molt_cpython_abi::hooks::DecodedHandleResult::Ok(bits) => {
                        crate::call::discard_owned_call_result(py, bits);
                        Ok(true)
                    }
                    molt_cpython_abi::hooks::DecodedHandleResult::Missing => Ok(false),
                    molt_cpython_abi::hooks::DecodedHandleResult::Error => {
                        crate::cpython_abi_hooks::propagate_native_failure(py, "native descriptor");
                        Err(())
                    }
                };
            }
            if object_type_id(ptr) == TYPE_ID_NATIVE_DESCRIPTOR {
                crate::builtins::types::native_descriptor_mutate(py, descriptor, instance, value)?;
                return Ok(true);
            }
            if object_type_id(ptr) == TYPE_ID_PROPERTY
                && crate::builtins::types::wrappers::wrapper_uses_default_method(
                    py,
                    ptr,
                    match mutation {
                        DescriptorMutation::Set(_) => crate::NameId::DunderSet,
                        DescriptorMutation::Delete => crate::NameId::DunderDelete,
                    },
                    match mutation {
                        DescriptorMutation::Set(_) => fn_key!(molt_property_set),
                        DescriptorMutation::Delete => fn_key!(molt_property_delete),
                    },
                )?
            {
                crate::builtins::types::wrappers::property_mutate(py, descriptor, instance, value)?;
                return Ok(true);
            }
            let (hook, args) = match mutation {
                DescriptorMutation::Set(value) => (
                    DescriptorHook::Set,
                    DescriptorArguments::Two(instance, value),
                ),
                DescriptorMutation::Delete => {
                    (DescriptorHook::Delete, DescriptorArguments::One(instance))
                }
            };
            if let Some(result) = call_descriptor_method(py, descriptor, hook, args)? {
                crate::call::discard_owned_call_result(py, result);
                return Ok(true);
            }
            if descriptor_is_data(py, descriptor)? {
                let name = match mutation {
                    DescriptorMutation::Set(_) => crate::NameId::DunderSet,
                    DescriptorMutation::Delete => crate::NameId::DunderDelete,
                };
                raise_exception::<()>(py, BuiltinExc::AttributeError, name.as_str());
                Err(())
            } else {
                Ok(false)
            }
        })();
        dec_ref_bits(py, instance);
        dec_ref_bits(py, descriptor);
        match result {
            Ok(true) => DescriptorMutationOutcome::Applied,
            Ok(false) => DescriptorMutationOutcome::NotDescriptor,
            Err(()) => DescriptorMutationOutcome::Error,
        }
    }
}

pub(crate) unsafe fn class_attr_lookup(
    py: &PyToken<'_>,
    class: *mut u8,
    owner: *mut u8,
    instance: Option<*mut u8>,
    name: u64,
) -> AttributeLookup {
    unsafe {
        crate::gil_assert();
        match class_attr_lookup_raw_mro(py, class, name) {
            Ok(Some(value)) => AttributeLookup::from_result(descriptor_bind(
                py,
                value,
                (!owner.is_null()).then(|| MoltObject::from_ptr(owner).bits()),
                instance.map(|ptr| MoltObject::from_ptr(ptr).bits()),
            )),
            Ok(None) => AttributeLookup::Missing,
            Err(()) => AttributeLookup::Error,
        }
    }
}

pub(crate) fn awaitable_await_func_bits(_py: &PyToken<'_>) -> u64 {
    builtin_func_bits(
        _py,
        NativeCallableSpec::function(&runtime_state(_py).special_cache.awaitable_await),
        fn_ref!(molt_awaitable_await),
        1,
    )
}

pub(crate) type SlotsInfo = crate::object::class_storage::ClassSlotPolicy;

/// Hot queries project the admission record directly. Only unpublished class
/// construction can lack this record; mutable namespaces and MRO scans never
/// reclassify a published class's dictionary or weakref capabilities.
pub(crate) unsafe fn class_slots_info(_py: &PyToken<'_>, class_ptr: *mut u8) -> Option<SlotsInfo> {
    unsafe {
        crate::gil_assert();
        let policy = crate::object::layout::class_slot_policy(class_ptr);
        debug_assert!(
            policy.is_some() || !crate::object::class_definition_is_finished(class_ptr),
            "published definition requires admitted slot policy",
        );
        policy
    }
}

/// Prepare owned slot provenance independently of class allocation. Dynamic
/// type construction rejects malformed declarations before a finalizing
/// metaclass can observe a new class; static sealing consumes the same authority.
pub(crate) unsafe fn prepare_class_slot_declaration(
    py: &PyToken<'_>,
    dict_ptr: *mut u8,
    class_name: u64,
    bases: &[u64],
    native: Option<crate::object::class_storage::ClassSlotPolicy>,
) -> Option<u64> {
    unsafe {
        // Base choice precedes iteration, as in type.__new__. The admission
        // context pins every candidate across callbacks from the declaration.
        let admission =
            crate::object::class_layout::prepare_slot_admission(py, bases, native).ok()?;
        inc_ref_bits(py, MoltObject::from_ptr(dict_ptr).bits());
        let _namespace_owner = crate::PtrDropGuard::new(py, dict_ptr);
        let class_name = string_obj_to_owned(obj_from_bits(class_name)).unwrap_or_default();
        let private_prefix = class_name.trim_start_matches('_').as_bytes();
        let name = crate::NameId::DunderSlots.bits(py);
        if exception_pending(py) {
            return None;
        }
        let slots = dict_get_in_place(py, dict_ptr, name);
        let slots = match slots {
            Ok(value) => value,
            Err(()) => {
                return None;
            }
        };
        if let Some(slots) = slots {
            inc_ref_bits(py, slots);
        }
        let _slots_owner = slots
            .and_then(|slots| obj_from_bits(slots).as_ptr())
            .map(|__ptr| crate::PtrDropGuard::new(py, __ptr));
        let names = if let Some(slots) = slots {
            let names = if obj_from_bits(slots)
                .as_ptr()
                .is_some_and(|ptr| object_type_id(ptr) == TYPE_ID_STRING)
            {
                inc_ref_bits(py, slots);
                vec![slots]
            } else {
                // type_new_get_slots materializes with PySequence_Tuple.
                crate::object::iterable::collect(
                    py,
                    slots,
                    crate::object::iterable::tuple_length_hint_policy(py),
                )?
            };
            Some(names)
        } else {
            None
        };
        // Keep all yielded owners alive before inspecting any item. An error
        // after a complete iteration must release every yielded value.
        let _source_owners: Vec<_> = names
            .as_ref()
            .into_iter()
            .flatten()
            .copied()
            .filter_map(|name| {
                obj_from_bits(name)
                    .as_ptr()
                    .map(|__ptr| crate::PtrDropGuard::new(py, __ptr))
            })
            .collect();
        let policy = admission.validate(py, names.as_deref()).ok()?;
        let mut exact_names = Vec::new();
        let mut exact_owners = Vec::new();
        let mut fields = 0usize;
        if let Some(names) = names {
            for name in names {
                let name = obj_from_bits(name).as_ptr().expect("validated slot string");
                let bytes = std::slice::from_raw_parts(string_bytes(name), string_len(name));
                let mut mangled = Vec::new();
                let bytes = if !private_prefix.is_empty()
                    && bytes.starts_with(b"__")
                    && !bytes.ends_with(b"__")
                    && !bytes.contains(&b'.')
                {
                    mangled.push(b'_');
                    mangled.extend_from_slice(private_prefix);
                    mangled.extend_from_slice(bytes);
                    &mangled
                } else {
                    bytes
                };
                // Namespace conflicts belong to preallocation admission. The
                // three construction metadata names are consumed by type setup.
                let known = crate::NameId::from_bytes(bytes);
                let is_storage = matches!(
                    known,
                    Some(crate::NameId::DunderDict | crate::NameId::DunderWeakref)
                );
                if !is_storage
                    && !matches!(
                        known,
                        Some(
                            crate::NameId::DunderQualname
                                | crate::NameId::DunderClasscell
                                | crate::NameId::DunderClassdictcell
                        )
                    )
                    && crate::object::ops::dict_get_str_bytes_borrowed(py, dict_ptr, bytes)
                        .is_some()
                {
                    let text = String::from_utf8_lossy(bytes);
                    raise_exception::<()>(
                        py,
                        BuiltinExc::ValueError,
                        &format!("'{text}' in __slots__ conflicts with class variable"),
                    );
                    return None;
                }
                let exact = alloc_string(py, bytes);
                if exact.is_null() {
                    return None;
                }
                exact_owners.push(crate::PtrDropGuard::new(py, exact));
                exact_names.push(MoltObject::from_ptr(exact).bits());
                if !is_storage {
                    fields += 1;
                }
            }
        }
        admission.admit_fields(py, fields).ok()?;
        let names = if slots.is_some() {
            let tuple = alloc_tuple(py, &exact_names);
            if tuple.is_null() {
                return None;
            }
            exact_owners.push(crate::PtrDropGuard::new(py, tuple));
            MoltObject::from_ptr(tuple).bits()
        } else {
            MoltObject::none().bits()
        };
        let record = alloc_tuple(
            py,
            &molt_codegen_abi::ClassSlotRecord::new(names, policy.encode()).words(),
        );
        if record.is_null() {
            None
        } else {
            Some(MoltObject::from_ptr(record).bits())
        }
    }
}

/// Consume the declaration only once, including on retry after failed sealing.
unsafe fn capture_class_slot_declaration(
    _py: &PyToken<'_>,
    class_ptr: *mut u8,
    dict_ptr: *mut u8,
) -> bool {
    use crate::object::layout::{
        ClassSlotDeclaration, class_set_slot_declaration_owned, class_slot_declaration,
    };
    unsafe {
        if !matches!(
            class_slot_declaration(class_ptr),
            ClassSlotDeclaration::Uninitialized
        ) {
            return true;
        }
        let bases = class_bases_vec(class_bases_bits(class_ptr));
        let native = crate::object::class_storage::class_native_slot_policy(class_ptr);
        let Some(declaration) = prepare_class_slot_declaration(
            _py,
            dict_ptr,
            class_name_bits(class_ptr),
            &bases,
            native,
        ) else {
            return false;
        };
        // A static constructor can expose callbacks while consuming its
        // declaration. Never publish policy for a graph changed by reentry.
        if !matches!(
            class_slot_declaration(class_ptr),
            ClassSlotDeclaration::Uninitialized
        ) || class_bases_vec(class_bases_bits(class_ptr)) != bases
        {
            dec_ref_bits(_py, declaration);
            raise_exception::<()>(
                _py,
                BuiltinExc::RuntimeError,
                "class definition changed during slot admission",
            );
            return false;
        }
        class_set_slot_declaration_owned(class_ptr, declaration);
        true
    }
}

/// Capture immutable declaration provenance before deriving a solid owner or
/// sealing concrete storage. Builtin bootstrap may capture declarations before
/// the builtin table is published; this phase never queries that table.
pub(crate) unsafe fn capture_class_slot_declaration_for_seal(
    py: &PyToken<'_>,
    class: *mut u8,
) -> bool {
    unsafe {
        let Some(namespace) = obj_from_bits(class_dict_bits(class)).as_ptr() else {
            raise_exception::<()>(
                py,
                BuiltinExc::SystemError,
                "class namespace is absent during slot capture",
            );
            return false;
        };
        if object_type_id(namespace) != TYPE_ID_DICT {
            raise_exception::<()>(
                py,
                BuiltinExc::SystemError,
                "class namespace is not a dictionary",
            );
            return false;
        }
        capture_class_slot_declaration(py, class, namespace)
    }
}

pub(crate) unsafe fn object_attr_lookup_raw(
    _py: &PyToken<'_>,
    obj_ptr: *mut u8,
    attr_bits: u64,
) -> AttributeLookup {
    unsafe { object_attr_lookup_with_policy(_py, obj_ptr, attr_bits, false) }
}

pub(crate) unsafe fn object_attr_lookup_with_policy(
    _py: &PyToken<'_>,
    obj_ptr: *mut u8,
    attr_bits: u64,
    suppress: bool,
) -> AttributeLookup {
    unsafe {
        object_attr_lookup_with_mode(
            _py,
            obj_ptr,
            attr_bits,
            suppress,
            AttributeLookupMode::Value,
        )
    }
}

pub(crate) unsafe fn object_attr_lookup_with_mode(
    _py: &PyToken<'_>,
    obj_ptr: *mut u8,
    attr_bits: u64,
    suppress: bool,
    mode: AttributeLookupMode<'_>,
) -> AttributeLookup {
    unsafe {
        AttributeLookup::from_result(object_attr_lookup_inner(
            _py,
            MoltObject::from_ptr(obj_ptr).bits(),
            obj_ptr,
            attr_bits,
            None,
            suppress,
            mode,
        ))
    }
}

/// Explicit C generic lookup replaces only the instance-dictionary tier. The
/// logical class and descriptor cache are the same authority used by ordinary
/// object.__getattribute__; physical C projection types never participate.
pub(crate) unsafe fn object_attr_lookup_with_dict(
    py: &PyToken<'_>,
    object: u64,
    name: u64,
    dictionary: u64,
    suppress: bool,
) -> AttributeLookup {
    unsafe {
        let pointer = maybe_ptr_from_bits(object).unwrap_or(std::ptr::null_mut());
        AttributeLookup::from_result(object_attr_lookup_inner(
            py,
            object,
            pointer,
            name,
            Some(dictionary),
            suppress,
            AttributeLookupMode::Value,
        ))
    }
}

// The semantic type belongs to type_of_bits, not the optional header class
// edge. Native tasks and other builtins can have a type without that edge.
unsafe fn object_attr_lookup_inner(
    _py: &PyToken<'_>,
    obj_bits: u64,
    obj_ptr: *mut u8,
    attr_bits: u64,
    dictionary: Option<u64>,
    suppress: bool,
    mode: AttributeLookupMode<'_>,
) -> Result<Option<u64>, ()> {
    unsafe {
        crate::gil_assert();
        let descriptor_policy = if suppress {
            DescriptorCallPolicy::AttributeLookup
        } else {
            DescriptorCallPolicy::Required
        };
        let class_bits = type_of_bits(_py, obj_bits);
        let result = with_class_descriptor_snapshot(_py, class_bits, attr_bits, |snapshot| {
            let class_ptr_opt = snapshot.and_then(|entry| obj_from_bits(entry.class_bits).as_ptr());
            if let Some(bits) = snapshot.and_then(|entry| entry.data_desc_bits) {
                // A data descriptor terminates lookup even when its
                // AttributeError is suppressed; the instance cannot shadow it.
                return bind_descriptor(
                    _py,
                    bits,
                    Some(type_of_bits(_py, obj_bits)),
                    Some(obj_bits),
                    descriptor_policy,
                );
            }
            // A logical class edge never grants access to inline words in a
            // fixed type object or a task's separately owned capture payload.
            let uses_inline_fields = dictionary.is_none()
                && !obj_ptr.is_null()
                && (crate::object::object_has_class_shape(obj_ptr)
                    || crate::object::native_instance::has_fields(obj_ptr));
            let mut field_offset_resolved = None;
            if let Some(class_ptr) = class_ptr_opt {
                // Field-offset IC: explicit dictionaries replace inferred storage.
                let attr_name_slice: Option<&[u8]> = obj_from_bits(attr_bits)
                    .as_ptr()
                    .filter(|&p| object_type_id(p) == TYPE_ID_STRING)
                    .map(|p| std::slice::from_raw_parts(string_bytes(p), string_len(p)));
                let current_type_version = crate::object::global_type_version();
                if uses_inline_fields
                    && let Some(name_bytes) = attr_name_slice
                    && let Some(offset) =
                        field_offset_ic_lookup(class_bits, name_bytes, current_type_version)
                {
                    profile_hit_unchecked(&FIELD_OFFSET_IC_HIT_COUNT);
                    field_offset_resolved = Some(offset);
                }
                if uses_inline_fields
                    && field_offset_resolved.is_none()
                    && let Some(offset) = class_inferred_field_offset(_py, class_ptr, attr_bits)?
                {
                    profile_hit_unchecked(&FIELD_OFFSET_IC_MISS_COUNT);
                    field_offset_resolved = Some(offset);
                    if let Some(name_bytes) = attr_name_slice {
                        field_offset_ic_insert(
                            class_bits,
                            name_bytes,
                            current_type_version,
                            offset,
                        );
                    }
                }
            }
            let instance = if let Some(dictionary) = dictionary {
                crate::object::accessors::attribute_dictionary_lookup(
                    _py, dictionary, attr_bits, suppress,
                )
            } else if !obj_ptr.is_null() {
                crate::object::accessors::instance_attribute_lookup_with_policy(
                    _py,
                    obj_ptr,
                    attr_bits,
                    field_offset_resolved,
                    suppress,
                )
            } else {
                Ok(None)
            }?;
            if instance.is_some() {
                return Ok(instance);
            }
            // Dictionary callbacks may change both the class namespace and
            // __class__. Keep the selected value, but bind to the live owner.
            match snapshot.and_then(|entry| entry.class_attr_bits) {
                Some(bits) => mode.bind(
                    _py,
                    bits,
                    Some(type_of_bits(_py, obj_bits)),
                    Some(obj_bits),
                    descriptor_policy,
                ),
                None => Ok(None),
            }
        })?;
        if result.is_some() {
            return Ok(result);
        }
        // Internal futures expose their poll adapter only after normal class
        // and dictionary lookup misses. Absence of an attached class edge is
        // a storage fact here, never evidence that the object has no type.
        if crate::async_rt::generators::is_native_poll_future_bits(obj_bits) {
            let await_name_bits = crate::NameId::DunderAwait.bits(_py);
            if crate::object::ops_compare::string_storage_equal(attr_bits, await_name_bits) {
                let func_bits = awaitable_await_func_bits(_py);
                if func_bits == 0 {
                    return Err(());
                }
                let bound = molt_bound_method_new_attached_body(_py, func_bits, obj_bits);
                return if obj_from_bits(bound).is_none() {
                    Err(())
                } else {
                    Ok(Some(bound))
                };
            }
        }
        Ok(None)
    }
}

/// Class-side resolution of a method load at a compiled method site
/// (`call/bind/method_site.rs`).
pub(crate) struct MethodIcResolution {
    pub(crate) class_bits: u64,
    pub(crate) class_version: u64,
    pub(crate) func_bits: u64,
    /// Instances of the class may carry an attribute dictionary, which may
    /// shadow the method.
    pub(crate) allows_dict: bool,
    /// The name is an inferred field of the class layout, which an instance
    /// may hold and which then shadows the method.
    pub(crate) field_shadow: bool,
}

impl MethodIcResolution {
    /// Whether an instance of this class could carry an own attribute of
    /// this name. When false, no instance can shadow the class function.
    pub(crate) fn can_shadow(&self) -> bool {
        self.allows_dict || self.field_shadow
    }
}

/// Class-side resolution for the fused method fast path (everything except the
/// per-instance shadow check). Calls `consume` while the selected class and
/// plain-function method are pinned. Resolution metadata is borrowed only for
/// that callback; it must retain any function ownership that escapes.
/// Returns `None` for shapes outside this path (non-class type, custom
/// `__getattribute__`, data descriptor, or non-function attribute).
///
/// # Safety
/// `obj_ptr` must be live; the GIL must be held.
pub(crate) unsafe fn object_method_ic_resolve<R>(
    _py: &PyToken<'_>,
    obj_ptr: *mut u8,
    attr_bits: u64,
    consume: impl FnOnce(MethodIcResolution) -> R,
) -> Result<Option<R>, ()> {
    unsafe {
        crate::gil_assert();
        if !crate::object::object_has_class_shape(obj_ptr) {
            return Ok(None);
        }
        let class_bits = object_class_bits(obj_ptr);
        if class_bits == 0 {
            return Ok(None);
        }
        let Some(class_ptr) = obj_from_bits(class_bits).as_ptr() else {
            return Ok(None);
        };
        if object_type_id(class_ptr) != TYPE_ID_TYPE {
            return Ok(None);
        }

        // Optional cache admission never executes namespace callbacks or
        // materializes lazy declarations. Unknown coordinates use one ordinary
        // lookup; a successful probe captures the plain function for this call.
        if !crate::object::class_definition_is_finished(class_ptr)
            || type_of_bits(_py, attr_bits) != builtin_classes(_py).str
        {
            return Ok(None);
        }
        let Some(getattribute) = class_namespace_lookup_mro_pure(
            _py,
            class_ptr,
            crate::NameId::DunderGetattribute.bits(_py),
            None,
            crate::builtins::attr::NamespacePreparation::Unresolved,
        ) else {
            return Ok(None);
        };
        if !crate::call::type_policy::callable_matches_runtime_symbol(
            getattribute,
            fn_key!(molt_object_getattribute),
        ) {
            return Ok(None);
        }
        let Some(Some(function)) = class_namespace_lookup_mro_pure(
            _py,
            class_ptr,
            attr_bits,
            None,
            crate::builtins::attr::NamespacePreparation::Unresolved,
        ) else {
            return Ok(None);
        };
        let Some(func_ptr) = maybe_ptr_from_bits(function) else {
            return Ok(None);
        };
        if object_type_id(func_ptr) != TYPE_ID_FUNCTION
            || crate::builtins::functions::native_callable::NativeCallableKind::from_class(
                _py,
                object_class_bits(func_ptr),
            )
            .is_some()
        {
            return Ok(None);
        }
        let class_version = class_layout_version_bits(class_ptr);
        let owner = crate::builtins::exceptions::ExceptionValue::pin(_py, function);
        let Some(slots) = class_slots_info(_py, class_ptr) else {
            return Ok(None);
        };
        let offset = field_offset_in_map(
            _py,
            crate::object::layout::class_field_offsets_bits(class_ptr),
            attr_bits,
        );
        let field_shadow = offset.is_some_and(|offset| {
            crate::object::class_layout::field_at_offset(class_ptr, offset)
                .is_some_and(|field| field.kind.is_inferred())
        });
        Ok(Some(consume(MethodIcResolution {
            class_bits,
            class_version,
            func_bits: owner.bits(),
            allows_dict: slots.allows_dict,
            field_shadow,
        })))
    }
}

/// Return one owned instance-tier hit for a captured plain method selection.
/// A shadowing callback is part of this lookup and must not be repeated by a
/// fallback. The caller either calls this value or consumes its captured method.
/// Class-shaped instances use the class layout's inferred offsets.
pub(crate) unsafe fn object_instance_attribute(
    py: &PyToken<'_>,
    object: *mut u8,
    class: *mut u8,
    name: u64,
) -> Result<Option<u64>, ()> {
    unsafe {
        let offset = class_inferred_field_offset(py, class, name)?;
        crate::object::accessors::instance_attribute_lookup(py, object, name, offset)
    }
}

/// Resolution outcome for the per-site super-method inline cache.
pub(crate) struct SuperIcResolution {
    /// `type(self)` — the IC key class (super resolution depends on the runtime
    /// type of the instance, not the defining class alone).
    pub(crate) self_class_bits: u64,
    pub(crate) self_class_version: u64,
    pub(crate) func_bits: u64,
}

/// One raw super selection over the receiver MRO strictly after the start
/// class. The selected namespace value is retained before the MRO pin retires.
/// Unlike ordinary class lookup this never restarts from a declaring class.
unsafe fn super_attribute_owned(
    py: &PyToken<'_>,
    start: u64,
    receiver_class: u64,
    name: u64,
) -> Result<Option<(u64, u64)>, ()> {
    unsafe {
        let Some(class) = obj_from_bits(receiver_class).as_ptr() else {
            return Ok(None);
        };
        if object_type_id(class) != TYPE_ID_TYPE {
            return Ok(None);
        }
        let mro = class_mro_view(py, class);
        let mut after_start = false;
        for declaring in mro.iter().copied() {
            if !after_start {
                after_start = declaring == start;
                continue;
            }
            let Some(owner) = obj_from_bits(declaring).as_ptr() else {
                continue;
            };
            if object_type_id(owner) != TYPE_ID_TYPE {
                continue;
            }
            if let Some(value) = class_namespace_lookup_raw(py, owner, name)? {
                inc_ref_bits(py, value);
                return Ok(Some((declaring, value)));
            }
        }
        Ok(None)
    }
}

/// Normal super lookup delegates first; a clean miss and __class__ inspect the
/// proxy itself. Explicit object/C-generic lookup never enters this protocol.
pub(crate) unsafe fn super_attr_lookup(
    py: &PyToken<'_>,
    proxy: *mut u8,
    name: u64,
) -> AttributeLookup {
    AttributeLookup::from_result((|| unsafe {
        let names_class = crate::NameId::from_bits(py, name) == Some(crate::NameId::DunderClass);
        let receiver = crate::super_obj_bits(proxy);
        let receiver_class = crate::object::layout::super_receiver_class_bits(proxy);
        if !names_class
            && let Some((_, selected)) =
                super_attribute_owned(py, crate::super_type_bits(proxy), receiver_class, name)?
        {
            let instance = (receiver != receiver_class).then_some(receiver);
            let bound = descriptor_bind(py, selected, Some(receiver_class), instance);
            dec_ref_bits(py, selected);
            return bound;
        }
        object_attr_lookup_with_policy(py, proxy, name, false).into_result()
    })())
}

/// Optimized super calls consume the same MRO-suffix selection as materialized
/// proxies. Only plain Python instance methods qualify. The returned function is OWNED
/// until the call-site cache pins it or rejects the selection.
///
/// # Safety
/// All inputs must be live and the GIL held.
pub(crate) unsafe fn super_resolve_method_unbound(
    py: &PyToken<'_>,
    start_class_bits: u64,
    self_bits: u64,
    attr_bits: u64,
) -> Result<Option<SuperIcResolution>, ()> {
    unsafe {
        crate::gil_assert();
        let Some(self_ptr) = maybe_ptr_from_bits(self_bits) else {
            return Ok(None);
        };
        if object_type_id(self_ptr) == TYPE_ID_TYPE
            || crate::object::ops_format::with_string_bytes(
                obj_from_bits(attr_bits),
                crate::NameId::from_bytes,
            )
            .flatten()
                == Some(crate::NameId::DunderClass)
        {
            return Ok(None);
        }
        let obj_type_bits = type_of_bits(py, self_bits);
        let Some(obj_type_ptr) = obj_from_bits(obj_type_bits).as_ptr() else {
            return Ok(None);
        };
        if object_type_id(obj_type_ptr) != TYPE_ID_TYPE {
            return Ok(None);
        }
        if type_of_bits(py, attr_bits) != builtin_classes(py).str {
            return Ok(None);
        }
        let self_class_version = class_layout_version_bits(obj_type_ptr);
        let Some(Some(value)) = class_namespace_lookup_mro_pure(
            py,
            obj_type_ptr,
            attr_bits,
            Some(start_class_bits),
            crate::builtins::attr::NamespacePreparation::Unresolved,
        ) else {
            return Ok(None);
        };
        inc_ref_bits(py, value);
        let eligible = obj_from_bits(value).as_ptr().is_some_and(|ptr| {
            object_type_id(ptr) == TYPE_ID_FUNCTION
                && crate::builtins::functions::native_callable::NativeCallableKind::from_class(
                    py,
                    object_class_bits(ptr),
                )
                .is_none()
                && matches!(
                    function_descriptor_receiver(py, ptr, Some(obj_type_bits), Some(self_bits)),
                    Ok(Some(admitted)) if admitted.bits() == self_bits
                )
        });
        if !eligible {
            dec_ref_bits(py, value);
            return Ok(None);
        }
        Ok(Some(SuperIcResolution {
            self_class_bits: obj_type_bits,
            self_class_version,
            func_bits: value,
        }))
    }
}
