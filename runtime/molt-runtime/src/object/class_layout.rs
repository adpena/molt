//! Managed layout ancestry and sealed concrete field storage.
//!
//! Base admission follows one derived solid owner. A sealed class then owns one
//! immutable record: its attribute-offset projection and typed physical rows.
//! Neither consumers nor GC reconstruct offsets from ancestors or namespaces.

use super::class_storage::{ClassDeclaration, class_declares};
use super::layout::{ClassSlotDeclaration, class_slot_declaration};
use crate::BuiltinExc;
use crate::TypeNameForm;
use crate::builtins::type_names::{class_type_name, object_type_name};
use crate::object::native_base::{BaseRefusal, BaseStorage};
use crate::object::ops_compare::string_storage_equal;
use crate::*;
use molt_codegen_abi::SEQUENCE_STORAGE_WORD_BYTES;
use molt_codegen_abi::{
    CLASS_FIELD_RECORD_WORDS, CLASS_FIELD_ROW_WORDS, CLASS_INTRINSIC_SCALAR_OFFSET,
    ClassFieldRecordSlot, ClassFieldRowSlot, class_field_record, class_field_row,
};
use std::collections::{HashMap, HashSet};

molt_codegen_abi::define_class_field_kinds!();

impl ClassFieldKind {
    pub(crate) fn is_declared_slot(self) -> bool {
        self == Self::DeclaredSlot
    }

    pub(crate) fn is_intrinsic(self) -> bool {
        matches!(self, Self::Intrinsic(_))
    }

    pub(crate) fn is_inferred(self) -> bool {
        self == Self::Inferred
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ClassField {
    pub(crate) name: u64,
    pub(crate) offset: usize,
    pub(crate) kind: ClassFieldKind,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) struct NativeLayout {
    pub(crate) type_id: u32,
    pub(crate) shape: super::ObjectShapeId,
    pub(crate) exception: molt_obj_model::ExceptionLayoutRoot,
}

impl NativeLayout {
    const PLAIN: Self = Self {
        type_id: TYPE_ID_OBJECT,
        shape: super::ObjectShapeId::Plain,
        exception: molt_obj_model::ExceptionLayoutRoot::Base,
    };

    pub(crate) fn inherited(best: Option<BestBase>) -> Self {
        best.map_or(Self::PLAIN, |base| base.native)
    }

    unsafe fn of(class: *mut u8) -> Self {
        unsafe {
            if object_type_id(class) != TYPE_ID_TYPE {
                // An admitted C type: its instances are C objects.
                return Self {
                    type_id: TYPE_ID_FOREIGN,
                    ..Self::PLAIN
                };
            }
            Self {
                type_id: super::class_instance_type_id(class),
                shape: super::class_instance_shape_id(class),
                exception: super::class_exception_layout_root(class),
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct BestBase {
    pub(crate) direct: u64,
    pub(crate) owner: u64,
    pub(crate) native: NativeLayout,
}

/// Construction-time view of the selected direct base and secondary policy.
/// Pins outlive arbitrary __slots__ iteration; no descendant registry is kept.
pub(crate) struct SlotAdmission<'guard> {
    base: Option<BestBase>,
    inherited: super::class_storage::ClassSlotPolicy,
    secondary: super::class_storage::ClassSlotPolicy,
    native: Option<super::class_storage::ClassSlotPolicy>,
    _pins: Vec<crate::PtrDropGuard<'guard>>,
}

/// Admit a base and keep it alive while Python code can run.
unsafe fn pin_base<'guard>(
    py: &'guard PyToken<'guard>,
    base: u64,
) -> Result<crate::PtrDropGuard<'guard>, ()> {
    unsafe {
        BaseStorage::admit(py, base).map_err(|why| why.raise(py))?;
        inc_ref_bits(py, base);
        Ok(crate::PtrDropGuard::new(py, crate::ptr_from_bits(base)))
    }
}

/// The capabilities of one base: the sealed record of a managed class, or the
/// live type of a C one.
unsafe fn base_slot_policy(
    py: &PyToken<'_>,
    base: u64,
) -> Result<Option<super::class_storage::ClassSlotPolicy>, ()> {
    unsafe {
        let base = BaseStorage::admit(py, base).map_err(|why| why.raise(py))?;
        Ok(base.slot_policy())
    }
}

pub(crate) unsafe fn prepare_slot_admission<'guard>(
    py: &'guard PyToken<'guard>,
    bases: &[u64],
    native: Option<super::class_storage::ClassSlotPolicy>,
) -> Result<SlotAdmission<'guard>, ()> {
    unsafe {
        let mut pins = Vec::with_capacity(bases.len());
        for &base in bases {
            pins.push(pin_base(py, base)?);
        }
        let best = select_best_base(py, bases)?;
        let policy = |base| {
            base_slot_policy(py, base)?.ok_or_else(|| {
                raise_exception::<()>(py, BuiltinExc::TypeError, "base has no live slot policy");
            })
        };
        let inherited = match best {
            Some(base) => policy(base.direct)?,
            None => super::class_storage::ClassSlotPolicy::default(),
        };
        let mut secondary = super::class_storage::ClassSlotPolicy::default();
        for &base in bases {
            if best.is_some_and(|best| best.direct == base) {
                continue;
            }
            let policy = policy(base)?;
            secondary.allows_dict |= policy.allows_dict;
            secondary.allows_weakref |= policy.allows_weakref;
        }
        Ok(SlotAdmission {
            base: best,
            inherited,
            secondary,
            native,
            _pins: pins,
        })
    }
}

impl<'guard> SlotAdmission<'guard> {
    /// CPython type_new_slots: materialization precedes this function, then
    /// special names are visited in declaration order. Ordinary duplicate
    /// names remain valid. Before 3.15 a variable-size base refuses any
    /// nonempty `__slots__` first and never adds a weakref slot; from 3.15 its
    /// managed `__dict__` and `__weakref__` live outside the item storage, and
    /// `admit_fields` refuses the remaining members after the namespace check.
    pub(crate) unsafe fn validate(
        &self,
        py: &'guard PyToken<'guard>,
        names: Option<&[u64]>,
    ) -> Result<super::class_storage::ClassSlotPolicy, ()> {
        unsafe {
            let managed_variable = crate::object::ops_sys::runtime_target_at_least(py, 3, 15);
            let may_add_dict = !self.inherited.allows_dict;
            let may_add_weak = !self.inherited.allows_weakref
                && (managed_variable || !self.inherited.variable_sized);
            let mut add_dict = false;
            let mut add_weak = false;
            if let Some(names) = names {
                if !managed_variable && !names.is_empty() && self.inherited.variable_sized {
                    let base = self.base.expect("variable layout has a base");
                    let name = class_type_name(py, TypeNameForm::TpName, base.direct);
                    raise_exception::<()>(
                        py,
                        BuiltinExc::TypeError,
                        &format!("nonempty __slots__ not supported for subtype of '{name}'"),
                    );
                    return Err(());
                }
                for &name in names {
                    let Some(ptr) = obj_from_bits(name)
                        .as_ptr()
                        .filter(|&ptr| object_type_id(ptr) == TYPE_ID_STRING)
                    else {
                        raise_exception::<()>(
                            py,
                            BuiltinExc::TypeError,
                            &format!(
                                "__slots__ items must be strings, not '{}'",
                                object_type_name(py, TypeNameForm::TpName200, name),
                            ),
                        );
                        return Err(());
                    };
                    let bytes = std::slice::from_raw_parts(string_bytes(ptr), string_len(ptr));
                    if !super::ops_string::is_identifier_bytes(py, bytes) {
                        raise_exception::<()>(
                            py,
                            BuiltinExc::TypeError,
                            "__slots__ must be identifiers",
                        );
                        return Err(());
                    }
                    let name = NameId::from_bytes(bytes);
                    if name == Some(NameId::DunderDict) {
                        if !may_add_dict || add_dict {
                            raise_exception::<()>(
                                py,
                                BuiltinExc::TypeError,
                                "__dict__ slot disallowed: we already got one",
                            );
                            return Err(());
                        }
                        add_dict = true;
                    }
                    if name == Some(NameId::DunderWeakref) {
                        if !may_add_weak || add_weak {
                            raise_exception::<()>(
                                py,
                                BuiltinExc::TypeError,
                                "__weakref__ slot disallowed: we already got one",
                            );
                            return Err(());
                        }
                        add_weak = true;
                    }
                }
                add_dict |= may_add_dict && self.secondary.allows_dict;
                add_weak |= may_add_weak && self.secondary.allows_weakref;
            } else if self.native.is_none() {
                // Without `__slots__`, only a fixed-size instance gains a
                // weakref slot (every target version).
                add_dict = may_add_dict;
                add_weak = may_add_weak && !self.inherited.variable_sized;
            }
            let native = self.native.unwrap_or_default();
            Ok(super::class_storage::ClassSlotPolicy {
                allows_dict: self.inherited.allows_dict || native.allows_dict || add_dict,
                allows_weakref: self.inherited.allows_weakref || native.allows_weakref || add_weak,
                variable_sized: self.inherited.variable_sized || native.variable_sized,
            })
        }
    }

    /// CPython 3.15 type_new_descriptors: `fields` member slots remain after
    /// `__dict__` and `__weakref__` leave the declaration. A variable-size base
    /// stores no member beside its items unless it is a tuple subclass, whose
    /// members follow the items. Earlier targets refused in `validate`.
    pub(crate) unsafe fn admit_fields(
        &self,
        py: &'guard PyToken<'guard>,
        fields: usize,
    ) -> Result<(), ()> {
        if fields == 0
            || !self.inherited.variable_sized
            || !crate::object::ops_sys::runtime_target_at_least(py, 3, 15)
        {
            return Ok(());
        }
        let base = self.base.expect("variable layout has a base");
        if unsafe { is_real_subtype(py, base.direct, builtin_classes(py).tuple) } {
            return Ok(());
        }
        let name = class_type_name(py, TypeNameForm::TpName, base.direct);
        raise_exception::<()>(
            py,
            BuiltinExc::TypeError,
            &format!("arbitrary __slots__ not supported for subtype of '{name}'"),
        );
        Err(())
    }
}

/// The runtime's one `__dict__` or `__weakref__` getset declared on `object`
/// (CPython 3.15 `type_new_descriptors`), borrowed from the special cache; 0
/// with an exception pending when allocation fails. Its accessors check the
/// receiver's own capability, since `object` admits every receiver.
fn shared_instance_descriptor_bits(
    py: &PyToken<'_>,
    flavor: super::layout::NativeDescriptorFlavor,
) -> u64 {
    let cache = &runtime_state(py).special_cache;
    let (slot, name) = match flavor {
        super::layout::NativeDescriptorFlavor::InstanceDictionary => {
            (&cache.instance_dict_descriptor, crate::NameId::DunderDict)
        }
        super::layout::NativeDescriptorFlavor::InstanceWeakref => (
            &cache.instance_weakref_descriptor,
            crate::NameId::DunderWeakref,
        ),
        _ => unreachable!("only instance capabilities share an object getset"),
    };
    init_atomic_bits(py, slot, || {
        let Some(name) = name.owned_bits(py) else {
            return 0;
        };
        let none = MoltObject::none().bits();
        let descriptor = crate::builtins::types::alloc_native_descriptor(
            py,
            crate::builtins::types::NativeDescriptorSpec {
                flavor,
                operation: crate::builtins::types::NativeDescriptorSelector::NoSelector,
                owner: builtin_classes(py).object,
                name,
                doc: none,
                getter: none,
                setter: none,
                deleter: none,
            },
        );
        dec_ref_bits(py, name);
        if exception_pending(py) { 0 } else { descriptor }
    })
}

/// Borrow a real class's C view without invoking Python identity hooks. A
/// foreign wrapper is not a managed class layout: its native metatype owns
/// class admission, including metaclasses derived from `type`.
pub(crate) unsafe fn real_class_view(
    bits: u64,
) -> Result<Option<*mut molt_cpython_abi::abi_types::PyTypeObject>, ()> {
    unsafe {
        let Some(object) = obj_from_bits(bits).as_ptr() else {
            return Ok(None);
        };
        let value = match object_type_id(object) {
            TYPE_ID_TYPE => molt_cpython_abi::bridge::GLOBAL_BRIDGE.handle_to_borrowed_pyobj(bits),
            TYPE_ID_FOREIGN => {
                std::ptr::with_exposed_provenance_mut(super::foreign::foreign_ptr_from_obj(object))
            }
            _ => return Ok(None),
        };
        // A failed projection is not a negative class relation. Admission
        // callers retain the original error; pure inquiries suppress it.
        if value.is_null() {
            return Err(());
        }
        if molt_cpython_abi::api::typeobj::PyType_Check(value) == 0 {
            return Ok(None);
        }
        Ok(Some(value.cast()))
    }
}

/// Return one owned reference to the object's actual Python type. Foreign
/// values read the live native type on every call: their wrapper owns the C
/// object, not a cached managed class edge. No Python identity hooks run.
pub(crate) unsafe fn real_type_bits(py: &PyToken<'_>, instance: u64) -> Result<u64, ()> {
    unsafe {
        if let Some(class) = native_type_view(instance)? {
            return molt_cpython_abi::bridge::GLOBAL_BRIDGE
                .molt_value_for_pyobj(class.cast())
                .ok_or(());
        }
        let class = type_of_bits(py, instance);
        if class == 0 {
            return Err(());
        }
        inc_ref_bits(py, class);
        Ok(class)
    }
}

unsafe fn foreign_value_view(bits: u64) -> Option<*mut molt_cpython_abi::abi_types::PyObject> {
    unsafe {
        let object = obj_from_bits(bits).as_ptr()?;
        (object_type_id(object) == TYPE_ID_FOREIGN).then(|| {
            std::ptr::with_exposed_provenance_mut(super::foreign::foreign_ptr_from_obj(object))
        })
    }
}

/// Borrow the live native type while the caller keeps the instance and GIL.
/// Predicates compare this view directly; only an escaping Python type result
/// acquires an owned runtime wrapper through real_type_bits.
unsafe fn native_type_view(
    bits: u64,
) -> Result<Option<*mut molt_cpython_abi::abi_types::PyTypeObject>, ()> {
    unsafe {
        let Some(value) = foreign_value_view(bits) else {
            return Ok(None);
        };
        let class = molt_cpython_abi::bridge::molt_capi_semantic_type(value);
        if class.is_null() {
            Err(())
        } else {
            Ok(Some(class))
        }
    }
}

/// Structural membership borrows the class-owned immutable MRO under the GIL.
/// No callback, owner release or borrowed result can escape this scalar query.
unsafe fn managed_subtype_relation(py: &PyToken<'_>, subtype: u64, base: u64) -> Option<bool> {
    crate::gil_assert();
    unsafe {
        let (Some(class), Some(base_ptr)) = (
            obj_from_bits(subtype).as_ptr(),
            obj_from_bits(base).as_ptr(),
        ) else {
            return Some(false);
        };
        if object_type_id(class) != TYPE_ID_TYPE
            || !matches!(object_type_id(base_ptr), TYPE_ID_TYPE | TYPE_ID_FOREIGN)
        {
            return None;
        }
        // The MRO holds the wrapper of each C type in it, so a wrapper has one
        // identity while such a class lives.
        if subtype == base {
            return Some(true);
        }
        if let Some(mro) = obj_from_bits(class_mro_bits(class)).as_ptr()
            && let Some(matches) =
                super::seq_access::with_immutable_tuple_slice(mro, |items| items.contains(&base))
        {
            return Some(matches);
        }
        // Unpublished/bootstrap classes retain the canonical ancestry walk.
        Some(class_mro_view(py, class).contains(&base))
    }
}

/// Structural inheritance shared by layout admission, descriptors and exception
/// matching. Managed pairs use their existing MRO without C projection; mixed
/// pairs use the canonical C type relation. Neither lane consults `__class__`
/// or metaclass instance/subclass hooks.
/// Failure leaves the projection error available to the admission caller.
pub(crate) unsafe fn try_is_real_subtype(
    py: &PyToken<'_>,
    subtype: u64,
    base: u64,
) -> Result<bool, ()> {
    unsafe {
        if let Some(result) = managed_subtype_relation(py, subtype, base) {
            return Ok(result);
        }
        let Some(class) = real_class_view(subtype)? else {
            return Ok(false);
        };
        let Some(base) = real_class_view(base)? else {
            return Ok(false);
        };
        Ok(molt_cpython_abi::api::typeobj::PyType_IsSubtype(class, base) != 0)
    }
}

/// A structural inquiry is error-neutral, including failed mixed projections.
/// Both independent incoming channels retain their exact state.
pub(crate) unsafe fn is_real_subtype(py: &PyToken<'_>, subtype: u64, base: u64) -> bool {
    if let Some(result) = unsafe { managed_subtype_relation(py, subtype, base) } {
        return result;
    }
    molt_cpython_abi::api::errors::with_preserved_error(|| unsafe {
        try_is_real_subtype(py, subtype, base).unwrap_or(false)
    })
}

/// Test a receiver's actual class without manufacturing a managed class edge
/// for a C-owned object or confusing its wrapper storage tag with Python type.
/// This establishes inheritance only; field access must also admit its layout.
pub(crate) unsafe fn try_is_real_instance(
    py: &PyToken<'_>,
    instance: u64,
    base: u64,
) -> Result<bool, ()> {
    unsafe {
        let Some(class) = native_type_view(instance)? else {
            return try_is_real_subtype(py, type_of_bits(py, instance), base);
        };
        let Some(base) = real_class_view(base)? else {
            return Ok(false);
        };
        Ok(molt_cpython_abi::api::typeobj::PyType_IsSubtype(class, base) != 0)
    }
}

pub(crate) unsafe fn is_real_instance(py: &PyToken<'_>, instance: u64, base: u64) -> bool {
    if unsafe { foreign_value_view(instance).is_none() } {
        return unsafe { is_real_subtype(py, type_of_bits(py, instance), base) };
    }
    molt_cpython_abi::api::errors::with_preserved_error(|| unsafe {
        try_is_real_instance(py, instance, base).unwrap_or(false)
    })
}

/// Dictionary/weakref declarations are policy, not additional physical slots.
unsafe fn is_storage_slot(name: u64) -> bool {
    unsafe {
        let ptr = obj_from_bits(name).as_ptr().expect("validated slot name");
        let text = std::slice::from_raw_parts(string_bytes(ptr), string_len(ptr));
        !matches!(
            NameId::from_bytes(text),
            Some(NameId::DunderDict | NameId::DunderWeakref)
        )
    }
}

unsafe fn introduces_slots(py: &PyToken<'_>, class: *mut u8) -> Result<bool, ()> {
    unsafe {
        if !crate::builtins::attr::capture_class_slot_declaration_for_seal(py, class) {
            return Err(());
        }
        match class_slot_declaration(class) {
            ClassSlotDeclaration::Names(names) => {
                let names = obj_from_bits(names).as_ptr().expect("captured slot tuple");
                Ok(
                    super::seq_access::with_immutable_tuple_slice(names, |names| {
                        names.iter().copied().any(|name| is_storage_slot(name))
                    })
                    .expect("captured slot tuple"),
                )
            }
            ClassSlotDeclaration::Absent => Ok(false),
            ClassSlotDeclaration::Uninitialized => unreachable!("slot capture did not publish"),
        }
    }
}

#[derive(Default)]
struct BaseSelection {
    owners: HashMap<u64, u64>,
    active: HashSet<u64>,
}

impl BaseSelection {
    unsafe fn solid_owner(&mut self, py: &PyToken<'_>, bits: u64) -> Result<u64, ()> {
        unsafe {
            if let Some(&owner) = self.owners.get(&bits) {
                return Ok(owner);
            }
            if !self.active.insert(bits) {
                raise_exception::<()>(
                    py,
                    BuiltinExc::TypeError,
                    "a __bases__ item causes an inheritance cycle",
                );
                return Err(());
            }
            let admitted = BaseStorage::admit(py, bits).map_err(|why| why.raise(py))?;
            let class = match admitted {
                BaseStorage::Managed(class) => class,
                BaseStorage::Native(view) => {
                    let owner =
                        super::native_base::solid_owner(py, view).map_err(|why| why.raise(py))?;
                    self.active.remove(&bits);
                    self.owners.insert(bits, owner);
                    return Ok(owner);
                }
            };
            inc_ref_bits(py, bits);
            let _class_owner = crate::PtrDropGuard::new(py, class);
            let has_slots = introduces_slots(py, class)?;
            let bases = class_bases_vec(class_bases_bits(class));
            let best = self.select(py, &bases)?;
            let owner = if has_slots || class_declares(class, ClassDeclaration::NativeState) {
                bits
            } else {
                best.map_or(bits, |base| base.owner)
            };
            self.active.remove(&bits);
            self.owners.insert(bits, owner);
            Ok(owner)
        }
    }

    unsafe fn select(&mut self, py: &PyToken<'_>, bases: &[u64]) -> Result<Option<BestBase>, ()> {
        unsafe {
            // Slot declaration capture can iterate Python. Keep every candidate
            // alive before any capture can reenter a mutable construction graph.
            let mut pins = Vec::with_capacity(bases.len());
            for &bits in bases {
                pins.push(pin_base(py, bits)?);
            }
            let mut best: Option<BestBase> = None;
            for &direct in bases {
                let class = obj_from_bits(direct).as_ptr().unwrap();
                let owner = self.solid_owner(py, direct)?;
                let candidate = BestBase {
                    direct,
                    owner,
                    native: NativeLayout::of(class),
                };
                best = Some(
                    match molt_obj_model::hierarchy::dominant_layout_base(
                        best.map(|winner| (winner, winner.owner)),
                        (candidate, owner),
                        |subclass, base| is_real_subtype(py, subclass, base),
                    ) {
                        Ok((selected, _)) => selected,
                        Err(_) => {
                            BaseRefusal::LayoutConflict.raise(py);
                            return Err(());
                        }
                    },
                );
            }
            Ok(best)
        }
    }
}

/// Canonical physical owner for structural ABI metadata; C facade sizes do not
/// describe a managed class's slot/storage declarations.
pub(crate) unsafe fn class_solid_owner(py: &PyToken<'_>, class_bits: u64) -> Result<u64, ()> {
    unsafe { BaseSelection::default().solid_owner(py, class_bits) }
}

/// No retained owner cache: the direct-base graph and own layout declarations
/// are the only admission authority, including during builtin bootstrap.
pub(crate) unsafe fn select_best_base(
    py: &PyToken<'_>,
    bases: &[u64],
) -> Result<Option<BestBase>, ()> {
    unsafe { BaseSelection::default().select(py, bases) }
}

pub(crate) unsafe fn class_best_base(
    py: &PyToken<'_>,
    class: *mut u8,
) -> Result<Option<BestBase>, ()> {
    unsafe { select_best_base(py, &class_bases_vec(class_bases_bits(class))) }
}

/// CPython's `tp_base`. One base needs no selection and no allocation.
pub(crate) unsafe fn class_layout_base(
    py: &PyToken<'_>,
    class: *mut u8,
) -> Result<Option<*mut u8>, ()> {
    unsafe {
        let bases = obj_from_bits(class_bases_bits(class)).as_ptr();
        let sole = match bases {
            Some(base) if object_type_id(base) == TYPE_ID_TYPE => Some(base),
            Some(bases) if object_type_id(bases) == crate::TYPE_ID_TUPLE => {
                super::seq_access::with_immutable_tuple_slice(bases, |bases| match *bases {
                    [base] => obj_from_bits(base).as_ptr(),
                    _ => None,
                })
                .flatten()
            }
            _ => None,
        };
        if sole.is_some() {
            return Ok(sole);
        }
        Ok(class_best_base(py, class)?.and_then(|base| obj_from_bits(base.direct).as_ptr()))
    }
}

/// The class owns this exact immutable tuple. Its two edges are the frozen
/// public name map (or None) and a flat tuple of (name, offset, kind) triples.
pub(crate) unsafe fn projection_parts(record: u64) -> (u64, u64) {
    unsafe {
        let record = obj_from_bits(record)
            .as_ptr()
            .expect("sealed physical record");
        super::seq_access::with_immutable_tuple_slice(record, |parts| {
            let parts: &[u64; CLASS_FIELD_RECORD_WORDS] =
                parts.try_into().expect("invalid physical record");
            (
                parts[ClassFieldRecordSlot::Map as usize],
                parts[ClassFieldRecordSlot::Rows as usize],
            )
        })
        .expect("physical record must be an exact tuple")
    }
}

#[inline]
fn row_offset(row: &[u64; CLASS_FIELD_ROW_WORDS]) -> usize {
    obj_from_bits(row[ClassFieldRowSlot::Offset as usize])
        .as_int()
        .and_then(|value| usize::try_from(value).ok())
        .expect("sealed field offset")
}

#[inline]
pub(crate) fn decode_row(row: &[u64; CLASS_FIELD_ROW_WORDS]) -> ClassField {
    ClassField {
        name: row[ClassFieldRowSlot::Name as usize],
        offset: row_offset(row),
        kind: obj_from_bits(row[ClassFieldRowSlot::Kind as usize])
            .as_int()
            .and_then(ClassFieldKind::from_code)
            .expect("sealed field kind"),
    }
}

pub(crate) fn field_rows(words: &[u64]) -> &[[u64; CLASS_FIELD_ROW_WORDS]] {
    let (rows, incomplete) = words.as_chunks();
    assert!(incomplete.is_empty(), "invalid physical rows");
    rows
}

/// Scoped physical rows; count and traversal consume the same immutable view.
#[derive(Clone)]
pub(crate) struct ClassFields<'rows> {
    rows: std::slice::Iter<'rows, [u64; CLASS_FIELD_ROW_WORDS]>,
}

impl ClassFields<'_> {
    pub(crate) fn empty() -> ClassFields<'static> {
        ClassFields { rows: [].iter() }
    }
}

impl Iterator for ClassFields<'_> {
    type Item = ClassField;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.rows.next().map(decode_row)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.rows.size_hint()
    }
}

impl ExactSizeIterator for ClassFields<'_> {
    #[inline]
    fn len(&self) -> usize {
        self.rows.len()
    }
}

/// Pure copied-result lookup in the sealed sorted rows. Callers already own a
/// live class or instance; no Python callback or reference-count release occurs.
pub(crate) unsafe fn field_at_offset(class: *mut u8, offset: usize) -> Option<ClassField> {
    unsafe {
        let (_, rows) = projection_parts(super::layout::class_field_layout_bits(class));
        let rows = obj_from_bits(rows).as_ptr().expect("sealed row tuple");
        super::seq_access::with_immutable_tuple_slice(rows, |rows| {
            let rows = field_rows(rows);
            rows.binary_search_by_key(&offset, row_offset)
                .ok()
                .map(|index| decode_row(&rows[index]))
        })
        .expect("sealed row tuple")
    }
}

/// Pin the complete record before handing out row/name borrows. A callback may
/// change __class__ and retire its old class while the visitor still runs.
/// The empty view owns no names and needs no pin. Nonempty consumers share one
/// projection and one token-bound owner, including across arbitrary callbacks.
///
/// # Safety
/// `class` is a live sealed class when entered. The callback snapshots its
/// physical rows; copied names need an independent owner beyond the callback.
/// It must preserve the token's thread/GIL custody. Raw handles do not acquire
/// ownership merely by appearing in this scoped view.
#[inline]
pub(crate) unsafe fn with_fields<R>(
    py: &PyToken<'_>,
    class: *mut u8,
    read: impl for<'rows> FnOnce(ClassFields<'rows>) -> R,
) -> R {
    unsafe {
        let record = super::layout::class_field_layout_bits(class);
        let record_ptr = obj_from_bits(record)
            .as_ptr()
            .expect("physical traversal requires sealed layout");
        let (_, rows) = projection_parts(record);
        let rows = obj_from_bits(rows).as_ptr().expect("sealed row tuple");
        super::seq_access::with_immutable_tuple_slice(rows, |rows| {
            let rows = field_rows(rows);
            if rows.is_empty() {
                return read(ClassFields::empty());
            }
            let _record_owner = super::seq_access::pin_tuple(py, record_ptr)
                .expect("physical record must be an exact tuple");
            read(ClassFields { rows: rows.iter() })
        })
        .expect("sealed row tuple")
    }
}

/// The physical words after this inferred row can be tested for insertion
/// order without consulting the layout again if every one is a consecutive
/// inferred field. The caller guards the sealed class and its version.
pub(crate) unsafe fn consecutive_inferred_suffix(
    py: &PyToken<'_>,
    class: *mut u8,
    offset: usize,
) -> Option<usize> {
    unsafe {
        with_fields(py, class, |mut rows| {
            let field = rows.find(|field| field.offset == offset)?;
            if !field.kind.is_inferred() {
                return None;
            }
            let count = rows.len();
            let mut previous = offset;
            for field in rows {
                if !field.kind.is_inferred()
                    || previous.checked_add(SEQUENCE_STORAGE_WORD_BYTES) != Some(field.offset)
                {
                    return None;
                }
                previous = field.offset;
            }
            Some(count)
        })
    }
}

/// Two rows describe the same physical storage owner.
///
/// # Safety
/// Both rows come from records pinned by `with_fields`, so their names are live.
unsafe fn same_row(left: ClassField, right: ClassField) -> bool {
    left.offset == right.offset
        && left.kind == right.kind
        && (left.kind.is_intrinsic() || unsafe { string_storage_equal(left.name, right.name) })
}

pub(crate) unsafe fn fields_match(py: &PyToken<'_>, left: *mut u8, right: *mut u8) -> bool {
    unsafe {
        with_fields(py, left, |left| {
            with_fields(py, right, |right| {
                left.len() == right.len()
                    && left.zip(right).all(|(left, right)| same_row(left, right))
            })
        })
    }
}

/// The Python-visible rows match: declared slots and intrinsic storage, in
/// offset order. Inferred rows hold instance-dictionary entries inline, so
/// they are a representation, not part of the layout `__class__` assignment
/// compares (CPython's `compatible_for_assignment`).
pub(crate) unsafe fn visible_fields_match(py: &PyToken<'_>, left: *mut u8, right: *mut u8) -> bool {
    unsafe {
        with_fields(py, left, |left| {
            with_fields(py, right, |right| {
                let mut left = left.filter(|field| !field.kind.is_inferred());
                let mut right = right.filter(|field| !field.kind.is_inferred());
                loop {
                    match (left.next(), right.next()) {
                        (None, None) => return true,
                        (Some(left), Some(right)) if same_row(left, right) => {}
                        _ => return false,
                    }
                }
            })
        })
    }
}

pub(crate) struct PreparedLayout<'guard> {
    record: u64,
    size: usize,
    record_owner: crate::PtrDropGuard<'guard>,
    namespace: *mut u8,
    staged_namespace: *mut u8,
    map_publication: Option<(*mut u8, *mut u8)>,
    projection: Option<*mut u8>,
    // Commit moves displaced owners into these staged dictionaries. Release
    // only after class_finish_definition publishes the completed flag.
    _owners: Vec<crate::PtrDropGuard<'guard>>,
}

impl<'guard> PreparedLayout<'guard> {
    pub(crate) unsafe fn publish(&mut self, py: &'guard PyToken<'guard>, class: *mut u8) {
        unsafe {
            if let Some((live, staged)) = self.map_publication {
                super::ops::dict_publish_staged(py, live, staged);
            }
            super::ops::dict_publish_staged(py, self.namespace, self.staged_namespace);
            if let Some(map) = self.projection {
                (*super::header_from_obj_ptr(map))
                    .fetch_or_flags(super::HEADER_FLAG_FROZEN_DICT_STORAGE);
            }
            self.record_owner.release();
            super::layout::class_set_field_layout_owned(class, self.record);
            super::layout::class_set_cached_layout_size(class, self.size);
            crate::class_bump_layout_version(class);
        }
    }
}

fn overflow(py: &PyToken<'_>) {
    raise_exception::<()>(
        py,
        BuiltinExc::OverflowError,
        "class instance layout is too large",
    );
}

unsafe fn next_offset(py: &PyToken<'_>, rows: &[ClassField], prefix: usize) -> Result<usize, ()> {
    let end = rows
        .iter()
        .map(|field| field.offset)
        .max()
        .map_or(Some(prefix), |offset| {
            offset
                .checked_add(SEQUENCE_STORAGE_WORD_BYTES)
                .map(|end| end.max(prefix))
        });
    end.ok_or_else(|| overflow(py))
}

unsafe fn find_name(rows: &[ClassField], name: u64) -> Option<ClassField> {
    unsafe {
        rows.iter()
            .rev()
            .copied()
            .find(|field| string_storage_equal(field.name, name))
    }
}

/// The declared slots that take storage, in storage order: by name, whatever the
/// source order. The captured declaration still governs the getstate order.
pub(crate) unsafe fn storage_slot_names(class: *mut u8) -> Vec<u64> {
    unsafe {
        let mut own_slots = match class_slot_declaration(class) {
            ClassSlotDeclaration::Names(names) => super::seq_access::with_immutable_tuple_slice(
                obj_from_bits(names).as_ptr().unwrap(),
                |names| {
                    names
                        .iter()
                        .copied()
                        .filter(|&name| is_storage_slot(name))
                        .collect::<Vec<_>>()
                },
            )
            .unwrap(),
            ClassSlotDeclaration::Absent => Vec::new(),
            ClassSlotDeclaration::Uninitialized => unreachable!("seal must capture slots first"),
        };
        own_slots.sort_by(|&left, &right| {
            let left = obj_from_bits(left).as_ptr().unwrap();
            let right = obj_from_bits(right).as_ptr().unwrap();
            std::slice::from_raw_parts(string_bytes(left), string_len(left)).cmp(
                std::slice::from_raw_parts(string_bytes(right), string_len(right)),
            )
        });
        own_slots
    }
}

/// The rows of a class whose instances are C objects. `subtype_layout` places
/// the declared slots; the C view of the class publishes the same result.
/// Attributes that the compiler inferred stay in the instance dictionary: the
/// receiver has no Molt class word, so no compiled site reads them inline.
unsafe fn prepare_native<'guard>(
    py: &'guard PyToken<'guard>,
    class: *mut u8,
    namespace: StagedNamespace<'guard>,
    best: BestBase,
) -> Result<PreparedLayout<'guard>, ()> {
    unsafe {
        let base = crate::ptr_from_bits(best.direct);
        let failed = |why: BaseRefusal| why.raise(py);
        let view = real_class_view(best.direct)
            .ok()
            .flatten()
            .ok_or(BaseRefusal::Native("base view"))
            .map_err(failed)?;
        let own_slots = storage_slot_names(class);
        let policy = super::layout::class_slot_policy(class).expect("captured slot policy");
        let layout = molt_cpython_abi::api::typeobj::subtype_layout(
            view,
            own_slots.len(),
            policy.allows_dict,
            policy.allows_weakref,
        )
        .ok_or_else(|| overflow(py))?;
        let mut rows = Vec::new();
        if object_type_id(base) == TYPE_ID_TYPE {
            with_fields(py, base, |fields| rows.extend(fields));
        }
        for (index, &name) in own_slots.iter().enumerate() {
            rows.push(ClassField {
                name,
                offset: layout.slot_offset(index),
                kind: ClassFieldKind::DeclaredSlot,
            });
        }
        seal_rows(
            py,
            class,
            namespace,
            Some(best),
            FieldPlacement {
                rows,
                own_slots,
                map: None,
                span: None,
                size: layout.basicsize,
            },
        )
    }
}

/// The class namespace and the copy that sealing publishes.
struct StagedNamespace<'guard> {
    live: *mut u8,
    staged: *mut u8,
    owners: Vec<crate::PtrDropGuard<'guard>>,
}

/// Every row of a class, before the record is made.
struct FieldPlacement {
    rows: Vec<ClassField>,
    own_slots: Vec<u64>,
    /// The map that the compiler gave, which keeps its identity.
    map: Option<u64>,
    /// The bytes that Molt fields may use. None when `subtype_layout` placed
    /// the rows, whose words have the size of a C pointer.
    span: Option<std::ops::Range<usize>>,
    size: usize,
}

/// Construct concrete storage once. Explicit compiler offsets remain fixed;
/// inherited inferred fields contribute names and receive placements in this
/// concrete class. Only the selected structural base supplies fixed slot owners.
pub(crate) unsafe fn prepare<'guard>(
    py: &'guard PyToken<'guard>,
    class: *mut u8,
) -> Result<PreparedLayout<'guard>, ()> {
    unsafe {
        let namespace = obj_from_bits(class_dict_bits(class))
            .as_ptr()
            .filter(|&ptr| object_type_id(ptr) == TYPE_ID_DICT)
            .ok_or_else(|| {
                raise_exception::<()>(
                    py,
                    BuiltinExc::SystemError,
                    "class namespace is absent during sealing",
                );
            })?;
        let live_namespace = namespace;
        inc_ref_bits(py, MoltObject::from_ptr(live_namespace).bits());
        let mut owners = vec![crate::PtrDropGuard::new(py, live_namespace)];
        let staged_bits = super::ops_dict::molt_dict_copy_attached_body(
            py,
            MoltObject::from_ptr(live_namespace).bits(),
        );
        let namespace = obj_from_bits(staged_bits).as_ptr().ok_or(())?;
        owners.push(crate::PtrDropGuard::new(py, namespace));
        let fields_name = crate::NameId::DunderMoltFieldOffsets.bits(py);
        let size_name = crate::NameId::DunderMoltLayoutSize.bits(py);
        if obj_from_bits(fields_name).as_ptr().is_none()
            || obj_from_bits(size_name).as_ptr().is_none()
        {
            return Err(());
        }
        let original = dict_get_in_place(py, namespace, fields_name)?
            .filter(|&bits| !obj_from_bits(bits).is_none());
        let original_ptr = match original {
            Some(bits) => Some(
                obj_from_bits(bits)
                    .as_ptr()
                    .filter(|&ptr| object_type_id(ptr) == TYPE_ID_DICT)
                    .ok_or_else(|| {
                        raise_exception::<()>(
                            py,
                            BuiltinExc::TypeError,
                            "__molt_field_offsets__ must be dict",
                        );
                    })?,
            ),
            None => None,
        };
        if let Some(bits) = original {
            inc_ref_bits(py, bits);
        }
        let _original_owner = original_ptr.map(|__ptr| crate::PtrDropGuard::new(py, __ptr));
        let size_hint = dict_get_in_place(py, namespace, size_name)?
            .and_then(|bits| obj_from_bits(bits).as_int())
            .filter(|&size| size > 0)
            .map(|size| usize::try_from(size).map_err(|_| overflow(py)))
            .transpose()?;
        let mut prefix = super::class_reserved_layout_prefix(class);
        let tail = super::class_reserved_layout_tail(py, class);
        let best = class_best_base(py, class)?;
        if let Some(best) = best
            && super::native_base::makes_c_objects(class)
        {
            return prepare_native(
                py,
                class,
                StagedNamespace {
                    live: live_namespace,
                    staged: namespace,
                    owners,
                },
                best,
            );
        }
        let shape = super::class_instance_shape_id(class);
        let native_extension = super::native_instance::NativePayload::from_type_id(
            super::class_instance_type_id(class),
        )
        .is_some();
        let mut rows = Vec::new();
        let mut inherited_size = prefix.checked_add(tail).ok_or_else(|| overflow(py))?;
        let mut inherited_shape_prefix = None;
        if let Some(best) = best {
            let base = obj_from_bits(best.direct).as_ptr().unwrap();
            assert!(
                super::class_definition_is_finished(base),
                "selected base must be sealed"
            );
            let base_size = super::layout::class_cached_layout_size(base).unwrap();
            inherited_size = inherited_size.max(base_size);
            let mut first_field: Option<usize> = None;
            with_fields(py, base, |fields| {
                for field in fields {
                    first_field =
                        Some(first_field.map_or(field.offset, |offset| offset.min(field.offset)));
                    if !field.kind.is_inferred() {
                        rows.push(field);
                    }
                }
            });
            if shape != super::ObjectShapeId::Plain && shape == best.native.shape {
                // Opaque shape words precede the first concrete field. A root
                // with no fields reserves its entire payload before the tail.
                inherited_shape_prefix = Some(first_field.unwrap_or_else(|| {
                    base_size.saturating_sub(super::class_reserved_layout_tail(py, base))
                }));
            }
        }
        if shape != super::ObjectShapeId::Plain {
            prefix = prefix.max(
                inherited_shape_prefix
                    .unwrap_or_else(|| size_hint.unwrap_or(inherited_size).saturating_sub(tail)),
            );
        }
        let scalar = if class_declares(class, ClassDeclaration::IntValue) {
            Some(ScalarValueKind::Int)
        } else if class_declares(class, ClassDeclaration::FloatValue) {
            Some(ScalarValueKind::Float)
        } else {
            None
        };
        if let Some(scalar) = scalar {
            assert!(
                rows.is_empty() && prefix == 0,
                "scalar root must own the initial tagged word"
            );
            rows.push(ClassField {
                name: MoltObject::none().bits(),
                offset: CLASS_INTRINSIC_SCALAR_OFFSET,
                kind: ClassFieldKind::Intrinsic(scalar),
            });
        }
        let own_slots = storage_slot_names(class);
        let own_slot = |name| {
            own_slots
                .iter()
                .copied()
                .any(|slot| string_storage_equal(slot, name))
        };
        let mut slot_hints = Vec::new();
        if let Some(offsets) = original_ptr {
            let extent = size_hint.map_or(usize::MAX, |size| size.saturating_sub(tail));
            super::validate_class_field_offsets(py, offsets, prefix, extent)?;
            for row in dict_live_entries(offsets) {
                let pair = [row.key, row.value];
                let field = ClassField {
                    name: pair[0],
                    offset: usize::try_from(obj_from_bits(pair[1]).as_int().unwrap()).unwrap(),
                    kind: if own_slot(pair[0]) {
                        ClassFieldKind::DeclaredSlot
                    } else {
                        ClassFieldKind::Inferred
                    },
                };
                if field.kind.is_declared_slot() {
                    slot_hints.push(field);
                    continue;
                }
                if native_extension {
                    // Compiler-inferred attributes on native payloads are
                    // dictionary-backed. Only declared slots occupy the tail.
                    continue;
                }
                if let Some(inherited) = find_name(&rows, field.name) {
                    if inherited.offset != field.offset {
                        raise_exception::<()>(
                            py,
                            BuiltinExc::ValueError,
                            "explicit field offset disagrees with inherited fixed storage",
                        );
                        return Err(());
                    }
                    continue;
                }
                if rows.iter().any(|existing| existing.offset == field.offset) {
                    raise_exception::<()>(
                        py,
                        BuiltinExc::ValueError,
                        "explicit field offset overlaps inherited fixed storage",
                    );
                    return Err(());
                }
                rows.push(field);
            }
        }
        // These are sealed concrete rows, never raw ancestor offset maps.
        // Inferred fields are ordinary attribute names, not inherited addresses.
        // A class with declared slots retires those slots before dictionary
        // entries. Keep inherited ordinary attributes in their dictionary so
        // neither physical offset order nor compiled terminal release can
        // retire a base's dictionary value before a subclass's slot.
        let inherit_inferred = !native_extension
            && own_slots.is_empty()
            && !rows.iter().any(|field| field.kind.is_declared_slot());
        let mro = class_mro_view(py, class);
        for bits in mro.iter().copied().skip(1) {
            if !inherit_inferred {
                break;
            }
            let base = obj_from_bits(bits).as_ptr().expect("class MRO entry");
            if object_type_id(base) != TYPE_ID_TYPE {
                // A C type declares no field that the compiler inferred.
                continue;
            }
            let mut names = Vec::new();
            with_fields(py, base, |fields| {
                for field in fields {
                    if field.kind.is_inferred() {
                        names.push(field.name);
                    }
                }
            });
            for name in names {
                if own_slot(name) || find_name(&rows, name).is_some() {
                    continue;
                }
                let offset = next_offset(py, &rows, prefix)?;
                rows.push(ClassField {
                    name,
                    offset,
                    kind: ClassFieldKind::Inferred,
                });
            }
        }
        // Keep every physical declaration even when its public name is hidden
        // by an own declaration. Duplicate own declarations also remain owners.
        for name in own_slots.iter().copied() {
            let hint = slot_hints
                .iter()
                .copied()
                .find(|field| string_storage_equal(field.name, name));
            let offset = if let Some(hint) = hint {
                if rows.iter().any(|field| field.offset == hint.offset) {
                    raise_exception::<()>(
                        py,
                        BuiltinExc::ValueError,
                        "explicit slot offset overlaps inherited storage",
                    );
                    return Err(());
                }
                hint.offset
            } else {
                next_offset(py, &rows, prefix)?
            };
            rows.push(ClassField {
                name,
                offset,
                kind: ClassFieldKind::DeclaredSlot,
            });
        }
        let required = next_offset(py, &rows, prefix)?
            .checked_add(tail)
            .ok_or_else(|| overflow(py))?;
        let size = required
            .max(inherited_size)
            .max(if native_extension {
                0
            } else {
                size_hint.unwrap_or(0)
            })
            .max(SEQUENCE_STORAGE_WORD_BYTES);
        seal_rows(
            py,
            class,
            StagedNamespace {
                live: live_namespace,
                staged: namespace,
                owners,
            },
            best,
            FieldPlacement {
                rows,
                own_slots,
                map: original,
                span: Some(prefix..size - tail),
                size,
            },
        )
    }
}

/// Publishable form of a placement: the map, the slot descriptors, the
/// capability getsets and the record. Nothing is visible before `publish`.
unsafe fn seal_rows<'guard>(
    py: &'guard PyToken<'guard>,
    class: *mut u8,
    namespace: StagedNamespace<'guard>,
    best: Option<BestBase>,
    placement: FieldPlacement,
) -> Result<PreparedLayout<'guard>, ()> {
    unsafe {
        let StagedNamespace {
            live: live_namespace,
            staged: namespace,
            mut owners,
        } = namespace;
        let FieldPlacement {
            mut rows,
            own_slots,
            map: original,
            span,
            size,
        } = placement;
        let original_ptr = original.map(|bits| crate::ptr_from_bits(bits));
        i64::try_from(size).map_err(|_| overflow(py))?;
        // Physical ordering is stable for initialization, GC and assignment.
        // Save visible name choices before sorting: own slots override inherited.
        let mut visible: Vec<ClassField> = Vec::new();
        for field in rows.iter().filter(|field| !field.kind.is_intrinsic()) {
            if let Some(current) = visible
                .iter_mut()
                .find(|current| string_storage_equal(current.name, field.name))
            {
                *current = *field;
            } else {
                visible.push(*field);
            }
        }
        rows.sort_unstable_by_key(|field| field.offset);
        // The public map keeps its original identity. All normalization occurs
        // in a staged exact dictionary; seal publishes it without releases.
        let map = if let Some(bits) = original {
            if (*super::header_from_obj_ptr(original_ptr.unwrap()))
                .has_flag(super::HEADER_FLAG_FROZEN_DICT_STORAGE)
            {
                raise_exception::<()>(
                    py,
                    BuiltinExc::TypeError,
                    "class field map is already sealed",
                );
                return Err(());
            }
            bits
        } else if visible.is_empty() {
            MoltObject::none().bits()
        } else {
            let map = alloc_dict_with_pairs(py, &[]);
            if map.is_null() {
                return Err(());
            }
            let bits = MoltObject::from_ptr(map).bits();
            owners.push(crate::PtrDropGuard::new(py, map));
            bits
        };
        let projection = obj_from_bits(map).as_ptr();
        let mut map_publication = None;
        if let Some(map_ptr) = projection {
            let staged_bits = super::ops_dict::molt_dict_copy_attached_body(py, map);
            let staged = obj_from_bits(staged_bits).as_ptr().ok_or(())?;
            owners.push(crate::PtrDropGuard::new(py, staged));
            for field in visible {
                let offset = i64::try_from(field.offset).map_err(|_| overflow(py))?;
                if !dict_set_in_place(py, staged, field.name, MoltObject::from_int(offset).bits()) {
                    return Err(());
                }
            }
            if let Some(span) = span {
                super::validate_class_field_offsets(py, staged, span.start, span.end)?;
            }
            map_publication = Some((map_ptr, staged));
        }
        // A member descriptor owns the declaring class and resolves only that
        // class's immutable slot row. No function address or registry is added.
        let class_bits = MoltObject::from_ptr(class).bits();
        let mut published_names: Vec<u64> = Vec::new();
        for name in own_slots {
            if published_names
                .iter()
                .any(|&seen| string_storage_equal(seen, name))
            {
                continue;
            }
            let descriptor = crate::builtins::types::alloc_native_descriptor(
                py,
                crate::builtins::types::NativeDescriptorSpec {
                    flavor: super::layout::NativeDescriptorFlavor::ManagedSlot,
                    operation: crate::builtins::types::NativeDescriptorSelector::NoSelector,
                    owner: class_bits,
                    name,
                    doc: MoltObject::none().bits(),
                    getter: MoltObject::none().bits(),
                    setter: MoltObject::none().bits(),
                    deleter: MoltObject::none().bits(),
                },
            );
            let descriptor_ptr = obj_from_bits(descriptor).as_ptr().ok_or(())?;
            let _descriptor_owner = crate::PtrDropGuard::new(py, descriptor_ptr);
            if !dict_set_in_place(py, namespace, name, descriptor) {
                return Err(());
            }
            published_names.push(name);
        }
        // CPython's type_new publishes `__dict__` and `__weakref__` getsets
        // only on the class that adds that capability to its best base.
        let policy = super::layout::class_slot_policy(class).expect("captured slot policy");
        let base_policy = match best {
            Some(base) => base_slot_policy(py, base.direct)?,
            None => None,
        };
        // CPython 3.15's type_new publishes one common getset per capability,
        // declared on `object`, instead of one per heap type.
        let shared_capability_descriptors = super::class_storage::class_is_heap_type(class)
            && crate::object::ops_sys::runtime_target_at_least(py, 3, 15);
        for (adds, name, flavor) in [
            (
                policy.allows_dict && !base_policy.is_some_and(|base| base.allows_dict),
                crate::NameId::DunderDict,
                super::layout::NativeDescriptorFlavor::InstanceDictionary,
            ),
            // Static types (type, function, set, ...) support weakrefs
            // natively without a public getset; only type_new adds one.
            (
                policy.allows_weakref
                    && !base_policy.is_some_and(|base| base.allows_weakref)
                    && super::class_storage::class_is_heap_type(class),
                crate::NameId::DunderWeakref,
                super::layout::NativeDescriptorFlavor::InstanceWeakref,
            ),
        ] {
            if !adds {
                continue;
            }
            let name = name.bits(py);
            if obj_from_bits(name).as_ptr().is_none() {
                return Err(());
            }
            if dict_get_in_place(py, namespace, name)?.is_none() {
                if shared_capability_descriptors {
                    let descriptor = shared_instance_descriptor_bits(py, flavor);
                    if descriptor == 0 || !dict_set_in_place(py, namespace, name, descriptor) {
                        return Err(());
                    }
                    continue;
                }
                let descriptor = crate::builtins::types::alloc_native_descriptor(
                    py,
                    crate::builtins::types::NativeDescriptorSpec {
                        flavor,
                        operation: crate::builtins::types::NativeDescriptorSelector::NoSelector,
                        owner: class_bits,
                        name,
                        doc: MoltObject::none().bits(),
                        getter: MoltObject::none().bits(),
                        setter: MoltObject::none().bits(),
                        deleter: MoltObject::none().bits(),
                    },
                );
                let descriptor_ptr = obj_from_bits(descriptor).as_ptr().ok_or(())?;
                let _descriptor_owner = crate::PtrDropGuard::new(py, descriptor_ptr);
                if !dict_set_in_place(py, namespace, name, descriptor) {
                    return Err(());
                }
            }
        }
        let mut encoded = Vec::with_capacity(rows.len() * CLASS_FIELD_ROW_WORDS);
        for field in &rows {
            encoded.extend(class_field_row(
                field.name,
                MoltObject::from_int(i64::try_from(field.offset).map_err(|_| overflow(py))?).bits(),
                MoltObject::from_int(field.kind.code()).bits(),
            ));
        }
        let rows_ptr = alloc_tuple(py, &encoded);
        if rows_ptr.is_null() {
            return Err(());
        }
        let _rows_owner = crate::PtrDropGuard::new(py, rows_ptr);
        let record_ptr = alloc_tuple(
            py,
            &class_field_record(map, MoltObject::from_ptr(rows_ptr).bits()),
        );
        if record_ptr.is_null() {
            return Err(());
        }
        let record_owner = crate::PtrDropGuard::new(py, record_ptr);
        // Construction hints are consumed into the private record/cache.
        // They never survive publication as Python class attributes.
        for name in [
            crate::NameId::DunderMoltFieldOffsets,
            crate::NameId::DunderMoltLayoutSize,
        ] {
            dict_del_in_place(py, namespace, name.bits(py))?;
        }
        Ok(PreparedLayout {
            record: MoltObject::from_ptr(record_ptr).bits(),
            size,
            record_owner,
            namespace: live_namespace,
            staged_namespace: namespace,
            map_publication,
            projection,
            _owners: owners,
        })
    }
}

/// The sealed row is the shared scalar storage authority. An unfinished class
/// has no projection, and an ordinary declared/inferred word is never scalar.
unsafe fn scalar_value_field(class: *mut u8, kind: ScalarValueKind) -> Option<ClassField> {
    unsafe {
        if object_type_id(class) != TYPE_ID_TYPE
            || super::layout::class_field_layout_bits(class) == 0
        {
            return None;
        }
        field_at_offset(class, CLASS_INTRINSIC_SCALAR_OFFSET)
            .filter(|field| field.kind == ClassFieldKind::Intrinsic(kind))
    }
}

/// Borrow the tagged intrinsic value from a managed scalar instance. Physical
/// kind and extent checks protect the read; the inherited typed row establishes
/// which scalar payload the word contains. No MRO scan, callback, or ownership
/// transfer occurs. Native float carriers are projected by their native reader.
pub(crate) fn scalar_value_bits(obj: MoltObject, kind: ScalarValueKind) -> Option<u64> {
    let ptr = obj.as_ptr()?;
    unsafe {
        if object_type_id(ptr) != TYPE_ID_OBJECT {
            return None;
        }
        let class = obj_from_bits(object_class_bits(ptr)).as_ptr()?;
        let field = scalar_value_field(class, kind)?;
        if field.offset.checked_add(SEQUENCE_STORAGE_WORD_BYTES)? > super::object_payload_size(ptr)
        {
            return None;
        }
        Some(ptr.add(field.offset).cast::<u64>().read())
    }
}

/// Scalar constructors initialize the same typed intrinsic word read above.
/// Its name is deliberately None, so user fields cannot redirect the payload.
pub(crate) unsafe fn scalar_value_offset(
    py: &PyToken<'_>,
    class: *mut u8,
    kind: ScalarValueKind,
) -> Option<usize> {
    unsafe {
        let field = scalar_value_field(class, kind);
        if field.is_none() {
            raise_exception::<()>(
                py,
                BuiltinExc::SystemError,
                "scalar class has no matching intrinsic value word",
            );
        }
        field.map(|field| field.offset)
    }
}

#[cfg(test)]
#[path = "class_layout_subtype_tests.rs"]
mod subtype_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_type_relation_admits_native_metaclasses_without_confusing_values_and_classes() {
        use molt_cpython_abi::abi_types::*;
        use molt_cpython_abi::bridge::GLOBAL_BRIDGE;
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        assert!(crate::cpython_abi_hooks::register_cpython_hooks());
        crate::with_gil_entry_nopanic!(py, {
            unsafe {
                let mut meta: PyTypeObject = std::mem::zeroed();
                meta.ob_base.ob_base.refcount.set(1);
                meta.ob_base.ob_base.ob_type = &raw mut PyType_Type;
                meta.tp_base = &raw mut PyType_Type;
                meta.tp_name = c"NativeIdentityMeta".as_ptr();
                meta.tp_is_gc = PyType_Type.tp_is_gc;
                let mut class: PyTypeObject = std::mem::zeroed();
                class.ob_base.ob_base.refcount.set(1);
                class.ob_base.ob_base.ob_type = &raw mut meta;
                class.tp_base = &raw mut PyBaseObject_Type;
                class.tp_name = c"NativeIdentityObject".as_ptr();
                class.tp_basicsize = std::mem::size_of::<PyObject>() as Py_ssize_t;
                let mut value = PyObject::new(1, &raw mut class);
                let class_bits = GLOBAL_BRIDGE
                    .molt_value_for_pyobj((&raw mut class).cast())
                    .unwrap();
                let value_bits = GLOBAL_BRIDGE.molt_value_for_pyobj(&raw mut value).unwrap();
                let builtins = builtin_classes(py);
                assert!(is_real_subtype(py, class_bits, builtins.object));
                assert!(!is_real_subtype(py, class_bits, builtins.int));
                assert!(!is_real_subtype(py, builtins.object, class_bits));
                assert!(is_real_instance(py, value_bits, class_bits));
                assert!(is_real_instance(py, value_bits, builtins.object));
                assert!(is_real_instance(py, class_bits, builtins.type_obj));
                assert!(!is_real_subtype(py, value_bits, value_bits));
                let integer = MoltObject::from_int(1).bits();
                assert!(!is_real_subtype(py, integer, integer));
                assert!(is_real_instance(py, integer, builtins.int));
                assert!(!exception_pending(py));
                assert!(molt_cpython_abi::api::errors::PyErr_Occurred().is_null());
                dec_ref_bits(py, value_bits);
                dec_ref_bits(py, class_bits);
                assert_eq!(value.refcount.get(), 1);
                assert_eq!(class.ob_base.ob_base.refcount.get(), 1);
                assert_eq!(meta.ob_base.ob_base.refcount.get(), 1);
            }
        });
    }

    static REENTERED_SLOT_CLASS: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(0);

    extern "C" fn slot_capture_reenter(__context: u64, _self: u64) -> u64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let __py = unsafe { crate::PyToken::from_attached_context(__context) };

        {
            let py = __py;
            unsafe {
                let target = REENTERED_SLOT_CLASS.load(std::sync::atomic::Ordering::SeqCst);
                let class = obj_from_bits(target).as_ptr().unwrap();
                let namespace = obj_from_bits(class_dict_bits(class)).as_ptr().unwrap();
                let name = dynamic_attr_name_bits(py, b"__slots__").unwrap();
                let empty = MoltObject::from_ptr(alloc_tuple(py, &[])).bits();
                assert!(dict_set_in_place(py, namespace, name, empty));
                assert!(crate::builtins::attr::capture_class_slot_declaration_for_seal(py, class));
                let iterator = crate::molt_iter_attached_body(py, empty);
                dec_ref_bits(py, name);
                dec_ref_bits(py, empty);
                iterator
            }
        }
    }

    unsafe fn slotted_class(py: &PyToken<'_>, label: &[u8], base: u64, slots: &[&[u8]]) -> u64 {
        unsafe {
            let name = dynamic_attr_name_bits(py, label).unwrap();
            let class = molt_class_new_attached_body(py, name);
            dec_ref_bits(py, name);
            let result = molt_class_set_base_attached_body(py, class, base);
            dec_ref_bits(py, result);
            let class_ptr = obj_from_bits(class).as_ptr().unwrap();
            let namespace = obj_from_bits(class_dict_bits(class_ptr)).as_ptr().unwrap();
            let slots_name = dynamic_attr_name_bits(py, b"__slots__").unwrap();
            let names: Vec<u64> = slots
                .iter()
                .map(|name| dynamic_attr_name_bits(py, name).unwrap())
                .collect();
            let declaration = alloc_tuple(py, &names);
            for name in names {
                dec_ref_bits(py, name);
            }
            assert!(dict_set_in_place(
                py,
                namespace,
                slots_name,
                MoltObject::from_ptr(declaration).bits(),
            ));
            dec_ref_bits(py, slots_name);
            dec_ref_bits(py, MoltObject::from_ptr(declaration).bits());
            super::super::class_finish_definition(py, class_ptr).expect("sealed test class");
            assert!(!exception_pending(py));
            class
        }
    }

    #[test]
    fn scoped_rows_pin_retiring_class_and_balance_early_exit_and_unwind() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            unsafe {
                let base = slotted_class(py, b"ScopedRowsBase", builtin_classes(py).object, &[]);
                let first = slotted_class(py, b"ScopedRowsFirst", base, &[b"x", b"y"]);
                let second = slotted_class(py, b"ScopedRowsSecond", base, &[b"x", b"y"]);
                let class = obj_from_bits(first).as_ptr().unwrap();
                let object = alloc_instance_for_class(py, class);
                let ptr = obj_from_bits(object).as_ptr().unwrap();
                let record = super::super::layout::class_field_layout_bits(class);
                let record_ptr = obj_from_bits(record).as_ptr().unwrap();
                // An observer keeps refcount assertions safe even if the pin
                // regresses; the assertion detects that defect independently.
                inc_ref_bits(py, record);
                let refs = || (*header_from_obj_ptr(record_ptr)).ref_count_snapshot();
                let before = refs();
                with_fields(py, class, |mut rows| {
                    assert_eq!(refs(), before + 1);
                    assert!(rows.next().is_some());
                    // Leave a row unread: the scoped owner still balances.
                });
                assert_eq!(refs(), before);
                let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    with_fields(py, class, |_rows| {
                        assert_eq!(refs(), before + 1);
                        panic!("exercise scoped row unwinding");
                    });
                }));
                assert!(unwind.is_err());
                assert_eq!(refs(), before);
                let class_name = crate::NameId::DunderClass.owned_bits(py).unwrap();
                super::super::field_storage::with_instance_fields(py, ptr, class, |mut rows| {
                    assert_eq!(rows.len(), 2);
                    let (first_field, first_slot) = rows.next().unwrap();
                    *first_slot = MoltObject::from_int(41).bits();
                    assert_eq!(
                        crate::molt_set_attr_name_attached_body(py, object, class_name, second),
                        MoltObject::none().bits()
                    );
                    assert!(!exception_pending(py));
                    super::super::heap_lifecycle::clear_cycle_edges(py, class);
                    dec_ref_bits(py, first);
                    // Only the observer and active traversal own this record.
                    assert_eq!(refs(), 2);
                    let (next_field, next_slot) = rows.next().unwrap();
                    assert_ne!(first_field.offset, next_field.offset);
                    assert_eq!(
                        next_slot as usize - first_slot as usize,
                        next_field.offset - first_field.offset
                    );
                    assert_eq!(*first_slot, MoltObject::from_int(41).bits());
                    assert!(is_missing_bits(py, *next_slot));
                    *next_slot = MoltObject::from_int(42).bits();
                    assert!(rows.next().is_none());
                });
                assert_eq!(refs(), 1);
                assert_eq!(object_class_bits(ptr), second);
                for bits in [class_name, record, object, second, base] {
                    dec_ref_bits(py, bits);
                }
                assert!(!exception_pending(py));
            }
        });
    }

    #[test]
    fn static_and_dynamic_slot_admission_share_sealed_native_policy() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            unsafe {
                let native = builtin_classes(py);
                let cached_exception =
                    crate::builtins::exceptions::exception_class_bits(py, BuiltinExc::ValueError);
                let cached_exception = obj_from_bits(cached_exception).as_ptr().unwrap();
                let published_policy =
                    crate::builtins::attr::class_slots_info(py, cached_exception)
                        .expect("native cache publication admits slots");
                assert!(published_policy.allows_dict && !published_policy.allows_weakref);
                let name = dynamic_attr_name_bits(py, b"AdmissionPolicy").unwrap();
                let slots = dynamic_attr_name_bits(py, b"__slots__").unwrap();
                let dict = dynamic_attr_name_bits(py, b"__dict__").unwrap();
                let weak = dynamic_attr_name_bits(py, b"__weakref__").unwrap();
                let unfinished = molt_class_new_attached_body(py, name);
                let unfinished_ptr = obj_from_bits(unfinished).as_ptr().unwrap();
                assert!(
                    crate::builtins::attr::class_slots_info(py, unfinished_ptr).is_none(),
                    "bootstrap absence cannot grant instance storage"
                );
                dec_ref_bits(py, unfinished);
                let empty = MoltObject::from_ptr(alloc_tuple(py, &[])).bits();
                let admitted = molt_class_new_attached_body(py, name);
                let admitted_ptr = obj_from_bits(admitted).as_ptr().unwrap();
                let namespace = obj_from_bits(class_dict_bits(admitted_ptr))
                    .as_ptr()
                    .unwrap();
                assert!(dict_set_in_place(py, namespace, slots, empty));
                assert!(
                    crate::builtins::attr::capture_class_slot_declaration_for_seal(
                        py,
                        admitted_ptr,
                    )
                );
                let record = super::super::layout::class_slot_declaration_bits(admitted_ptr);
                // Admission seals the hierarchy, even before physical layout
                // publication; rebinding names cannot reopen construction.
                let original_bases = class_bases_bits(admitted_ptr);
                let changed = MoltObject::from_ptr(alloc_tuple(py, &[weak])).bits();
                assert!(dict_set_in_place(py, namespace, slots, changed));
                dec_ref_bits(py, changed);
                for base in [native.object, native.set] {
                    let result = molt_class_set_base_attached_body(py, admitted, base);
                    dec_ref_bits(py, result);
                    let error =
                        crate::builtins::exceptions::molt_exception_last_pending_attached_body(py);
                    assert!(crate::builtins::exceptions::exception_matches_kind(
                        py,
                        error,
                        crate::BuiltinExc::TypeError,
                    ));
                    assert_eq!(
                        crate::builtins::exceptions::format_exception_message(
                            py,
                            obj_from_bits(error).as_ptr().unwrap(),
                        ),
                        crate::builtins::types::class_model::BASES_REASSIGNMENT_ERROR
                    );
                    clear_exception(py);
                    dec_ref_bits(py, error);
                }
                assert_eq!(class_bases_bits(admitted_ptr), original_bases);
                assert_eq!(
                    super::super::layout::class_slot_declaration_bits(admitted_ptr),
                    record
                );
                dec_ref_bits(py, admitted);
                let both = MoltObject::from_ptr(alloc_tuple(py, &[dict, weak])).bits();
                // Bit 0: dict; bit 1: weakrefs; bit 2: variable-size layout.
                for (base, declaration, expected) in [
                    (native.object, None, 3),
                    (native.object, Some(empty), 0),
                    (native.list, Some(both), 3),
                    (native.int, None, 5),
                    (native.int, Some(empty), 4),
                    (native.bytes, Some(empty), 4),
                    (native.tuple, Some(empty), 4),
                    (native.set, Some(empty), 2),
                    (native.base_exception, Some(empty), 1),
                    (native.module, Some(empty), 3),
                    (native.type_obj, Some(empty), 7),
                ] {
                    let namespace = alloc_dict_with_pairs(py, &[]);
                    if let Some(declaration) = declaration {
                        assert!(dict_set_in_place(py, namespace, slots, declaration));
                    }
                    let static_class = molt_class_new_attached_body(py, name);
                    let static_ptr = obj_from_bits(static_class).as_ptr().unwrap();
                    let result = molt_class_set_base_attached_body(py, static_class, base);
                    dec_ref_bits(py, result);
                    if let Some(declaration) = declaration {
                        assert!(dict_set_in_place(
                            py,
                            obj_from_bits(class_dict_bits(static_ptr)).as_ptr().unwrap(),
                            slots,
                            declaration,
                        ));
                    }
                    super::super::class_finish_definition(py, static_ptr)
                        .expect("static slot admission");
                    let bases = MoltObject::from_ptr(alloc_tuple(py, &[base])).bits();
                    let dynamic_class = crate::builtins::types::molt_type_new_attached_body(
                        py,
                        native.type_obj,
                        name,
                        bases,
                        MoltObject::from_ptr(namespace).bits(),
                        MoltObject::none().bits(),
                    );
                    assert!(!exception_pending(py), "dynamic slot admission");
                    let dynamic_ptr = obj_from_bits(dynamic_class).as_ptr().unwrap();
                    let expected = MoltObject::from_int(expected).bits();
                    for class in [static_ptr, dynamic_ptr] {
                        let record = super::super::layout::class_slot_declaration_bits(class);
                        let policy = crate::builtins::attr::class_slots_info(py, class).unwrap();
                        assert_eq!(policy.encode(), expected);
                        let namespace = obj_from_bits(class_dict_bits(class)).as_ptr().unwrap();
                        assert!(dict_set_in_place(py, namespace, slots, empty));
                        assert_eq!(
                            super::super::layout::class_slot_declaration_bits(class),
                            record
                        );
                        assert_eq!(
                            crate::builtins::attr::class_slots_info(py, class),
                            Some(policy)
                        );
                    }
                    for bits in [
                        static_class,
                        dynamic_class,
                        bases,
                        MoltObject::from_ptr(namespace).bits(),
                    ] {
                        dec_ref_bits(py, bits);
                    }
                }
                for bits in [name, slots, dict, weak, empty, both] {
                    dec_ref_bits(py, bits);
                }
                assert!(!exception_pending(py));
            }
        });
    }

    #[test]
    fn reentrant_slot_capture_preserves_the_first_publication() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            unsafe {
                let iterable = slotted_class(
                    py,
                    b"ReentrantSlotIterable",
                    builtin_classes(py).object,
                    &[],
                );
                let iterable_ptr = obj_from_bits(iterable).as_ptr().unwrap();
                let iterator_name = dynamic_attr_name_bits(py, b"__iter__").unwrap();
                let function = crate::builtins::functions::alloc_runtime_function_obj(
                    py,
                    test_fn_ref!(slot_capture_reenter),
                    1,
                );
                let function = MoltObject::from_ptr(function).bits();
                crate::molt_set_attr_name_attached_body(py, iterable, iterator_name, function);
                let declaration = alloc_instance_for_class(py, iterable_ptr);
                let name = dynamic_attr_name_bits(py, b"ReenteredSlotOwner").unwrap();
                let target = molt_class_new_attached_body(py, name);
                let target_ptr = obj_from_bits(target).as_ptr().unwrap();
                let slots = dynamic_attr_name_bits(py, b"__slots__").unwrap();
                crate::molt_set_attr_name_attached_body(py, target, slots, declaration);
                REENTERED_SLOT_CLASS.store(target, std::sync::atomic::Ordering::SeqCst);
                assert!(
                    !crate::builtins::attr::capture_class_slot_declaration_for_seal(py, target_ptr)
                );
                REENTERED_SLOT_CLASS.store(0, std::sync::atomic::Ordering::SeqCst);
                let error =
                    crate::builtins::exceptions::molt_exception_last_pending_attached_body(py);
                assert!(crate::builtins::exceptions::exception_matches_kind(
                    py,
                    error,
                    crate::BuiltinExc::RuntimeError
                ));
                assert_eq!(
                    crate::builtins::exceptions::format_exception_message(
                        py,
                        obj_from_bits(error).as_ptr().unwrap(),
                    ),
                    "class definition changed during slot admission"
                );
                clear_exception(py);
                assert!(matches!(
                    class_slot_declaration(target_ptr),
                    ClassSlotDeclaration::Names(_)
                ));
                assert!(
                    !super::super::layout::class_slot_policy(target_ptr)
                        .unwrap()
                        .allows_dict
                );
                for bits in [
                    error,
                    slots,
                    target,
                    name,
                    declaration,
                    function,
                    iterator_name,
                    iterable,
                ] {
                    dec_ref_bits(py, bits);
                }
            }
        });
    }

    #[test]
    fn exception_slot_admission_preserves_incoming_raised_identity() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            // Force a cold builtin factory so admission runs under the error.
            let kind = BuiltinExc::BinasciiIncomplete;
            let slot = &crate::runtime_state(py).exception_kind_slots
                [crate::ExcKind::from(kind).code() as usize];
            let previous = slot.swap(0, std::sync::atomic::Ordering::AcqRel);
            raise_exception::<()>(
                py,
                BuiltinExc::ValueError,
                "incoming class construction context",
            );
            let incoming =
                crate::builtins::exceptions::molt_exception_last_pending_attached_body(py);
            let class_bits = crate::builtins::exceptions::exception_class_bits(py, kind);
            let class = obj_from_bits(class_bits)
                .as_ptr()
                .expect("class admitted under pending error");
            assert!(unsafe { super::super::layout::class_slot_policy(class) }.is_some());
            let restored =
                crate::builtins::exceptions::molt_exception_last_pending_attached_body(py);
            assert_eq!(incoming, restored);
            assert!(exception_pending(py));
            clear_exception(py);
            dec_ref_bits(py, incoming);
            dec_ref_bits(py, restored);
            if previous != 0 {
                assert_eq!(
                    slot.swap(previous, std::sync::atomic::Ordering::AcqRel),
                    class_bits
                );
                unsafe { crate::object::heap_lifecycle::clear_cycle_edges(py, class) };
                dec_ref_bits(py, class_bits);
            }
        });
    }

    #[test]
    fn cycle_clear_preserves_layout_until_last_instance_release() {
        let _transaction = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        crate::with_gil_entry_nopanic!(py, {
            unsafe {
                let native = builtin_classes(py);
                for base in [
                    native.object,
                    native.list,
                    native.dict,
                    native.module,
                    native.classmethod,
                    native.staticmethod,
                    native.property,
                ] {
                    for class_first in [true, false] {
                        let parent = slotted_class(py, b"ClearOrderBase", base, &[b"x"]);
                        let class = slotted_class(py, b"ClearOrderChild", parent, &[b"x", b"x"]);
                        let class_ptr = obj_from_bits(class).as_ptr().unwrap();
                        let instance = alloc_instance_for_class(py, class_ptr);
                        let instance_ptr = obj_from_bits(instance).as_ptr().unwrap();
                        let layout = super::super::layout::class_field_layout_bits(class_ptr);
                        let slots =
                            super::super::class_storage::ClassReferenceSlot::SlotDeclaration
                                .load(class_ptr);
                        let marker = alloc_list(py, &[]);
                        let marker_bits = MoltObject::from_ptr(marker).bits();
                        assert!(!marker.is_null());
                        let marker_refs = || (*header_from_obj_ptr(marker)).ref_count_snapshot();
                        let mut owners = 0;
                        super::super::field_storage::with_instance_fields(
                            py,
                            instance_ptr,
                            class_ptr,
                            |fields| {
                                for (_, slot) in fields {
                                    assert!(is_missing_bits(py, *slot));
                                    inc_ref_bits(py, marker_bits);
                                    *slot = marker_bits;
                                    owners += 1;
                                }
                            },
                        );
                        assert_eq!(owners, 3, "hidden inherited and duplicate slots survive");
                        assert_eq!(marker_refs(), owners + 1);
                        let clear = |ptr| super::super::heap_lifecycle::clear_cycle_edges(py, ptr);
                        if class_first {
                            clear(class_ptr);
                            let mut visited = 0;
                            super::super::heap_lifecycle::visit_owned_values(
                                py,
                                instance_ptr,
                                &mut |bits| {
                                    visited += usize::from(bits == marker_bits);
                                },
                            );
                            assert_eq!(visited, owners as usize);
                            clear(instance_ptr);
                        } else {
                            clear(instance_ptr);
                            clear(class_ptr);
                        }
                        clear(class_ptr);
                        clear(instance_ptr);
                        assert_eq!(marker_refs(), 1);
                        assert_eq!(
                            super::super::layout::class_field_layout_bits(class_ptr),
                            layout
                        );
                        assert_eq!(
                            super::super::class_storage::ClassReferenceSlot::SlotDeclaration
                                .load(class_ptr),
                            slots
                        );
                        // The instance is now the last external class owner.
                        // Terminal instance release must still use its sealed rows.
                        dec_ref_bits(py, class);
                        dec_ref_bits(py, instance);
                        assert_eq!(marker_refs(), 1);
                        dec_ref_bits(py, marker_bits);
                        dec_ref_bits(py, parent);
                        assert!(!exception_pending(py));
                    }
                }
            }
        });
    }

    #[test]
    fn retired_class_has_no_live_slot_policy() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            unsafe {
                let class =
                    slotted_class(py, b"RetiredSlotPolicy", builtin_classes(py).object, &[]);
                let ptr = obj_from_bits(class).as_ptr().unwrap();
                assert!(super::super::layout::class_slot_policy(ptr).is_some());
                let edges = super::super::class_storage::detach_class_references(
                    ptr,
                    super::super::class_storage::ClassReferenceRelease::Terminal,
                );
                assert!(super::super::layout::class_slot_policy(ptr).is_none());
                assert!(matches!(
                    class_slot_declaration(ptr),
                    ClassSlotDeclaration::Absent
                ));
                for edge in edges {
                    dec_ref_bits(py, edge);
                }
                dec_ref_bits(py, class);
            }
        });
    }

    #[test]
    fn managed_slots_preserve_hidden_and_duplicate_physical_owners() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            unsafe {
                let base =
                    slotted_class(py, b"PhysicalListBase", builtin_classes(py).list, &[b"x"]);
                let child = slotted_class(py, b"PhysicalListChild", base, &[b"x", b"x"]);
                let base_ptr = obj_from_bits(base).as_ptr().unwrap();
                let child_ptr = obj_from_bits(child).as_ptr().unwrap();
                let rows: Vec<_> = with_fields(py, child_ptr, |fields| fields.collect());
                assert_eq!(rows.len(), 3);
                assert!(rows.iter().all(|field| field.kind.is_declared_slot()));
                assert!(rows.windows(2).all(|pair| pair[0].offset < pair[1].offset));
                for field in &rows {
                    assert_eq!(
                        field_at_offset(child_ptr, field.offset).unwrap().offset,
                        field.offset
                    );
                }
                let x = dynamic_attr_name_bits(py, b"x").unwrap();
                let base_descriptor = dict_get_in_place(
                    py,
                    obj_from_bits(class_dict_bits(base_ptr)).as_ptr().unwrap(),
                    x,
                )
                .unwrap()
                .unwrap();
                let child_descriptor = dict_get_in_place(
                    py,
                    obj_from_bits(class_dict_bits(child_ptr)).as_ptr().unwrap(),
                    x,
                )
                .unwrap()
                .unwrap();
                let object = alloc_instance_for_class(py, child_ptr);
                assert!(obj_from_bits(object).as_ptr().is_some());
                let base_value = MoltObject::from_int(11).bits();
                let child_value = MoltObject::from_int(22).bits();
                crate::builtins::types::native_descriptor_mutate(
                    py,
                    base_descriptor,
                    object,
                    Some(base_value),
                )
                .unwrap();
                let missing = crate::builtins::types::native_descriptor_get(
                    py,
                    child_descriptor,
                    Some(object),
                    None,
                );
                assert!(missing.is_err());
                assert!(exception_pending(py));
                clear_exception(py);
                crate::builtins::types::native_descriptor_mutate(
                    py,
                    child_descriptor,
                    object,
                    Some(child_value),
                )
                .unwrap();
                assert_eq!(
                    crate::builtins::types::native_descriptor_get(
                        py,
                        base_descriptor,
                        Some(object),
                        None
                    )
                    .unwrap(),
                    base_value
                );
                assert_eq!(
                    crate::builtins::types::native_descriptor_get(
                        py,
                        child_descriptor,
                        Some(object),
                        None
                    )
                    .unwrap(),
                    child_value
                );
                crate::builtins::types::native_descriptor_mutate(py, base_descriptor, object, None)
                    .unwrap();
                let missing = crate::builtins::types::native_descriptor_get(
                    py,
                    base_descriptor,
                    Some(object),
                    None,
                );
                assert!(missing.is_err());
                assert!(exception_pending(py));
                clear_exception(py);
                assert_eq!(
                    crate::builtins::types::native_descriptor_get(
                        py,
                        child_descriptor,
                        Some(object),
                        None
                    )
                    .unwrap(),
                    child_value
                );
                dec_ref_bits(py, object);
                dec_ref_bits(py, x);
                dec_ref_bits(py, child);
                dec_ref_bits(py, base);
                assert!(!exception_pending(py));
            }
        });
    }

    #[test]
    fn exact_dict_backing_preserves_boxed_identity_without_registration() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            unsafe {
                let key = MoltObject::from_int(7).bits();
                let value = MoltObject::from_int(11).bits();
                let ptr = crate::alloc_dict_with_pairs(py, &[key, value]);
                assert!(!ptr.is_null());
                let bits = MoltObject::from_ptr(ptr).bits();
                let refs = (*crate::header_from_obj_ptr(ptr)).ref_count_snapshot();
                // Ordinary boxed references decode without registry membership.
                // Remove only this owned dictionary to detect fresh registration.
                let _ = molt_obj_model::release_ptr(ptr);
                assert!(!molt_obj_model::is_registered_ptr(ptr));
                for _ in 0..2 {
                    assert_eq!(
                        super::super::ops::dict_backing_bits(py, bits),
                        Ok(Some(bits))
                    );
                    assert!(!molt_obj_model::is_registered_ptr(ptr));
                    assert_eq!(
                        (*crate::header_from_obj_ptr(ptr)).ref_count_snapshot(),
                        refs
                    );
                }
                assert_eq!(obj_from_bits(bits).as_ptr(), Some(ptr));
                assert_eq!(crate::dict_get_in_place(py, ptr, key).unwrap(), Some(value));
                assert!(!exception_pending(py));
                dec_ref_bits(py, bits);
            }
        });
    }

    #[test]
    fn dict_shape_tail_and_declared_rows_have_disjoint_owners() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            unsafe {
                let class = slotted_class(py, b"PhysicalDict", builtin_classes(py).dict, &[b"x"]);
                let class_ptr = obj_from_bits(class).as_ptr().unwrap();
                let object = alloc_instance_for_class(py, class_ptr);
                let ptr = obj_from_bits(object).as_ptr().unwrap();
                let tail = super::super::layout::dict_subclass_storage_slot(ptr).unwrap();
                let backing = super::super::ops::dict_backing_bits(py, object)
                    .unwrap()
                    .unwrap();
                assert_eq!(*tail, backing);
                assert_eq!(
                    super::super::ops::dict_backing_bits(py, object),
                    Ok(Some(backing))
                );
                assert_eq!(*tail, backing);
                with_fields(py, class_ptr, |fields| {
                    for field in fields {
                        assert!(
                            field.offset + SEQUENCE_STORAGE_WORD_BYTES
                                <= tail as usize - ptr as usize
                        );
                    }
                });
                // Corrupt non-dictionary storage must be reported, never replaced
                // with a second owner that hides the broken physical invariant.
                *tail = MoltObject::from_int(99).bits();
                dec_ref_bits(py, backing);
                assert!(super::super::ops::dict_backing_bits(py, object).is_err());
                assert!(exception_pending(py));
                assert_eq!(*tail, MoltObject::from_int(99).bits());
                clear_exception(py);
                *tail = 0;
                dec_ref_bits(py, object);
                dec_ref_bits(py, class);
            }
        });
    }
}
