//! Physical exception storage behind the shared Python exception protocol.
//! The foreign wrapper remains the identity owner; field projections are
//! explicitly owned and never masquerade as borrows from native storage.

use super::*;
use crate::BuiltinExc;
use crate::object::foreign::NativeObjectOwner;
use molt_cpython_abi::{
    abi_types as cabi,
    api::{errors as cerrors, refcount as cref},
    bridge::GLOBAL_BRIDGE,
};

fn fail<T: ExceptionSentinel>(py: &PyToken<'_>, kind: BuiltinExc, message: &str) -> T {
    if exception_pending(py) {
        T::exception_sentinel()
    } else {
        raise_exception(py, kind, message)
    }
}

/// One semantic reference held across Python callbacks. Ordinary retirement
/// keeps the operation error visible to native deallocators; managed finalizers
/// own their explicit saved-error boundary.
pub(crate) struct ExceptionValue<'a, 'py> {
    pub(crate) py: &'a PyToken<'py>,
    bits: u64,
}

impl<'a, 'py> ExceptionValue<'a, 'py> {
    /// Take custody of an already-owned reference.
    pub(crate) fn adopt(py: &'a PyToken<'py>, bits: u64) -> Self {
        Self { py, bits }
    }

    /// Pin a borrowed reference for the guard's lifetime.
    pub(crate) fn pin(py: &'a PyToken<'py>, bits: u64) -> Self {
        inc_ref_bits(py, bits);
        Self { py, bits }
    }

    pub(crate) fn bits(&self) -> u64 {
        self.bits
    }

    /// Transfer the owned reference to the caller.
    pub(crate) fn into_bits(self) -> u64 {
        let bits = self.bits;
        std::mem::forget(self);
        bits
    }
}

impl Drop for ExceptionValue<'_, '_> {
    fn drop(&mut self) {
        dec_ref_bits(self.py, self.bits);
    }
}

/// A checked exception's physical representation. Field policy and offsets
/// remain owned by the shared exception schema and the existing C-API writers.
#[derive(Clone, Copy)]
pub(crate) enum ExceptionStorage {
    Managed(*mut u8),
    Native(*mut cabi::PyObject),
}

impl ExceptionStorage {
    pub(crate) fn for_exception(py: &PyToken<'_>, bits: u64) -> Option<Self> {
        if !exception_is_instance(py, bits) {
            return None;
        }
        let object = obj_from_bits(bits).as_ptr()?;
        Some(if unsafe { object_type_id(object) } == TYPE_ID_EXCEPTION {
            Self::Managed(object)
        } else {
            Self::Native(std::ptr::with_exposed_provenance_mut(unsafe {
                crate::object::foreign::foreign_ptr_from_obj(object)
            }))
        })
    }

    /// The receiver's concrete root is independent of descriptor ownership.
    pub(crate) fn layout_root(self, py: &PyToken<'_>) -> ExceptionLayoutRoot {
        unsafe {
            match self {
                Self::Managed(ptr) => exception_layout_root_for_class(py, object_class_bits(ptr))
                    .unwrap_or(ExceptionLayoutRoot::Base),
                Self::Native(ptr) => cabi::exception_layout_root_for_type((*ptr).ob_type)
                    .expect("admitted native exception layout"),
            }
        }
    }

    /// Run the declaring initializer against admitted physical storage. The
    /// shared BaseException prefix is an args update, never a typed-tail init.
    /// Native typed parsing stays owned by the existing C exception initializer.
    pub(crate) fn initialize(
        self,
        py: &PyToken<'_>,
        receiver: u64,
        owner_root: ExceptionLayoutRoot,
        args: u64,
        names: &[u64],
        values: &[u64],
    ) -> Option<()> {
        if exception_pending(py) || unsafe { !cerrors::PyErr_Occurred().is_null() } {
            return None;
        }
        if names.len() != values.len() {
            return fail(py, BuiltinExc::SystemError, "malformed exception keywords");
        }
        if owner_root != ExceptionLayoutRoot::Base && owner_root != self.layout_root(py) {
            return fail(
                py,
                BuiltinExc::TypeError,
                "exception initializer requires compatible physical storage",
            );
        }
        if let Self::Managed(ptr) = self
            && owner_root != ExceptionLayoutRoot::Base
            && unsafe { exception_layout_kind(ptr) } != owner_root.kind()
        {
            return fail(
                py,
                BuiltinExc::TypeError,
                "exception initializer requires compatible physical storage",
            );
        }
        // The one rule for the call of a builtin `__init__`, for a constructor
        // and for an explicit call. `OSError.__init__` ignores a call that
        // `__new__` read. An initializer without keywords names the receiver.
        // The C initializer of a typed native exception owns the same rule.
        let stores_args = matches!(
            owner_root,
            ExceptionLayoutRoot::Base | ExceptionLayoutRoot::BaseExceptionGroup
        );
        if stores_args || matches!(self, Self::Managed(_)) {
            let class = type_of_bits(py, receiver);
            if owner_root == ExceptionLayoutRoot::OSError && !init_reads_call(py, class).ok()? {
                return Some(());
            }
            if owner_root.kind().constructor_keyword_owner().is_none()
                && crate::call::class_init::reject_builtin_exception_keywords(py, class, names)
            {
                return None;
            }
        }
        if stores_args {
            return self.publish(py, ExceptionFieldSlot::Args, args);
        }
        match self {
            Self::Managed(ptr) => {
                let initialized = if names.is_empty() {
                    unsafe { exception_reinitialize_from_args(py, ptr, args) }
                } else {
                    unsafe { exception_reinit_default_message(py, ptr, args, &[]) }
                };
                if let Err(message) = initialized {
                    return fail(py, BuiltinExc::SystemError, message);
                }
                if !names.is_empty() {
                    let owner = exception_class_bits(py, owner_root.owner_kind());
                    crate::call::class_init::apply_builtin_exception_keywords(
                        py,
                        owner,
                        MoltObject::from_ptr(ptr).bits(),
                        names,
                        values,
                    );
                }
                (!exception_pending(py)).then_some(())
            }
            Self::Native(ptr) => unsafe {
                let args = cref::ProtectedPyObject::from_owned(
                    GLOBAL_BRIDGE.borrowed_handle_to_new_pyobj(args),
                );
                if args.as_ptr().is_null() {
                    crate::cpython_abi_hooks::propagate_native_failure(
                        py,
                        "exception initializer argument projection",
                    );
                    return None;
                }
                let keywords = cref::ProtectedPyObject::from_owned(if names.is_empty() {
                    std::ptr::null_mut()
                } else {
                    molt_cpython_abi::api::mapping::PyDict_New()
                });
                if !names.is_empty() && keywords.as_ptr().is_null() {
                    crate::cpython_abi_hooks::propagate_native_failure(
                        py,
                        "exception initializer keyword allocation",
                    );
                    return None;
                }
                for (&name, &value) in names.iter().zip(values) {
                    let name = cref::ProtectedPyObject::from_owned(
                        GLOBAL_BRIDGE.borrowed_handle_to_new_pyobj(name),
                    );
                    if name.as_ptr().is_null() {
                        crate::cpython_abi_hooks::propagate_native_failure(
                            py,
                            "exception initializer keyword-name projection",
                        );
                        return None;
                    }
                    let value = cref::ProtectedPyObject::from_owned(
                        GLOBAL_BRIDGE.borrowed_handle_to_new_pyobj(value),
                    );
                    if value.as_ptr().is_null()
                        || molt_cpython_abi::api::mapping::PyDict_SetItem(
                            keywords.as_ptr(),
                            name.as_ptr(),
                            value.as_ptr(),
                        ) != 0
                    {
                        crate::cpython_abi_hooks::propagate_native_failure(
                            py,
                            "exception initializer keyword projection",
                        );
                        return None;
                    }
                }
                let status =
                    cerrors::molt_native_exception_init(ptr, args.as_ptr(), keywords.as_ptr());
                if status != 0 || !cerrors::PyErr_Occurred().is_null() {
                    crate::cpython_abi_hooks::propagate_native_failure(
                        py,
                        "native exception initializer",
                    );
                    return None;
                }
                Some(())
            },
        }
    }

    pub(crate) fn typed_field<'a, 'py>(
        self,
        py: &'a PyToken<'py>,
        field: ExceptionTypedField,
    ) -> Option<ExceptionValue<'a, 'py>> {
        match self {
            Self::Managed(ptr) => match exception_typed_field_get(py, ptr, field) {
                Some(Ok(bits)) => Some(ExceptionValue::adopt(py, bits)),
                Some(Err(name)) => fail(py, BuiltinExc::AttributeError, name),
                None => fail(
                    py,
                    BuiltinExc::SystemError,
                    "exception field is absent from its layout",
                ),
            },
            Self::Native(ptr) => unsafe {
                let Some(layout) = cabi::exception_layout_for_type((*ptr).ob_type) else {
                    return fail(
                        py,
                        BuiltinExc::SystemError,
                        "exception has no native layout",
                    );
                };
                let Some(policy) = layout.field_policy(field) else {
                    return fail(
                        py,
                        BuiltinExc::SystemError,
                        "exception field is absent from its layout",
                    );
                };
                if policy.storage == ExceptionFieldStorage::PySsize {
                    let Some(offset) = cabi::exception_typed_field_offset(field) else {
                        return fail(
                            py,
                            BuiltinExc::SystemError,
                            "exception field has no native offset",
                        );
                    };
                    let raw = *ptr.cast::<u8>().add(offset as usize).cast::<isize>();
                    if policy.missing_read == ExceptionMissingRead::AttributeError && raw == -1 {
                        return fail(py, BuiltinExc::AttributeError, policy.diagnostic_name());
                    }
                    return Some(ExceptionValue::adopt(py, int_bits_from_i64(py, raw as i64)));
                }
                let Some(slot) = cabi::exception_typed_object_slot(ptr.cast(), layout, field)
                else {
                    return fail(
                        py,
                        BuiltinExc::SystemError,
                        "exception field is absent from its layout",
                    );
                };
                let value = *slot;
                if value.is_null() {
                    return match policy.missing_read {
                        ExceptionMissingRead::None => {
                            Some(ExceptionValue::pin(py, MoltObject::none().bits()))
                        }
                        ExceptionMissingRead::AttributeError => {
                            fail(py, BuiltinExc::AttributeError, policy.diagnostic_name())
                        }
                    };
                }
                // Retain before conversion can publish a wrapper or run cleanup.
                cref::Py_INCREF(value);
                native_owned_value(py, value)
            },
        }
    }

    pub(crate) fn metadata<'a, 'py>(
        self,
        py: &'a PyToken<'py>,
        field: ExceptionFieldSlot,
    ) -> Option<ExceptionValue<'a, 'py>> {
        if matches!(field, ExceptionFieldSlot::Traceback)
            && let Self::Managed(ptr) = self
        {
            return Some(ExceptionValue::pin(
                py,
                crate::exception_materialize_traceback_bits(py, ptr)?,
            ));
        }
        self.read(py, field)
    }

    /// Retain a field before any callback may replace its native or managed
    /// owner. Traceback payloads stay lazy until a Python/C observer needs one.
    pub(crate) fn read<'a, 'py>(
        self,
        py: &'a PyToken<'py>,
        field: ExceptionFieldSlot,
    ) -> Option<ExceptionValue<'a, 'py>> {
        match self {
            Self::Managed(ptr) => {
                let bits = unsafe {
                    match field {
                        ExceptionFieldSlot::Args => exception_materialized_args_bits(py, ptr)?,
                        _ => *field.payload_slot().address(ptr),
                    }
                };
                Some(ExceptionValue::pin(py, bits))
            }
            Self::Native(ptr) => unsafe {
                // for_exception admitted the physical BaseException prefix.
                // Read storage without attribute dispatch or a pending-error
                // probe: callers may be observing this very raised exception.
                let value = native_field(ptr, field);
                if value.is_null() {
                    Some(ExceptionValue::pin(py, MoltObject::none().bits()))
                } else {
                    cref::Py_INCREF(value);
                    native_owned_value(py, value)
                }
            },
        }
    }

    pub(crate) fn suppress_context(self) -> bool {
        unsafe {
            match self {
                Self::Managed(ptr) => obj_from_bits(exception_suppress_bits(ptr))
                    .as_bool()
                    .unwrap_or(false),
                Self::Native(ptr) => {
                    (*ptr.cast::<cabi::PyBaseExceptionObject>()).suppress_context != 0
                }
            }
        }
    }

    /// Diagnostic names do not invoke Python or materialize a runtime class.
    pub(crate) fn class_name(self) -> String {
        unsafe {
            match self {
                Self::Managed(ptr) => string_obj_to_owned(obj_from_bits(exception_kind_bits(ptr)))
                    .unwrap_or_else(|| "<unknown>".into()),
                Self::Native(ptr) => {
                    let name = (*(*ptr).ob_type).tp_name;
                    if name.is_null() {
                        "<unknown>".into()
                    } else {
                        std::ffi::CStr::from_ptr(name)
                            .to_string_lossy()
                            .into_owned()
                    }
                }
            }
        }
    }

    pub(crate) fn publish(
        self,
        py: &PyToken<'_>,
        field: ExceptionFieldSlot,
        value: u64,
    ) -> Option<()> {
        // Projection runs without the incoming raised owner, but replacement
        // retires semantic fields only after that transaction restores it.
        let mut retired = None;
        let result = if matches!(self, Self::Native(_)) {
            with_saved_raised_exception(py, || {
                self.publish_inner(py, field, value, &mut retired).is_some()
            })
            .then_some(())
        } else {
            self.publish_inner(py, field, value, &mut retired)
        };
        drop(retired);
        result
    }

    fn publish_inner(
        self,
        py: &PyToken<'_>,
        field: ExceptionFieldSlot,
        value: u64,
        retired: &mut Option<NativeObjectOwner>,
    ) -> Option<()> {
        match self {
            Self::Managed(ptr) => {
                if matches!(field, ExceptionFieldSlot::Traceback) {
                    if !unsafe { exception_publish_field_slot(py, ptr, field, value) } {
                        return fail(
                            py,
                            BuiltinExc::SystemError,
                            "exception traceback publication failed",
                        );
                    }
                } else if let Err(message) =
                    exception_replace_field_bits(py, MoltObject::from_ptr(ptr).bits(), field, value)
                {
                    return fail(py, BuiltinExc::SystemError, message);
                }
                Some(())
            }
            Self::Native(ptr) => unsafe {
                // A native C exception exposes a real traceback pointer, so
                // convert the runtime's private lazy payload at this boundary.
                let materialized = if matches!(field, ExceptionFieldSlot::Traceback)
                    && traceback_payload_is_lazy(value)
                {
                    let bits =
                        crate::builtins::frames::traceback_payload_to_traceback_bits(py, value)?;
                    Some(ExceptionValue::adopt(py, bits))
                } else {
                    None
                };
                let value = materialized.as_ref().map_or(value, ExceptionValue::bits);
                let c_value = if obj_from_bits(value).is_none() {
                    std::ptr::null_mut()
                } else {
                    let projected = GLOBAL_BRIDGE.borrowed_handle_to_new_pyobj(value);
                    if projected.is_null() {
                        crate::cpython_abi_hooks::propagate_native_failure(
                            py,
                            "exception metadata projection",
                        );
                        return None;
                    }
                    projected
                };
                // Keep the displaced field alive through the canonical C
                // setter, whose ordinary DECREF must not be the final edge
                // while the incoming runtime error is temporarily detached.
                if !matches!(field, ExceptionFieldSlot::Dict | ExceptionFieldSlot::Notes) {
                    *retired = Some(NativeObjectOwner::from_borrowed(native_field(ptr, field)));
                }
                let status = match field {
                    ExceptionFieldSlot::Traceback => {
                        let status = cerrors::PyException_SetTraceback(ptr, c_value);
                        cerrors::with_preserved_error(|| cref::Py_XDECREF(c_value));
                        status
                    }
                    ExceptionFieldSlot::Context => {
                        cerrors::PyException_SetContext(ptr, c_value);
                        0
                    }
                    ExceptionFieldSlot::Cause => {
                        cerrors::PyException_SetCause(ptr, c_value);
                        0
                    }
                    ExceptionFieldSlot::Args => {
                        cerrors::PyException_SetArgs(ptr, c_value);
                        cerrors::with_preserved_error(|| cref::Py_XDECREF(c_value));
                        0
                    }
                    ExceptionFieldSlot::Dict | ExceptionFieldSlot::Notes => {
                        let base = &mut *ptr.cast::<cabi::PyBaseExceptionObject>();
                        let slot = if matches!(field, ExceptionFieldSlot::Dict) {
                            &mut base.dict
                        } else {
                            &mut base.notes
                        };
                        let previous = std::mem::replace(slot, c_value);
                        *retired = Some(NativeObjectOwner::from_owned(previous));
                        0
                    }
                };
                if status != 0 || !cerrors::PyErr_Occurred().is_null() {
                    crate::cpython_abi_hooks::propagate_native_failure(
                        py,
                        "exception metadata publication",
                    );
                    None
                } else {
                    Some(())
                }
            },
        }
    }
}

/// Borrow the admitted physical BaseException prefix without callbacks.
unsafe fn native_field(ptr: *mut cabi::PyObject, field: ExceptionFieldSlot) -> *mut cabi::PyObject {
    let base = unsafe { &*ptr.cast::<cabi::PyBaseExceptionObject>() };
    match field {
        ExceptionFieldSlot::Traceback => base.traceback,
        ExceptionFieldSlot::Context => base.context,
        ExceptionFieldSlot::Cause => base.cause,
        ExceptionFieldSlot::Args => base.args,
        ExceptionFieldSlot::Dict => base.dict,
        ExceptionFieldSlot::Notes => base.notes,
    }
}

pub(crate) fn exception_field<'a, 'py>(
    py: &'a PyToken<'py>,
    bits: u64,
    field: ExceptionFieldSlot,
) -> Option<ExceptionValue<'a, 'py>> {
    ExceptionStorage::for_exception(py, bits)?.read(py, field)
}

/// Native projection of the same bounded, atomic typed-field transaction used
/// for managed storage. Convert every input before publishing any slot, then
/// release the replaced graph only after the whole new snapshot is visible.
pub(super) unsafe fn replace_native_typed_fields(
    py: &PyToken<'_>,
    ptr: *mut cabi::PyObject,
    fields: &[(ExceptionTypedField, u64)],
) -> Result<(), &'static str> {
    enum Value {
        Object(cref::ProtectedPyObject),
        Scalar(isize),
    }
    let mut result = Err("native typed exception update failed");
    let mut retired: [Option<NativeObjectOwner>; MAX_EXCEPTION_TYPED_FIELDS] =
        std::array::from_fn(|_| None);
    with_saved_raised_exception(py, || {
        result = (|| unsafe {
            let layout = cabi::exception_layout_for_type((*ptr).ob_type)
                .ok_or("exception has no native layout")?;
            if fields.len() > MAX_EXCEPTION_TYPED_FIELDS {
                return Err("typed exception update exceeds schema field bound");
            }
            let mut updates: [Option<(usize, Value)>; MAX_EXCEPTION_TYPED_FIELDS] =
                std::array::from_fn(|_| None);
            for (index, &(field, bits)) in fields.iter().enumerate() {
                let policy = layout
                    .field_policy(field)
                    .ok_or("typed field does not belong to exception layout")?;
                let offset = cabi::exception_typed_field_offset(field)
                    .ok_or("typed field has no native storage slot")?
                    as usize;
                if updates[..index]
                    .iter()
                    .flatten()
                    .any(|(previous, _)| *previous == offset)
                {
                    return Err("duplicate typed exception field update");
                }
                let value = if policy.storage == ExceptionFieldStorage::PySsize {
                    Value::Scalar(typed_py_ssize_raw_from_bits(py, field, bits)? as isize)
                } else {
                    let object = GLOBAL_BRIDGE.borrowed_handle_to_new_pyobj(bits);
                    if object.is_null() {
                        crate::cpython_abi_hooks::propagate_native_failure(
                            py,
                            "typed exception field projection",
                        );
                        return Err("typed exception field projection failed");
                    }
                    Value::Object(cref::ProtectedPyObject::from_owned(object))
                };
                updates[index] = Some((offset, value));
            }
            for (index, (offset, value)) in updates.into_iter().flatten().enumerate() {
                let address = ptr.cast::<u8>().add(offset);
                match value {
                    Value::Object(value) => {
                        let old = std::mem::replace(
                            &mut *address.cast::<*mut cabi::PyObject>(),
                            value.into_ptr(),
                        );
                        retired[index] = Some(NativeObjectOwner::from_owned(old));
                    }
                    Value::Scalar(value) => *address.cast::<isize>() = value,
                }
            }
            Ok(())
        })();
        result.is_ok()
    });
    drop(retired);
    result
}

pub(crate) fn exception_traceback<'a, 'py>(
    py: &'a PyToken<'py>,
    bits: u64,
) -> Option<ExceptionValue<'a, 'py>> {
    ExceptionStorage::for_exception(py, bits)?.metadata(py, ExceptionFieldSlot::Traceback)
}

pub(crate) fn exception_class<'a, 'py>(
    py: &'a PyToken<'py>,
    bits: u64,
) -> Option<ExceptionValue<'a, 'py>> {
    ExceptionStorage::for_exception(py, bits)?;
    match unsafe { crate::object::class_layout::real_type_bits(py, bits) } {
        Ok(class) => Some(ExceptionValue::adopt(py, class)),
        Err(()) => {
            crate::cpython_abi_hooks::propagate_native_failure(py, "exception class projection");
            None
        }
    }
}

/// Consume a new C reference and retain its canonical runtime identity.
pub(crate) unsafe fn native_owned_value<'a, 'py>(
    py: &'a PyToken<'py>,
    value: *mut cabi::PyObject,
) -> Option<ExceptionValue<'a, 'py>> {
    let bits = unsafe { GLOBAL_BRIDGE.molt_value_for_pyobj(value) };
    crate::object::foreign::retire_native_reference(|| unsafe { cref::Py_DECREF(value) });
    match bits {
        Some(bits) => Some(ExceptionValue::adopt(py, bits)),
        None => {
            crate::cpython_abi_hooks::propagate_native_failure(py, "exception field conversion");
            None
        }
    }
}
