//! One namespace-to-physical-slot resolver for readiness and type mutation.
//! Names, ABI groups and typed dispatchers belong to SLOT_WRAPPER_DEFS.
use super::slot_wrappers::{SlotWrapperDef, declarations_for_name};
use super::*;
use crate::abi_types::*;
use crate::api::{errors, refcount::OwnedPyObject, sequences, strings};
use crate::hooks::NativeProtocolMask;
use molt_codegen_abi::NameId;

pub(crate) struct Mutation {
    root: OwnedPyObject,
    changed: OwnedPyObject,
    groups: Vec<(SlotWrapper, Vec<(&'static SlotWrapperDef, OwnedPyObject)>)>,
}

unsafe fn lookup_current(
    bridge: &crate::bridge::ObjectBridge,
    tp: *mut PyTypeObject,
    key: *mut PyObject,
    owners: &mut Vec<OwnedPyObject>,
) -> Result<(*mut PyObject, *mut PyTypeObject), crate::ErrorIndicatorSet> {
    unsafe {
        let mro = (*tp).tp_mro;
        if mro.is_null() {
            errors::PyErr_SetString(
                (&raw mut PyExc_SystemError).cast(),
                c"native slot mutation requires a ready type MRO".as_ptr(),
            );
            return Err(crate::ErrorIndicatorSet);
        }
        owners.push(OwnedPyObject::from_borrowed(mro));
        let count = sequences::PyTuple_Size(mro);
        if count < 0 {
            return Err(crate::ErrorIndicatorSet);
        }
        for index in 0..count {
            let base = sequences::PyTuple_GetItem(mro, index).cast::<PyTypeObject>();
            if base.is_null() {
                return Err(crate::ErrorIndicatorSet);
            }
            let value = type_namespace_lookup_with_bridge(bridge, base, key)?;
            if !value.is_null() {
                owners.push(OwnedPyObject::from_borrowed(value));
                return Ok((value, base));
            }
        }
        Ok((ptr::null_mut(), ptr::null_mut()))
    }
}

/// A slot wrapper that a class finds under the name of a slot row.
struct FoundWrapper {
    /// The native function to use as it is: the wrapper has the row's adapter
    /// and belongs to a base of the class.
    function: Option<*mut c_void>,
}

/// None when the descriptor is no slot wrapper of the row's name. A runtime
/// wrapper retains its declared owner. `native` says that the walked class is
/// native too.
unsafe fn found_wrapper(
    bridge: &crate::bridge::ObjectBridge,
    tp: *mut PyTypeObject,
    native: bool,
    descriptor: *mut PyObject,
    row: &SlotWrapperDef,
) -> Result<Option<FoundWrapper>, crate::ErrorIndicatorSet> {
    unsafe {
        if (*descriptor).ob_type == &raw mut PyWrapperDescr_Type {
            let wrapper = descriptor.cast::<PyWrapperDescrObject>();
            let base = (*wrapper).d_base;
            if !base.is_null() && !(*base).name.is_null() {
                let name = std::ffi::CStr::from_ptr((*base).name).to_bytes();
                if NameId::from_bytes(name) != Some(row.name) {
                    return Ok(None);
                }
                let usable = (*base).has_same_adapter(&row.base)
                    && PyType_IsSubtype(tp, (*wrapper).d_common.d_type) != 0;
                return Ok(Some(FoundWrapper {
                    function: usable.then_some((*wrapper).d_wrapped),
                }));
            }
        }
        // The runtime owns this wrapper: its class and name are its identity.
        let Some(descriptor) = bridge.molt_handle_for_pyobj(descriptor) else {
            return Ok(None);
        };
        let owner =
            (crate::hooks::hooks_or_stubs().builtin_slot_owner)(descriptor.bits(), row.name as u16);
        let crate::hooks::DecodedHandleResult::Ok(owner) = owner.decode() else {
            return Ok(None);
        };
        let mro = (*tp).tp_mro;
        for index in 0..sequences::PyTuple_Size(mro) {
            let base = sequences::PyTuple_GetItem(mro, index).cast::<PyTypeObject>();
            if base.is_null()
                || bridge
                    .molt_handle_for_pyobj(base.cast())
                    .map(|value| value.bits())
                    != Some(owner)
            {
                continue;
            }
            // The shell of a runtime class can hold dispatchers or nothing. Its
            // declared mask then says which slots the class fills.
            let shell = !bridge.type_uses_runtime_slots(base);
            let c_function = |made: &SlotWrapperDef| {
                let function = slot_wrapper_ptr(base, made.slot);
                (shell && !function.is_null() && function != made.base.function).then_some(function)
            };
            if native {
                // A native class inherits each slot as it is.
                return Ok(Some(FoundWrapper {
                    function: c_function(row),
                }));
            }
            // `add_operators` makes the wrapper from the first slot of the name
            // that the base fills. A later slot takes its function when the
            // adapters agree: a dict subclass gets both length slots.
            let mask = declared_protocols(owner)?;
            let made = declarations_for_name(row.name).find(|made| {
                c_function(made).is_some()
                    || protocol_slot(made.slot)
                        .is_some_and(|slot| mask.is_some_and(|mask| mask.contains(slot)))
            });
            return Ok(Some(FoundWrapper {
                function: made
                    .filter(|made| made.base.has_same_adapter(&row.base))
                    .map(|made| c_function(made).unwrap_or(row.base.function)),
            }));
        }
        Ok(Some(FoundWrapper { function: None }))
    }
}

/// Whether a Python `__new__` constructs `tp`. A deleted one never gives the
/// native slot back. A runtime class owns that fact; a C type has it in its own
/// `tp_new`, which CPython's `update_one_slot` keeps.
unsafe fn has_python_constructor(
    bridge: &crate::bridge::ObjectBridge,
    tp: *mut PyTypeObject,
    dispatcher: *mut c_void,
) -> bool {
    if !bridge.type_uses_runtime_slots(tp) {
        let slot = SlotWrapper::Direct(DirectSlot::New);
        return unsafe { slot_wrapper_ptr(tp, slot) } == dispatcher;
    }
    bridge
        .molt_handle_for_pyobj(tp.cast())
        .is_some_and(|class| {
            let field = crate::hooks::TypeMetadataField::PythonConstructor;
            let answer =
                unsafe { (crate::hooks::hooks_or_stubs().type_metadata)(class.bits(), field) };
            matches!(answer.decode(), crate::hooks::DecodedHandleResult::Ok(_))
        })
}

/// Restrict only actual runtime native declarations. Ordinary Python classes
/// derive their protocols from special methods even when a native base exposes
/// only one of the same-name slots (e.g. dict/set subclasses have both lengths).
unsafe fn native_protocols(
    bridge: &crate::bridge::ObjectBridge,
    tp: *mut PyTypeObject,
) -> Result<Option<NativeProtocolMask>, crate::ErrorIndicatorSet> {
    if !bridge.type_uses_runtime_slots(tp) {
        return Ok(None);
    }
    match bridge.molt_handle_for_pyobj(tp.cast()) {
        Some(class) => unsafe { declared_protocols(class.bits()) },
        None => Ok(None),
    }
}

/// The slots that a native class declares for itself. None for a heap class.
unsafe fn declared_protocols(
    class: u64,
) -> Result<Option<NativeProtocolMask>, crate::ErrorIndicatorSet> {
    unsafe {
        match (crate::hooks::hooks_or_stubs().type_metadata)(
            class,
            crate::hooks::TypeMetadataField::NativeProtocolSlots,
        )
        .decode()
        {
            crate::hooks::DecodedHandleResult::Missing => Ok(None),
            crate::hooks::DecodedHandleResult::Error => {
                errors::check_native_status(-1, "native protocol declarations");
                Err(crate::ErrorIndicatorSet)
            }
            crate::hooks::DecodedHandleResult::Ok(bits) => {
                let protocols = molt_lang_obj_model::MoltObject::from_bits(bits)
                    .as_int()
                    .and_then(|value| u64::try_from(value).ok())
                    .and_then(NativeProtocolMask::from_word);
                errors::with_preserved_error(|| (crate::hooks::hooks_or_stubs().dec_ref)(bits));
                match protocols {
                    Some(mask) => Ok(Some(mask)),
                    None => {
                        errors::check_native_status(-1, "invalid native protocol declarations");
                        Err(crate::ErrorIndicatorSet)
                    }
                }
            }
        }
    }
}

fn protocol_slot(slot: SlotWrapper) -> Option<crate::hooks::NativeProtocolSlot> {
    use crate::hooks::NativeProtocolSlot as P;
    Some(match slot {
        SlotWrapper::Sequence(SequenceSlot::Length) => P::SequenceLength,
        SlotWrapper::Sequence(SequenceSlot::Concat) => P::SequenceConcat,
        SlotWrapper::Sequence(SequenceSlot::Repeat) => P::SequenceRepeat,
        SlotWrapper::Sequence(SequenceSlot::Item) => P::SequenceItem,
        SlotWrapper::Sequence(SequenceSlot::AssItem) => P::SequenceAssignItem,
        SlotWrapper::Sequence(SequenceSlot::Contains) => P::SequenceContains,
        SlotWrapper::Sequence(SequenceSlot::InPlaceConcat) => P::SequenceInPlaceConcat,
        SlotWrapper::Sequence(SequenceSlot::InPlaceRepeat) => P::SequenceInPlaceRepeat,
        SlotWrapper::Mapping(MappingSlot::Length) => P::MappingLength,
        SlotWrapper::Mapping(MappingSlot::Subscript) => P::MappingSubscript,
        SlotWrapper::Mapping(MappingSlot::AssSubscript) => P::MappingAssignSubscript,
        _ => return None,
    })
}

pub(crate) fn slot_name(bytes: &[u8]) -> Option<NameId> {
    NameId::from_bytes(bytes).filter(|&name| declarations_for_name(name).next().is_some())
}

/// The masks of the native classes that `tp` inherits from.
unsafe fn inherited_protocols(
    bridge: &crate::bridge::ObjectBridge,
    tp: *mut PyTypeObject,
) -> Result<Vec<NativeProtocolMask>, crate::ErrorIndicatorSet> {
    let mut masks = Vec::new();
    unsafe {
        let mro = (*tp).tp_mro;
        for index in 0..sequences::PyTuple_Size(mro) {
            if let Some(base) = bridge.molt_handle_for_pyobj(sequences::PyTuple_GetItem(mro, index))
            {
                masks.extend(declared_protocols(base.bits())?);
            }
        }
    }
    Ok(masks)
}

/// A wrapper for one ABI must not manufacture another when exactly one of the
/// same-name declaring slots currently exists (CPython resolve_slotdups). A
/// slot that a native base declares exists, also when its shell is empty.
unsafe fn unique_existing_slot(
    tp: *mut PyTypeObject,
    inherited: &[NativeProtocolMask],
    name: NameId,
) -> Option<SlotWrapper> {
    unsafe {
        let mut unique = None;
        for row in declarations_for_name(name) {
            if !slot_wrapper_ptr(tp, row.slot).is_null()
                || protocol_slot(row.slot)
                    .is_some_and(|slot| inherited.iter().any(|mask| mask.contains(slot)))
            {
                if unique.is_some_and(|slot| slot != row.slot) {
                    return None;
                }
                unique = Some(row.slot);
            }
        }
        unique
    }
}

/// Allocate canonical declaration names before dictionary commit. The actual
/// hierarchy and bindings must be read AFTER callback-capable key comparison.
pub(crate) unsafe fn prepare(
    tp: *mut PyTypeObject,
    name: *mut PyObject,
    slot_name: Option<NameId>,
) -> Result<Mutation, crate::ErrorIndicatorSet> {
    let mut slots = Vec::new();
    if let Some(slot_name) = slot_name {
        for declaration in declarations_for_name(slot_name) {
            if !slots.contains(&declaration.slot) {
                slots.push(declaration.slot);
            }
        }
    }
    unsafe { prepare_slots(tp, name, slots) }
}

/// CPython fixup_slot_dispatchers and update_slot share update_one_slot. A
/// managed class already owns its Python declarations; physical readiness
/// resolves every canonical group without publishing native wrappers into it.
pub(crate) unsafe fn initialize(
    bridge: &crate::bridge::ObjectBridge,
    tp: *mut PyTypeObject,
) -> c_int {
    unsafe {
        let mut slots = Vec::new();
        for row in SLOT_WRAPPER_DEFS {
            if !slots.contains(&row.slot) {
                slots.push(row.slot);
            }
        }
        let mutation = match prepare_slots(tp, ptr::null_mut(), slots) {
            Ok(mutation) => mutation,
            Err(crate::ErrorIndicatorSet) => return -1,
        };
        let class = bridge
            .molt_handle_for_pyobj(tp.cast())
            .map(|value| value.bits());
        let mut owners = Vec::new();
        mutation.publish_bound(bridge, class, &mut owners)
    }
}

unsafe fn prepare_slots(
    tp: *mut PyTypeObject,
    name: *mut PyObject,
    slots: Vec<SlotWrapper>,
) -> Result<Mutation, crate::ErrorIndicatorSet> {
    unsafe {
        let root = OwnedPyObject::from_borrowed(tp.cast());
        let changed = OwnedPyObject::from_borrowed(name);
        let mut groups = Vec::new();
        for slot in slots {
            let mut declarations = Vec::new();
            for row in SLOT_WRAPPER_DEFS {
                if row.slot == slot {
                    let key =
                        OwnedPyObject::from_owned(strings::PyUnicode_FromString(row.base.name));
                    if key.as_ptr().is_null() {
                        return Err(crate::ErrorIndicatorSet);
                    }
                    declarations.push((row, key));
                }
            }
            groups.push((slot, declarations));
        }
        Ok(Mutation {
            root,
            changed,
            groups,
        })
    }
}

impl Mutation {
    /// CPython update_slot runs after dictionary commit and cache invalidation.
    /// Retain all looked-up owners until the complete affected hierarchy has
    /// published. MRO lookup errors are suppressed per update_one_slot; errors
    /// checking subclass shadowing propagate, with the namespace committed.
    pub(crate) unsafe fn publish(&self) -> c_int {
        let mut owners = Vec::new();
        unsafe { self.publish_bound(&GLOBAL_BRIDGE, None, &mut owners) }
    }

    pub(crate) unsafe fn publish_for_runtime(
        &self,
        class: u64,
        owners: &mut Vec<OwnedPyObject>,
    ) -> c_int {
        unsafe { self.publish_bound(&GLOBAL_BRIDGE, Some(class), owners) }
    }

    fn root_is_bound(&self, bridge: &crate::bridge::ObjectBridge, class: Option<u64>) -> bool {
        class.is_none_or(|class| {
            bridge
                .molt_handle_for_pyobj(self.root.as_ptr())
                .map(|handle| handle.bits())
                == Some(class)
        })
    }

    unsafe fn publish_bound(
        &self,
        bridge: &crate::bridge::ObjectBridge,
        class: Option<u64>,
        owners: &mut Vec<OwnedPyObject>,
    ) -> c_int {
        unsafe {
            if self.groups.is_empty() {
                return 0;
            }
            let tp = self.root.as_ptr().cast::<PyTypeObject>();
            let name = self.changed.as_ptr();
            let Some(root) = type_identity(&mut TYPE_SUBCLASSES.lock(), tp) else {
                return -1;
            };
            let mut work = vec![root];
            let mut seen = HashSet::new();
            'hierarchy: while let Some(identity) = work.pop() {
                if !seen.insert(identity) {
                    continue;
                }
                let Some(current) = identity.live_type(&TYPE_SUBCLASSES.lock()) else {
                    continue;
                };
                let Some(owner) = OwnedPyObject::try_from_borrowed(current.cast()) else {
                    continue;
                };
                owners.push(owner);
                if !self.root_is_bound(bridge, class) {
                    return 0;
                }
                let current_binding = bridge.molt_handle_for_pyobj(current.cast());
                if current != tp {
                    let shadow = match type_namespace_lookup_with_bridge(bridge, current, name) {
                        Ok(shadow) => shadow,
                        Err(crate::ErrorIndicatorSet) => return -1,
                    };
                    if !self.root_is_bound(bridge, class) {
                        return 0;
                    }
                    if bridge.molt_handle_for_pyobj(current.cast()) != current_binding {
                        continue;
                    }
                    if !shadow.is_null() {
                        continue;
                    }
                }
                let protocols = match native_protocols(bridge, current) {
                    Ok(protocols) => protocols,
                    Err(crate::ErrorIndicatorSet) => return -1,
                };
                let inherited = match inherited_protocols(bridge, current) {
                    Ok(masks) => masks,
                    Err(crate::ErrorIndicatorSet) => return -1,
                };
                if !self.root_is_bound(bridge, class) {
                    return 0;
                }
                if bridge.molt_handle_for_pyobj(current.cast()) != current_binding
                    || identity.live_type(&TYPE_SUBCLASSES.lock()) != Some(current)
                {
                    continue;
                }
                for (slot, declarations) in &self.groups {
                    let storage = slot_wrapper_storage(current, *slot);
                    if storage.is_null() {
                        continue;
                    }
                    let restricted = protocol_slot(*slot).is_some_and(|protocol| {
                        protocols.is_some_and(|mask| !mask.contains(protocol))
                    });
                    let mut blocked_native_declaration = false;
                    let mut specific: *mut c_void = ptr::null_mut();
                    let mut generic: *mut c_void = ptr::null_mut();
                    let mut use_generic = false;
                    for (row, key) in declarations {
                        let (descriptor, declaring_type) =
                            match lookup_current(bridge, current, key.as_ptr(), owners) {
                                Ok(value) => value,
                                Err(crate::ErrorIndicatorSet) => {
                                    errors::PyErr_Clear();
                                    (ptr::null_mut(), ptr::null_mut())
                                }
                            };
                        if !self.root_is_bound(bridge, class) {
                            return 0;
                        }
                        if bridge.molt_handle_for_pyobj(current.cast()) != current_binding
                            || identity.live_type(&TYPE_SUBCLASSES.lock()) != Some(current)
                        {
                            continue 'hierarchy;
                        }
                        if descriptor.is_null() {
                            if *slot == SlotWrapper::Direct(DirectSlot::IterNext) {
                                specific = native_slot_dispatch::next_not_implemented as *const ()
                                    as *mut c_void;
                            }
                            continue;
                        }
                        // Exact native policy constrains this class's own
                        // declarations. A native subtype can inherit only a
                        // slot actually present on the namespace that supplied
                        // the resolved method; MRO mask unions would resurrect
                        // slots disabled by a nearer native declaration.
                        if restricted
                            && (declaring_type == current
                                || slot_wrapper_ptr(declaring_type, *slot).is_null())
                        {
                            // One slot may have several names (__mul__/__rmul__).
                            // An excluded declaration blocks the entire slot,
                            // even when another name reaches a more distant base.
                            blocked_native_declaration = true;
                            continue;
                        }
                        if descriptor == &raw mut Py_None
                            && *slot == SlotWrapper::Direct(DirectSlot::Hash)
                        {
                            specific = PyObject_HashNotImplemented as *const () as *mut c_void;
                        } else if *slot == SlotWrapper::Direct(DirectSlot::New)
                            && object_construction::is_new_wrapper(descriptor)
                        {
                            // CPython update_one_slot: the C __new__ wrapper
                            // preserves the already selected native constructor.
                            specific = slot_wrapper_ptr(current, *slot);
                        } else if *slot == SlotWrapper::Direct(DirectSlot::New)
                            && has_python_constructor(bridge, current, row.base.function)
                        {
                            use_generic = true;
                            generic = row.base.function;
                        } else if let Some(wrapper) = match found_wrapper(
                            bridge,
                            current,
                            protocols.is_some(),
                            descriptor,
                            row,
                        ) {
                            Ok(wrapper) => wrapper,
                            Err(crate::ErrorIndicatorSet) => return -1,
                        } {
                            if protocols.is_some()
                                || unique_existing_slot(current, &inherited, row.name)
                                    .is_none_or(|unique| unique == *slot)
                            {
                                generic = row.base.function;
                            }
                            match wrapper.function {
                                Some(function) if specific.is_null() || specific == function => {
                                    specific = function;
                                }
                                _ => use_generic = true,
                            }
                        } else {
                            use_generic = true;
                            generic = row.base.function;
                        }
                    }
                    let target = if blocked_native_declaration {
                        ptr::null_mut()
                    } else if !specific.is_null() && !use_generic {
                        specific
                    } else {
                        generic
                    };
                    // Lookup can invoke equality/descriptors and replace a
                    // protocol table. Resolve the live destination only after
                    // identity validation, while the exact owner is retained.
                    let storage = slot_wrapper_storage(current, *slot);
                    if storage.is_null() {
                        continue;
                    }
                    storage.write(target);
                    if *slot == SlotWrapper::Direct(DirectSlot::Call)
                        && target == native_slot_dispatch::dispatcher(*slot)
                    {
                        (*current).tp_flags &= !Py_TPFLAGS_HAVE_VECTORCALL;
                    }
                }
                if !self.root_is_bound(bridge, class) {
                    return 0;
                }
                if bridge.molt_handle_for_pyobj(current.cast()) != current_binding {
                    continue;
                }
                if name.is_null() {
                    continue;
                }
                let mut registry = TYPE_SUBCLASSES.lock();
                if let Some(children) = registry.subclasses.get_mut(&identity) {
                    children.compact();
                    work.extend(children.order.iter().rev().copied());
                }
            }
            0
        }
    }
}
