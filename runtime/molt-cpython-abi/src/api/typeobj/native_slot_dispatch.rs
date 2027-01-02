//! Typed Python dispatch targets for the canonical native slot declarations.
//! The slot id selects an ABI; its Python names come from SLOT_WRAPPER_DEFS.
use super::*;
use crate::abi_types::*;
use crate::api::{
    abstract_number, errors, memory, numbers, object, refcount::OwnedPyObject, sequences, strings,
};
use crate::slot_lookup::DescriptorCallPolicy;

#[path = "native_slot_buffer.rs"]
mod buffer;
pub(super) use buffer::export_memoryview as python_buffer_export_memoryview;
pub(super) use buffer::export_type_shell as python_buffer_export_type_shell;

pub(super) const fn dispatcher(slot: SlotWrapper) -> *mut c_void {
    macro_rules! pointer {
        ($function:expr) => {
            $function as *const () as *mut c_void
        };
    }
    match slot {
        SlotWrapper::Direct(DirectSlot::Repr) => pointer!(repr),
        SlotWrapper::Direct(DirectSlot::Str) => pointer!(unary::<{ ts::Py_tp_str.as_abi() }>),
        SlotWrapper::Direct(DirectSlot::Hash) => pointer!(hash),
        SlotWrapper::Direct(DirectSlot::Call) => pointer!(call),
        SlotWrapper::Direct(DirectSlot::GetAttr) => pointer!(getattribute),
        SlotWrapper::Direct(DirectSlot::SetAttr) => pointer!(setattribute),
        SlotWrapper::Direct(DirectSlot::RichCompare) => pointer!(compare),
        SlotWrapper::Direct(DirectSlot::Iter) => pointer!(iter),
        SlotWrapper::Direct(DirectSlot::IterNext) => {
            pointer!(unary::<{ ts::Py_tp_iternext.as_abi() }>)
        }
        SlotWrapper::Direct(DirectSlot::DescrGet) => pointer!(descriptor_get),
        SlotWrapper::Direct(DirectSlot::DescrSet) => pointer!(descriptor_set),
        SlotWrapper::Direct(DirectSlot::Init) => pointer!(init),
        SlotWrapper::Direct(DirectSlot::New) => pointer!(new),
        SlotWrapper::Direct(DirectSlot::Finalize) => pointer!(finalize),
        SlotWrapper::Mapping(MappingSlot::Length) => {
            pointer!(length::<{ ts::Py_mp_length.as_abi() }>)
        }
        SlotWrapper::Mapping(MappingSlot::Subscript) => pointer!(subscript),
        SlotWrapper::Mapping(MappingSlot::AssSubscript) => pointer!(setitem),
        SlotWrapper::Sequence(SequenceSlot::Length) => {
            pointer!(length::<{ ts::Py_sq_length.as_abi() }>)
        }
        SlotWrapper::Sequence(SequenceSlot::Item) => pointer!(getitem_index),
        SlotWrapper::Sequence(SequenceSlot::AssItem) => pointer!(setitem_index),
        SlotWrapper::Sequence(SequenceSlot::Contains) => pointer!(contains),
        // CPython leaves these NULL for Python methods: abstract sequence APIs
        // fall through to numeric slots, preserving NotImplemented semantics.
        SlotWrapper::Sequence(_) => ptr::null_mut(),
        SlotWrapper::Async(AsyncSlot::Await) => {
            pointer!(async_unary::<{ ts::Py_am_await.as_abi() }>)
        }
        SlotWrapper::Async(AsyncSlot::Iter) => {
            pointer!(async_unary::<{ ts::Py_am_aiter.as_abi() }>)
        }
        SlotWrapper::Async(AsyncSlot::Next) => {
            pointer!(async_unary::<{ ts::Py_am_anext.as_abi() }>)
        }
        SlotWrapper::Buffer(BufferSlot::Get) => pointer!(buffer::get),
        SlotWrapper::Buffer(BufferSlot::Release) => pointer!(buffer::release),
        SlotWrapper::Number(NumberSlot::Negative) => {
            pointer!(unary::<{ ts::Py_nb_negative.as_abi() }>)
        }
        SlotWrapper::Number(NumberSlot::Positive) => {
            pointer!(unary::<{ ts::Py_nb_positive.as_abi() }>)
        }
        SlotWrapper::Number(NumberSlot::Absolute) => {
            pointer!(unary::<{ ts::Py_nb_absolute.as_abi() }>)
        }
        SlotWrapper::Number(NumberSlot::Invert) => pointer!(unary::<{ ts::Py_nb_invert.as_abi() }>),
        SlotWrapper::Number(NumberSlot::Int) => pointer!(unary::<{ ts::Py_nb_int.as_abi() }>),
        SlotWrapper::Number(NumberSlot::Float) => pointer!(unary::<{ ts::Py_nb_float.as_abi() }>),
        SlotWrapper::Number(NumberSlot::Index) => pointer!(unary::<{ ts::Py_nb_index.as_abi() }>),
        SlotWrapper::Number(NumberSlot::Bool) => pointer!(truth),
        SlotWrapper::Number(NumberSlot::Power) => pointer!(power),
        SlotWrapper::Number(NumberSlot::InPlacePower) => pointer!(inplace_power),
        SlotWrapper::Number(NumberSlot::Add) => pointer!(binary::<{ ts::Py_nb_add.as_abi() }>),
        SlotWrapper::Number(NumberSlot::Subtract) => {
            pointer!(binary::<{ ts::Py_nb_subtract.as_abi() }>)
        }
        SlotWrapper::Number(NumberSlot::Multiply) => {
            pointer!(binary::<{ ts::Py_nb_multiply.as_abi() }>)
        }
        SlotWrapper::Number(NumberSlot::Remainder) => {
            pointer!(binary::<{ ts::Py_nb_remainder.as_abi() }>)
        }
        SlotWrapper::Number(NumberSlot::Divmod) => {
            pointer!(binary::<{ ts::Py_nb_divmod.as_abi() }>)
        }
        SlotWrapper::Number(NumberSlot::LShift) => {
            pointer!(binary::<{ ts::Py_nb_lshift.as_abi() }>)
        }
        SlotWrapper::Number(NumberSlot::RShift) => {
            pointer!(binary::<{ ts::Py_nb_rshift.as_abi() }>)
        }
        SlotWrapper::Number(NumberSlot::And) => pointer!(binary::<{ ts::Py_nb_and.as_abi() }>),
        SlotWrapper::Number(NumberSlot::Xor) => pointer!(binary::<{ ts::Py_nb_xor.as_abi() }>),
        SlotWrapper::Number(NumberSlot::Or) => pointer!(binary::<{ ts::Py_nb_or.as_abi() }>),
        SlotWrapper::Number(NumberSlot::FloorDivide) => {
            pointer!(binary::<{ ts::Py_nb_floor_divide.as_abi() }>)
        }
        SlotWrapper::Number(NumberSlot::TrueDivide) => {
            pointer!(binary::<{ ts::Py_nb_true_divide.as_abi() }>)
        }
        SlotWrapper::Number(NumberSlot::MatrixMultiply) => {
            pointer!(binary::<{ ts::Py_nb_matrix_multiply.as_abi() }>)
        }
        SlotWrapper::Number(NumberSlot::InPlaceAdd) => {
            pointer!(single_binary::<{ ts::Py_nb_inplace_add.as_abi() }>)
        }
        SlotWrapper::Number(NumberSlot::InPlaceSubtract) => {
            pointer!(single_binary::<{ ts::Py_nb_inplace_subtract.as_abi() }>)
        }
        SlotWrapper::Number(NumberSlot::InPlaceMultiply) => {
            pointer!(single_binary::<{ ts::Py_nb_inplace_multiply.as_abi() }>)
        }
        SlotWrapper::Number(NumberSlot::InPlaceRemainder) => {
            pointer!(single_binary::<{ ts::Py_nb_inplace_remainder.as_abi() }>)
        }
        SlotWrapper::Number(NumberSlot::InPlaceLShift) => {
            pointer!(single_binary::<{ ts::Py_nb_inplace_lshift.as_abi() }>)
        }
        SlotWrapper::Number(NumberSlot::InPlaceRShift) => {
            pointer!(single_binary::<{ ts::Py_nb_inplace_rshift.as_abi() }>)
        }
        SlotWrapper::Number(NumberSlot::InPlaceAnd) => {
            pointer!(single_binary::<{ ts::Py_nb_inplace_and.as_abi() }>)
        }
        SlotWrapper::Number(NumberSlot::InPlaceXor) => {
            pointer!(single_binary::<{ ts::Py_nb_inplace_xor.as_abi() }>)
        }
        SlotWrapper::Number(NumberSlot::InPlaceOr) => {
            pointer!(single_binary::<{ ts::Py_nb_inplace_or.as_abi() }>)
        }
        SlotWrapper::Number(NumberSlot::InPlaceFloorDivide) => {
            pointer!(single_binary::<{ ts::Py_nb_inplace_floor_divide.as_abi() }>)
        }
        SlotWrapper::Number(NumberSlot::InPlaceTrueDivide) => {
            pointer!(single_binary::<{ ts::Py_nb_inplace_true_divide.as_abi() }>)
        }
        SlotWrapper::Number(NumberSlot::InPlaceMatrixMultiply) => {
            pointer!(single_binary::<{ ts::Py_nb_inplace_matrix_multiply.as_abi() }>)
        }
        _ => ptr::null_mut(),
    }
}

fn declaration<const SLOT: c_int>(variant: usize) -> &'static super::slot_wrappers::SlotWrapperDef {
    let slot = stable_slot_wrapper(ts::TypeSlotCode::from_abi(SLOT)).expect("declared slot id");
    SLOT_WRAPPER_DEFS
        .iter()
        .filter(|row| row.slot == slot)
        .nth(variant)
        .expect("declared slot variant")
}

unsafe fn name<const SLOT: c_int>(variant: usize) -> OwnedPyObject {
    let name = declaration::<SLOT>(variant).base.name;
    unsafe { OwnedPyObject::from_owned(strings::PyUnicode_FromString(name)) }
}

/// Look up the special method of a slot. `policy` says which failures of its
/// descriptor count as a missing method.
unsafe fn find<const SLOT: c_int, T>(
    variant: usize,
    policy: DescriptorCallPolicy,
    lookup: impl FnOnce(*mut PyObject) -> Result<Option<T>, crate::ErrorIndicatorSet>,
) -> Result<Option<T>, crate::ErrorIndicatorSet> {
    unsafe {
        let key = name::<SLOT>(variant);
        if key.as_ptr().is_null() {
            return Err(crate::ErrorIndicatorSet);
        }
        let found = lookup(key.as_ptr());
        let modern = crate::hooks::target_python_version().at_least(3, 14);
        if found.is_err()
            && policy.drops(modern, || {
                errors::PyErr_ExceptionMatches((&raw mut PyExc_AttributeError).cast()) != 0
            })
        {
            errors::PyErr_Clear();
            return Ok(None);
        }
        found
    }
}

/// The special method of a slot as one callable, under the rule of its name.
unsafe fn special<const SLOT: c_int>(
    receiver: *mut PyObject,
    variant: usize,
) -> Result<Option<OwnedPyObject>, crate::ErrorIndicatorSet> {
    let policy = DescriptorCallPolicy::of_slot(declaration::<SLOT>(variant).name);
    unsafe { special_with::<SLOT>(receiver, variant, policy) }
}

unsafe fn special_with<const SLOT: c_int>(
    receiver: *mut PyObject,
    variant: usize,
    policy: DescriptorCallPolicy,
) -> Result<Option<OwnedPyObject>, crate::ErrorIndicatorSet> {
    unsafe {
        // Every slot function calls a method descriptor unbound.
        find::<SLOT, _>(variant, policy, |key| {
            object::lookup_type_callable(receiver, key, true)
        })
    }
}

/// CPython's `vectorcall_method`. `optional` answers NotImplemented for a
/// missing method.
unsafe fn invoke<const SLOT: c_int>(
    receiver: *mut PyObject,
    variant: usize,
    arguments: &[*mut PyObject],
    optional: bool,
) -> *mut PyObject {
    let policy = DescriptorCallPolicy::of_slot(declaration::<SLOT>(variant).name);
    unsafe { invoke_with::<SLOT>(receiver, variant, arguments, optional, policy) }
}

/// One side of a binary operator, CPython's `vectorcall_maybe`.
unsafe fn invoke_operand<const SLOT: c_int>(
    receiver: *mut PyObject,
    variant: usize,
    arguments: &[*mut PyObject],
) -> *mut PyObject {
    let policy = DescriptorCallPolicy::Optional;
    unsafe { invoke_with::<SLOT>(receiver, variant, arguments, true, policy) }
}

unsafe fn invoke_with<const SLOT: c_int>(
    receiver: *mut PyObject,
    variant: usize,
    arguments: &[*mut PyObject],
    optional: bool,
    policy: DescriptorCallPolicy,
) -> *mut PyObject {
    let method = unsafe {
        find::<SLOT, _>(variant, policy, |key| {
            object::lookup_type_method(receiver, key)
        })
    };
    match method {
        Err(crate::ErrorIndicatorSet) => ptr::null_mut(),
        Ok(None) if optional => unsafe { object::Py_NewRef(&raw mut Py_NotImplementedSentinel) },
        Ok(None) => {
            let key = unsafe { name::<SLOT>(variant) };
            if key.as_ptr().is_null() {
                return ptr::null_mut();
            }
            unsafe {
                errors::PyErr_SetObject((&raw mut PyExc_AttributeError).cast(), key.as_ptr())
            };
            ptr::null_mut()
        }
        Ok(Some(method)) => unsafe {
            // No slot passes more than two arguments beside the receiver.
            let mut full = [receiver, ptr::null_mut(), ptr::null_mut()];
            let end = 1 + arguments.len();
            full[1..end].copy_from_slice(arguments);
            let passed = &full[usize::from(!method.unbound)..end];
            let callable = method.callable.into_ptr();
            let result = object::PyObject_VectorcallDict(
                callable,
                passed.as_ptr().cast_mut(),
                passed.len(),
                ptr::null_mut(),
            );
            crate::api::refcount::Py_DECREF(callable);
            result
        },
    }
}

unsafe extern "C" fn repr(receiver: *mut PyObject) -> *mut PyObject {
    unsafe {
        match special::<{ ts::Py_tp_repr.as_abi() }>(receiver, 0) {
            Ok(Some(method)) => {
                let method = method.into_ptr();
                let result = object::PyObject_CallNoArgs(method);
                crate::api::refcount::Py_DECREF(method);
                result
            }
            Err(crate::ErrorIndicatorSet) => ptr::null_mut(),
            Ok(None) => errors::PyUnicode_FromFormat(
                c"<%s object at %p>".as_ptr(),
                (*crate::bridge::semantic_type(receiver)).tp_name,
                receiver,
            ),
        }
    }
}
unsafe extern "C" fn async_unary<const SLOT: c_int>(receiver: *mut PyObject) -> *mut PyObject {
    unsafe {
        match special::<SLOT>(receiver, 0) {
            Ok(Some(method)) => {
                let method = method.into_ptr();
                let result = object::PyObject_CallNoArgs(method);
                crate::api::refcount::Py_DECREF(method);
                result
            }
            Err(crate::ErrorIndicatorSet) => ptr::null_mut(),
            Ok(None) => {
                let slot = stable_slot_wrapper(ts::TypeSlotCode::from_abi(SLOT))
                    .expect("declared async slot");
                let declaration = SLOT_WRAPPER_DEFS
                    .iter()
                    .find(|row| row.slot == slot)
                    .unwrap();
                errors::PyErr_Format(
                    (&raw mut PyExc_AttributeError).cast(),
                    c"object %.50s does not have %s method".as_ptr(),
                    (*crate::bridge::semantic_type(receiver)).tp_name,
                    declaration.base.name,
                );
                ptr::null_mut()
            }
        }
    }
}
unsafe extern "C" fn unary<const SLOT: c_int>(receiver: *mut PyObject) -> *mut PyObject {
    unsafe { invoke::<SLOT>(receiver, 0, &[], false) }
}
unsafe extern "C" fn single_binary<const SLOT: c_int>(
    receiver: *mut PyObject,
    argument: *mut PyObject,
) -> *mut PyObject {
    unsafe { invoke::<SLOT>(receiver, 0, &[argument], true) }
}

unsafe extern "C" fn subscript(receiver: *mut PyObject, argument: *mut PyObject) -> *mut PyObject {
    unsafe { invoke::<{ ts::Py_mp_subscript.as_abi() }>(receiver, 0, &[argument], false) }
}

pub(super) unsafe extern "C" fn next_not_implemented(receiver: *mut PyObject) -> *mut PyObject {
    unsafe {
        errors::PyErr_Format(
            (&raw mut PyExc_TypeError).cast(),
            c"'%.200s' object is not an iterator".as_ptr(),
            (*crate::bridge::semantic_type(receiver)).tp_name,
        );
    }
    ptr::null_mut()
}

unsafe fn reflected_overrides<const SLOT: c_int>(
    left: *mut PyObject,
    right: *mut PyObject,
) -> Result<bool, crate::ErrorIndicatorSet> {
    unsafe {
        let key = name::<SLOT>(1);
        if key.as_ptr().is_null() {
            return Err(crate::ErrorIndicatorSet);
        }
        let left_type = crate::bridge::semantic_type(left);
        let right_type = crate::bridge::semantic_type(right);
        let mut right = ptr::null_mut();
        match object::PyObject_GetOptionalAttr(right_type.cast(), key.as_ptr(), &raw mut right) {
            -1 => return Err(crate::ErrorIndicatorSet),
            0 => return Ok(false),
            _ => {}
        }
        let mut left = ptr::null_mut();
        match object::PyObject_GetOptionalAttr(left_type.cast(), key.as_ptr(), &raw mut left) {
            -1 => {
                errors::release_preserving_error(&[right]);
                return Err(crate::ErrorIndicatorSet);
            }
            0 => {
                crate::api::refcount::Py_DECREF(right);
                return Ok(true);
            }
            _ => {}
        }
        let comparison = PyObject_RichCompareBool(left, right, 3);
        crate::api::refcount::Py_DECREF(left);
        crate::api::refcount::Py_DECREF(right);
        if comparison < 0 {
            Err(crate::ErrorIndicatorSet)
        } else {
            Ok(comparison != 0)
        }
    }
}

unsafe fn binary_dispatch<const SLOT: c_int>(
    left: *mut PyObject,
    right: *mut PyObject,
    modulo: Option<*mut PyObject>,
) -> *mut PyObject {
    unsafe {
        let left_type = crate::bridge::semantic_type(left);
        let right_type = crate::bridge::semantic_type(right);
        let slot = stable_slot_wrapper(ts::TypeSlotCode::from_abi(SLOT)).unwrap();
        let target = dispatcher(slot);
        let left_dispatches = slot_wrapper_ptr(left_type, slot) == target;
        let mut right_dispatches =
            left_type != right_type && slot_wrapper_ptr(right_type, slot) == target;
        let call = |receiver, other, reverse| {
            if let Some(modulo) = modulo {
                invoke_operand::<SLOT>(receiver, reverse, &[other, modulo])
            } else {
                invoke_operand::<SLOT>(receiver, reverse, &[other])
            }
        };
        if left_dispatches {
            if right_dispatches && PyType_IsSubtype(right_type, left_type) != 0 {
                match reflected_overrides::<SLOT>(left, right) {
                    Err(crate::ErrorIndicatorSet) => return ptr::null_mut(),
                    Ok(true) => {
                        let result = call(right, left, 1);
                        if result != &raw mut Py_NotImplementedSentinel {
                            return result;
                        }
                        crate::api::refcount::Py_DECREF(result);
                        right_dispatches = false;
                    }
                    Ok(false) => {}
                }
            }
            let result = call(left, right, 0);
            if result != &raw mut Py_NotImplementedSentinel || left_type == right_type {
                return result;
            }
            crate::api::refcount::Py_DECREF(result);
        }
        if right_dispatches {
            call(right, left, 1)
        } else {
            object::Py_NewRef(&raw mut Py_NotImplementedSentinel)
        }
    }
}
unsafe extern "C" fn binary<const SLOT: c_int>(
    left: *mut PyObject,
    right: *mut PyObject,
) -> *mut PyObject {
    unsafe { binary_dispatch::<SLOT>(left, right, None) }
}
unsafe extern "C" fn power(
    left: *mut PyObject,
    right: *mut PyObject,
    modulo: *mut PyObject,
) -> *mut PyObject {
    unsafe {
        if modulo.is_null() || modulo == &raw mut Py_None {
            return binary_dispatch::<{ ts::Py_nb_power.as_abi() }>(left, right, None);
        }
        if crate::hooks::target_python_version().at_least(3, 14) {
            binary_dispatch::<{ ts::Py_nb_power.as_abi() }>(left, right, Some(modulo))
        } else {
            // Older slot_nb_power is left-only even when the raw ternary
            // engine reached this wrapper through the exponent/modulus type.
            let ty = crate::bridge::semantic_type(left);
            let slot = stable_slot_wrapper(ts::Py_nb_power).unwrap();
            if slot_wrapper_ptr(ty, slot) != dispatcher(slot) {
                return object::Py_NewRef(&raw mut Py_NotImplementedSentinel);
            }
            invoke_operand::<{ ts::Py_nb_power.as_abi() }>(left, 0, &[right, modulo])
        }
    }
}
unsafe extern "C" fn inplace_power(
    left: *mut PyObject,
    right: *mut PyObject,
    _modulo: *mut PyObject,
) -> *mut PyObject {
    // Python-defined __ipow__ is binary in every declared semantic target.
    // The raw C ternary slot and its explicit descriptor wrapper stay ternary.
    unsafe { invoke::<{ ts::Py_nb_inplace_power.as_abi() }>(left, 0, &[right], true) }
}

unsafe extern "C" fn length<const SLOT: c_int>(receiver: *mut PyObject) -> Py_ssize_t {
    unsafe {
        let result = invoke::<SLOT>(receiver, 0, &[], false);
        if result.is_null() {
            return -1;
        }
        let index = abstract_number::number_index(result);
        crate::api::refcount::Py_DECREF(result);
        if index.is_null() {
            return -1;
        }
        let sign = numbers::_PyLong_Sign(index);
        if descriptors::pending() {
            crate::api::refcount::Py_DECREF(index);
            return -1;
        }
        if sign < 0 {
            crate::api::refcount::Py_DECREF(index);
            errors::PyErr_SetString(
                (&raw mut PyExc_ValueError).cast(),
                c"__len__() should return >= 0".as_ptr(),
            );
            return -1;
        }
        let length =
            abstract_number::PyNumber_AsSsize_t(index, (&raw mut PyExc_OverflowError).cast());
        crate::api::refcount::Py_DECREF(index);
        length
    }
}

unsafe extern "C" fn truth(receiver: *mut PyObject) -> c_int {
    unsafe {
        let (method, using_len) = match special::<{ ts::Py_nb_bool.as_abi() }>(receiver, 0) {
            Err(crate::ErrorIndicatorSet) => return -1,
            Ok(Some(method)) => (method, false),
            Ok(None) => match special_with::<{ ts::Py_sq_length.as_abi() }>(
                receiver,
                0,
                DescriptorCallPolicy::Optional,
            ) {
                Err(crate::ErrorIndicatorSet) => return -1,
                Ok(None) => return 1,
                Ok(Some(method)) => (method, true),
            },
        };
        let modern = crate::hooks::target_python_version().at_least(3, 14);
        if modern && !using_len && method.as_ptr() == &raw mut Py_None {
            drop(method);
            let name = super::object_type_name(receiver, TypeNameForm::TpName200);
            errors::set_python_error_bytes(
                (&raw mut PyExc_TypeError).cast(),
                format!("'{name}' cannot be interpreted as a boolean").as_bytes(),
            );
            return -1;
        }
        let method = method.into_ptr();
        let result = object::PyObject_CallNoArgs(method);
        // 3.12/3.13 slot_nb_bool retains the callable through value validation.
        // 3.14's maybe_call_special_no_args retires it at call completion.
        if modern {
            crate::api::refcount::Py_DECREF(method);
        }
        let status = if result.is_null() {
            -1
        } else {
            let status =
                if using_len || crate::bridge::semantic_type(result) == &raw mut PyBool_Type {
                    object::PyObject_IsTrue(result)
                } else {
                    crate::slot_result::set_native_slot_result_error(
                        crate::slot_result::SlotResult::Bool,
                        receiver,
                        result,
                    );
                    -1
                };
            crate::api::refcount::Py_DECREF(result);
            status
        };
        if !modern {
            crate::api::refcount::Py_DECREF(method);
        }
        status
    }
}

unsafe extern "C" fn hash(receiver: *mut PyObject) -> isize {
    unsafe {
        let method = match special::<{ ts::Py_tp_hash.as_abi() }>(receiver, 0) {
            Err(crate::ErrorIndicatorSet) => return -1,
            Ok(Some(method)) if method.as_ptr() != &raw mut Py_None => method,
            _ => return PyObject_HashNotImplemented(receiver),
        };
        let method = method.into_ptr();
        let result = object::PyObject_CallNoArgs(method);
        crate::api::refcount::Py_DECREF(method);
        if result.is_null() {
            return -1;
        }
        if numbers::PyLong_Check(result) == 0 {
            // Follow the fixed CPython 3.13+ release order; do not reproduce
            // the 3.12 wrong-result reference leak.
            crate::api::refcount::Py_DECREF(result);
            errors::PyErr_SetString(
                (&raw mut PyExc_TypeError).cast(),
                c"__hash__ method should return an integer".as_ptr(),
            );
            return -1;
        }
        let mut hash = numbers::PyLong_AsSsize_t(result);
        if hash == -1 && descriptors::pending() {
            if errors::PyErr_ExceptionMatches((&raw mut PyExc_OverflowError).cast()) == 0 {
                crate::api::refcount::Py_DECREF(result);
                return -1;
            }
            errors::PyErr_Clear();
            hash = PyObject_Hash(result);
        }
        let status = if hash == -1 && !descriptors::pending() {
            -2
        } else {
            hash
        };
        crate::api::refcount::Py_DECREF(result);
        status
    }
}

unsafe fn ignored_result(result: *mut PyObject) -> c_int {
    if result.is_null() {
        -1
    } else {
        unsafe { crate::api::refcount::Py_DECREF(result) };
        0
    }
}
unsafe extern "C" fn setitem(
    receiver: *mut PyObject,
    key: *mut PyObject,
    value: *mut PyObject,
) -> c_int {
    unsafe {
        ignored_result(if value.is_null() {
            invoke::<{ ts::Py_mp_ass_subscript.as_abi() }>(receiver, 1, &[key], false)
        } else {
            invoke::<{ ts::Py_mp_ass_subscript.as_abi() }>(receiver, 0, &[key, value], false)
        })
    }
}
unsafe extern "C" fn getitem_index(receiver: *mut PyObject, index: Py_ssize_t) -> *mut PyObject {
    unsafe {
        let index = OwnedPyObject::from_owned(numbers::PyLong_FromSsize_t(index));
        if index.as_ptr().is_null() {
            return ptr::null_mut();
        }
        invoke::<{ ts::Py_sq_item.as_abi() }>(receiver, 0, &[index.as_ptr()], false)
    }
}
unsafe extern "C" fn setitem_index(
    receiver: *mut PyObject,
    index: Py_ssize_t,
    value: *mut PyObject,
) -> c_int {
    unsafe {
        let index = OwnedPyObject::from_owned(numbers::PyLong_FromSsize_t(index));
        if index.as_ptr().is_null() {
            return -1;
        }
        ignored_result(if value.is_null() {
            invoke::<{ ts::Py_sq_ass_item.as_abi() }>(receiver, 1, &[index.as_ptr()], false)
        } else {
            invoke::<{ ts::Py_sq_ass_item.as_abi() }>(receiver, 0, &[index.as_ptr(), value], false)
        })
    }
}
unsafe extern "C" fn contains(receiver: *mut PyObject, value: *mut PyObject) -> c_int {
    unsafe {
        let method = match special::<{ ts::Py_sq_contains.as_abi() }>(receiver, 0) {
            Err(crate::ErrorIndicatorSet) => return -1,
            Ok(None) => {
                return crate::api::abstract_sequence::iter_search(
                    receiver,
                    value,
                    crate::api::abstract_sequence::IterSearch::Contains,
                ) as c_int;
            }
            Ok(Some(method)) if method.as_ptr() == &raw mut Py_None => {
                errors::PyErr_Format(
                    (&raw mut PyExc_TypeError).cast(),
                    c"'%.200s' object is not a container".as_ptr(),
                    (*crate::bridge::semantic_type(receiver)).tp_name,
                );
                return -1;
            }
            Ok(Some(method)) => method,
        };
        let method = method.into_ptr();
        let result = object::PyObject_CallOneArg(method, value);
        crate::api::refcount::Py_DECREF(method);
        if result.is_null() {
            -1
        } else {
            let status = object::PyObject_IsTrue(result);
            crate::api::refcount::Py_DECREF(result);
            status
        }
    }
}
unsafe extern "C" fn compare(
    receiver: *mut PyObject,
    other: *mut PyObject,
    operation: c_int,
) -> *mut PyObject {
    unsafe {
        invoke::<{ ts::Py_tp_richcompare.as_abi() }>(receiver, operation as usize, &[other], true)
    }
}
unsafe extern "C" fn setattribute(
    receiver: *mut PyObject,
    key: *mut PyObject,
    value: *mut PyObject,
) -> c_int {
    unsafe {
        ignored_result(if value.is_null() {
            invoke::<{ ts::Py_tp_setattro.as_abi() }>(receiver, 1, &[key], false)
        } else {
            invoke::<{ ts::Py_tp_setattro.as_abi() }>(receiver, 0, &[key, value], false)
        })
    }
}
unsafe extern "C" fn getattribute(receiver: *mut PyObject, key: *mut PyObject) -> *mut PyObject {
    unsafe {
        let result = invoke::<{ ts::Py_tp_getattro.as_abi() }>(receiver, 0, &[key], false);
        if !result.is_null()
            || errors::PyErr_ExceptionMatches((&raw mut PyExc_AttributeError).cast()) == 0
        {
            return result;
        }
        // A missing fallback must preserve the original AttributeError.
        let raised = OwnedPyObject::from_owned(errors::PyErr_GetRaisedException());
        match special::<{ ts::Py_tp_getattro.as_abi() }>(receiver, 1) {
            Err(crate::ErrorIndicatorSet) => ptr::null_mut(),
            Ok(None) => {
                errors::PyErr_SetRaisedException(raised.into_ptr());
                ptr::null_mut()
            }
            Ok(Some(method)) => {
                let method = method.into_ptr();
                let result = object::PyObject_CallOneArg(method, key);
                crate::api::refcount::Py_DECREF(method);
                result
            }
        }
    }
}
unsafe fn not_iterable(receiver: *mut PyObject) -> *mut PyObject {
    unsafe {
        errors::PyErr_Format(
            (&raw mut PyExc_TypeError).cast(),
            c"'%.200s' object is not iterable".as_ptr(),
            (*crate::bridge::semantic_type(receiver)).tp_name,
        );
    }
    ptr::null_mut()
}
unsafe extern "C" fn iter(receiver: *mut PyObject) -> *mut PyObject {
    unsafe {
        match special::<{ ts::Py_tp_iter.as_abi() }>(receiver, 0) {
            Err(crate::ErrorIndicatorSet) => ptr::null_mut(),
            Ok(Some(method)) if method.as_ptr() != &raw mut Py_None => {
                let method = method.into_ptr();
                let result = object::PyObject_CallNoArgs(method);
                crate::api::refcount::Py_DECREF(method);
                result
            }
            Ok(Some(_)) => not_iterable(receiver),
            Ok(None) => match special::<{ ts::Py_sq_item.as_abi() }>(receiver, 0) {
                Ok(Some(method)) => {
                    crate::api::refcount::Py_DECREF(method.into_ptr());
                    object::PySeqIter_New(receiver)
                }
                Err(crate::ErrorIndicatorSet) | Ok(None) => not_iterable(receiver),
            },
        }
    }
}
unsafe extern "C" fn descriptor_get(
    receiver: *mut PyObject,
    instance: *mut PyObject,
    owner: *mut PyObject,
) -> *mut PyObject {
    unsafe {
        let tp = crate::bridge::semantic_type(receiver);
        if tp.is_null() {
            return ptr::null_mut();
        }
        let key = name::<{ ts::Py_tp_descr_get.as_abi() }>(0);
        if key.as_ptr().is_null() {
            return ptr::null_mut();
        }
        // CPython calls the raw __get__ with self explicitly; binding this
        // lookup would incorrectly invoke descriptors stored under __get__.
        let method = match type_lookup_borrowed(tp, key.as_ptr()) {
            Ok(method) => OwnedPyObject::from_borrowed(method),
            Err(crate::ErrorIndicatorSet) => return ptr::null_mut(),
        };
        if method.as_ptr().is_null() {
            if slot_wrapper_ptr(tp, SlotWrapper::Direct(DirectSlot::DescrGet))
                == dispatcher(SlotWrapper::Direct(DirectSlot::DescrGet))
            {
                (*tp).tp_descr_get = None;
            }
            return object::Py_NewRef(receiver);
        }
        let mut arguments = [
            receiver,
            if instance.is_null() {
                &raw mut Py_None
            } else {
                instance
            },
            if owner.is_null() {
                &raw mut Py_None
            } else {
                owner
            },
        ];
        let method = method.into_ptr();
        let result = object::PyObject_VectorcallDict(
            method,
            arguments.as_mut_ptr(),
            arguments.len(),
            ptr::null_mut(),
        );
        crate::api::refcount::Py_DECREF(method);
        result
    }
}
unsafe extern "C" fn descriptor_set(
    receiver: *mut PyObject,
    instance: *mut PyObject,
    value: *mut PyObject,
) -> c_int {
    unsafe {
        ignored_result(if value.is_null() {
            invoke::<{ ts::Py_tp_descr_set.as_abi() }>(receiver, 1, &[instance], false)
        } else {
            invoke::<{ ts::Py_tp_descr_set.as_abi() }>(receiver, 0, &[instance, value], false)
        })
    }
}
unsafe fn call_tuple<const SLOT: c_int>(
    receiver: *mut PyObject,
    args: *mut PyObject,
    kwargs: *mut PyObject,
) -> *mut PyObject {
    unsafe {
        match special::<SLOT>(receiver, 0) {
            Err(crate::ErrorIndicatorSet) => ptr::null_mut(),
            Ok(None) => {
                errors::PyErr_SetString(
                    (&raw mut PyExc_AttributeError).cast(),
                    c"special method is missing".as_ptr(),
                );
                ptr::null_mut()
            }
            Ok(Some(method)) => {
                let method = method.into_ptr();
                let result = object::PyObject_Call(method, args, kwargs);
                crate::api::refcount::Py_DECREF(method);
                result
            }
        }
    }
}
unsafe extern "C" fn call(
    receiver: *mut PyObject,
    args: *mut PyObject,
    kwargs: *mut PyObject,
) -> *mut PyObject {
    unsafe { call_tuple::<{ ts::Py_tp_call.as_abi() }>(receiver, args, kwargs) }
}
unsafe extern "C" fn init(
    receiver: *mut PyObject,
    args: *mut PyObject,
    kwargs: *mut PyObject,
) -> c_int {
    unsafe {
        init_status(call_tuple::<{ ts::Py_tp_init.as_abi() }>(
            receiver, args, kwargs,
        ))
    }
}

/// The status of `tp_init` for the owned result of `__init__`.
pub(super) unsafe fn init_status(result: *mut PyObject) -> c_int {
    unsafe {
        if result.is_null() {
            return -1;
        }
        let status = if result != &raw mut Py_None {
            errors::PyErr_SetString(
                (&raw mut PyExc_TypeError).cast(),
                c"__init__() should return None".as_ptr(),
            );
            -1
        } else {
            0
        };
        crate::api::refcount::Py_DECREF(result);
        status
    }
}

unsafe extern "C" fn new(
    tp: *mut PyTypeObject,
    args: *mut PyObject,
    kwargs: *mut PyObject,
) -> *mut PyObject {
    unsafe { call_declared::<{ ts::Py_tp_new.as_abi() }>(tp, tp.cast(), args, kwargs) }
}

/// Call the method of `SLOT` that `declaring` has: `declaring.method(first,
/// *args, **kwargs)`.
pub(super) unsafe fn call_declared<const SLOT: c_int>(
    declaring: *mut PyTypeObject,
    first: *mut PyObject,
    args: *mut PyObject,
    kwargs: *mut PyObject,
) -> *mut PyObject {
    unsafe {
        let key = name::<SLOT>(0);
        if key.as_ptr().is_null() {
            return ptr::null_mut();
        }
        let method =
            OwnedPyObject::from_owned(object::PyObject_GetAttr(declaring.cast(), key.as_ptr()));
        if method.as_ptr().is_null() {
            return ptr::null_mut();
        }
        let count = sequences::PyTuple_Size(args);
        if count < 0 {
            crate::api::refcount::Py_DECREF(method.into_ptr());
            return ptr::null_mut();
        }
        let mut arguments = Vec::with_capacity(count as usize + 1);
        arguments.push(first);
        for index in 0..count {
            arguments.push(sequences::PyTuple_GetItem(args, index));
        }
        let method = method.into_ptr();
        let result = object::PyObject_VectorcallDict(
            method,
            arguments.as_mut_ptr(),
            arguments.len(),
            kwargs,
        );
        crate::api::refcount::Py_DECREF(method);
        result
    }
}
unsafe extern "C" fn finalize(receiver: *mut PyObject) {
    errors::with_preserved_error(|| unsafe {
        if let Ok(Some(method)) = special::<{ ts::Py_tp_finalize.as_abi() }>(receiver, 0) {
            let result = OwnedPyObject::from_owned(object::PyObject_CallNoArgs(method.as_ptr()));
            if result.as_ptr().is_null() {
                errors::PyErr_WriteUnraisable(method.as_ptr());
            }
        }
        // Missing __del__ and failed optional lookup are silent. The saved
        // exception is restored by with_preserved_error, as slot_tp_finalize.
    });
}

/// Invoke the physical descriptor declared by this immutable builtin, without
/// looking through the operand's override. Names/ABIs remain SLOT_WRAPPER_DEFS.
unsafe fn declaring_numeric_call<const SLOT: c_int>(
    declaring: *mut PyTypeObject,
    args: &[*mut PyObject],
) -> *mut PyObject {
    unsafe {
        let key = name::<SLOT>(0);
        if key.as_ptr().is_null() {
            return ptr::null_mut();
        }
        let descriptor = match type_namespace_lookup_with_bridge(
            &crate::bridge::GLOBAL_BRIDGE,
            declaring,
            key.as_ptr(),
        ) {
            Ok(descriptor) => descriptor,
            Err(crate::ErrorIndicatorSet) => return ptr::null_mut(),
        };
        if descriptor.is_null() {
            if errors::PyErr_Occurred().is_null() {
                errors::PyErr_SetString(
                    (&raw mut PyExc_SystemError).cast(),
                    c"declared builtin numeric slot unavailable".as_ptr(),
                );
            }
            return ptr::null_mut();
        }
        let descriptor = OwnedPyObject::from_borrowed(descriptor);
        object::PyObject_Vectorcall(
            descriptor.as_ptr(),
            args.as_ptr().cast_mut(),
            args.len(),
            ptr::null_mut(),
        )
    }
}

pub(crate) mod number_owner {
    use super::MoltTypeTag;

    /// Type parameter used to specialize C callbacks without encoding the
    /// declaring owner as an untyped const generic.
    pub(crate) trait DeclaringBuiltin {
        const KIND: MoltTypeTag;
    }

    macro_rules! declare {
        ($($name:ident),* $(,)?) => {$(
            pub(crate) struct $name;
            impl DeclaringBuiltin for $name {
                const KIND: MoltTypeTag = MoltTypeTag::$name;
            }
        )*};
    }
    declare!(Int, Bool, Float, Complex, Dict, Set, FrozenSet);
}

// These slots invoke the namespace of their declaring builtin, not the
// physical carrier fallback selected by bridge::tag_to_type. In particular,
// int's slot still declares int when its receiver is a bool.
fn numeric_declaring_type<Owner: number_owner::DeclaringBuiltin>() -> *mut PyTypeObject {
    match Owner::KIND {
        MoltTypeTag::Int => &raw mut PyLong_Type,
        MoltTypeTag::Bool => &raw mut PyBool_Type,
        MoltTypeTag::Float => &raw mut PyFloat_Type,
        MoltTypeTag::Complex => &raw mut PyComplex_Type,
        _ => unreachable!("builtin numeric table tag"),
    }
}

unsafe fn numeric_operand_admitted<Owner: number_owner::DeclaringBuiltin>(
    value: *mut PyObject,
) -> bool {
    unsafe {
        numbers::PyLong_Check(value) != 0
            || (Owner::KIND == MoltTypeTag::Float || Owner::KIND == MoltTypeTag::Complex)
                && numbers::PyFloat_Check(value) != 0
            || Owner::KIND == MoltTypeTag::Complex && numbers::PyComplex_Check(value) != 0
    }
}

/// Existing managed values keep their original C identity. A genuine foreign
/// numeric prefix uses the same callback-free storage projection as comparison.
unsafe fn native_numeric_argument(value: *mut PyObject) -> crate::api::refcount::OwnedPyObject {
    unsafe {
        match crate::bridge::observe_pyobject(value) {
            Some(crate::bridge::ResolvedPyObject::ManagedMolt(_)) => {
                return crate::api::refcount::OwnedPyObject::from_borrowed(value);
            }
            Some(crate::bridge::ResolvedPyObject::Foreign) => {}
            None => return crate::api::refcount::OwnedPyObject::from_owned(ptr::null_mut()),
        }
        match numbers::numeric_native_value(value) {
            Some(value) => crate::api::refcount::OwnedPyObject::from_owned(
                crate::bridge::GLOBAL_BRIDGE.owned_handle_to_pyobj(value.into_owned_bits()),
            ),
            None => crate::api::refcount::OwnedPyObject::from_owned(ptr::null_mut()),
        }
    }
}

/// A raw float/complex slot can be selected through a right operand or modulus.
/// Admit its left carrier through the declared conversion, never __float__ or
/// __complex__ on the operand's dynamic class.
unsafe fn numeric_declaring_receiver<Owner: number_owner::DeclaringBuiltin>(
    value: *mut PyObject,
) -> crate::api::refcount::OwnedPyObject {
    unsafe {
        let value = native_numeric_argument(value);
        if value.as_ptr().is_null() {
            return value;
        }
        if Owner::KIND == MoltTypeTag::Float && numbers::PyFloat_Check(value.as_ptr()) == 0 {
            return crate::api::refcount::OwnedPyObject::from_owned(declaring_numeric_call::<
                { ts::Py_nb_float.as_abi() },
            >(
                &raw mut PyLong_Type,
                &[value.as_ptr()],
            ));
        }
        if Owner::KIND == MoltTypeTag::Complex && numbers::PyComplex_Check(value.as_ptr()) == 0 {
            let declaring = if numbers::PyLong_Check(value.as_ptr()) != 0 {
                &raw mut PyLong_Type
            } else {
                &raw mut PyFloat_Type
            };
            let real = crate::api::refcount::OwnedPyObject::from_owned(declaring_numeric_call::<
                { ts::Py_nb_float.as_abi() },
            >(
                declaring,
                &[value.as_ptr()],
            ));
            if real.as_ptr().is_null() {
                return real;
            }
            let real_value = numbers::PyFloat_AsDouble(real.as_ptr());
            if !errors::PyErr_Occurred().is_null() {
                return crate::api::refcount::OwnedPyObject::from_owned(ptr::null_mut());
            }
            return crate::api::refcount::OwnedPyObject::from_owned(
                numbers::PyComplex_FromDoubles(real_value, 0.0),
            );
        }
        value
    }
}

unsafe extern "C" fn native_number_binary<
    Owner: number_owner::DeclaringBuiltin,
    const SLOT: c_int,
>(
    a: *mut PyObject,
    b: *mut PyObject,
) -> *mut PyObject {
    let _gil = crate::hooks::RuntimeGilGuard::ensure();
    unsafe {
        if !numeric_operand_admitted::<Owner>(a) {
            return object::Py_NewRef(&raw mut Py_NotImplementedSentinel);
        }
        if Owner::KIND == MoltTypeTag::Bool
            && (a != (&raw mut Py_True).cast() && a != (&raw mut Py_False).cast()
                || b != (&raw mut Py_True).cast() && b != (&raw mut Py_False).cast())
        {
            return native_number_binary::<number_owner::Int, SLOT>(a, b);
        }
        let left = numeric_declaring_receiver::<Owner>(a);
        if left.as_ptr().is_null() {
            return ptr::null_mut();
        }
        if !numeric_operand_admitted::<Owner>(b) {
            return object::Py_NewRef(&raw mut Py_NotImplementedSentinel);
        }
        let right = native_numeric_argument(b);
        if right.as_ptr().is_null() {
            return ptr::null_mut();
        }
        declaring_numeric_call::<SLOT>(
            numeric_declaring_type::<Owner>(),
            &[left.as_ptr(), right.as_ptr()],
        )
    }
}

unsafe extern "C" fn native_number_power<Owner: number_owner::DeclaringBuiltin>(
    a: *mut PyObject,
    b: *mut PyObject,
    modulus: *mut PyObject,
) -> *mut PyObject {
    let _gil = crate::hooks::RuntimeGilGuard::ensure();
    unsafe {
        if Owner::KIND == MoltTypeTag::Float && !modulus.is_null() && modulus != &raw mut Py_None {
            errors::PyErr_SetString(
                (&raw mut PyExc_TypeError).cast(),
                c"pow() 3rd argument not allowed unless all arguments are integers".as_ptr(),
            );
            return ptr::null_mut();
        }
        if !numeric_operand_admitted::<Owner>(a)
            || Owner::KIND == MoltTypeTag::Int
                && !modulus.is_null()
                && modulus != &raw mut Py_None
                && numbers::PyLong_Check(modulus) == 0
        {
            return object::Py_NewRef(&raw mut Py_NotImplementedSentinel);
        }
        let left = numeric_declaring_receiver::<Owner>(a);
        if left.as_ptr().is_null() {
            return ptr::null_mut();
        }
        if !numeric_operand_admitted::<Owner>(b) {
            return object::Py_NewRef(&raw mut Py_NotImplementedSentinel);
        }
        let right = native_numeric_argument(b);
        if right.as_ptr().is_null() {
            return ptr::null_mut();
        }
        let modulus = if modulus.is_null() || modulus == &raw mut Py_None {
            crate::api::refcount::OwnedPyObject::from_borrowed(&raw mut Py_None)
        } else if numbers::PyLong_Check(modulus) != 0 {
            native_numeric_argument(modulus)
        } else {
            crate::api::refcount::OwnedPyObject::from_borrowed(modulus)
        };
        if modulus.as_ptr().is_null() {
            return ptr::null_mut();
        }
        declaring_numeric_call::<{ ts::Py_nb_power.as_abi() }>(
            numeric_declaring_type::<Owner>(),
            &[left.as_ptr(), right.as_ptr(), modulus.as_ptr()],
        )
    }
}

unsafe extern "C" fn native_number_unary<
    Owner: number_owner::DeclaringBuiltin,
    const SLOT: c_int,
>(
    a: *mut PyObject,
) -> *mut PyObject {
    let _gil = crate::hooks::RuntimeGilGuard::ensure();
    unsafe {
        let argument = numeric_declaring_receiver::<Owner>(a);
        if argument.as_ptr().is_null() {
            return ptr::null_mut();
        }
        declaring_numeric_call::<SLOT>(numeric_declaring_type::<Owner>(), &[argument.as_ptr()])
    }
}
unsafe extern "C" fn native_number_bool<Owner: number_owner::DeclaringBuiltin>(
    a: *mut PyObject,
) -> c_int {
    unsafe {
        let result =
            OwnedPyObject::from_owned(native_number_unary::<Owner, { ts::Py_nb_bool.as_abi() }>(a));
        if result.as_ptr().is_null() {
            -1
        } else {
            object::PyObject_IsTrue(result.as_ptr())
        }
    }
}

/// Container number slots reuse their declaring physical runtime descriptors.
/// Set and frozenset share the same raw binary slot identity, as CPython does.
unsafe extern "C" fn native_container_binary<const DICT: bool, const SLOT: c_int>(
    a: *mut PyObject,
    b: *mut PyObject,
) -> *mut PyObject {
    let _gil = crate::hooks::RuntimeGilGuard::ensure();
    unsafe {
        let inplace = matches!(
            ts::TypeSlotCode::from_abi(SLOT),
            ts::Py_nb_inplace_or
                | ts::Py_nb_inplace_and
                | ts::Py_nb_inplace_subtract
                | ts::Py_nb_inplace_xor
        );
        let admitted = |value| {
            if DICT {
                crate::api::mapping::PyDict_Check(value) != 0
            } else {
                sequences::PySet_Check(value) != 0 || sequences::PyFrozenSet_Check(value) != 0
            }
        };
        if !admitted(a)
            || !(DICT && inplace) && !admitted(b)
            || !DICT && inplace && sequences::PySet_Check(a) == 0
        {
            return object::Py_NewRef(&raw mut Py_NotImplementedSentinel);
        }
        // Constructors publish one runtime container backing. A foreign prefix
        // with a builtin name alone does not acquire that storage authority.
        for value in [Some(a), (!(DICT && inplace)).then_some(b)]
            .into_iter()
            .flatten()
        {
            match crate::bridge::observe_pyobject(value) {
                Some(crate::bridge::ResolvedPyObject::ManagedMolt(_)) => {}
                Some(crate::bridge::ResolvedPyObject::Foreign) => {
                    errors::PyErr_SetString(
                        (&raw mut PyExc_SystemError).cast(),
                        c"builtin container numeric slot requires runtime container storage"
                            .as_ptr(),
                    );
                    return ptr::null_mut();
                }
                None => return ptr::null_mut(),
            }
        }
        let declaring = if DICT {
            &raw mut PyDict_Type
        } else if sequences::PyFrozenSet_Check(a) != 0 {
            &raw mut PyFrozenSet_Type
        } else {
            &raw mut PySet_Type
        };
        declaring_numeric_call::<SLOT>(declaring, &[a, b])
    }
}

/// The actual static ABI projection. Immutable numeric types have no in-place
/// or matrix-multiply slots; bool inherits every int pointer except its four
/// declared overrides. Python method names remain in the canonical slot rows.
pub(crate) const fn builtin_number_table<Owner: number_owner::DeclaringBuiltin>() -> PyNumberMethods
{
    let mut table: PyNumberMethods = unsafe { std::mem::zeroed() };
    macro_rules! binary {
        ($field:ident, $slot:ident) => {
            table.$field = Some(native_number_binary::<Owner, { ts::$slot.as_abi() }>);
        };
    }
    macro_rules! unary {
        ($field:ident, $slot:ident) => {
            table.$field = Some(native_number_unary::<Owner, { ts::$slot.as_abi() }>);
        };
    }
    if matches!(Owner::KIND, MoltTypeTag::Dict) {
        table.nb_or = Some(native_container_binary::<true, { ts::Py_nb_or.as_abi() }>);
        table.nb_inplace_or =
            Some(native_container_binary::<true, { ts::Py_nb_inplace_or.as_abi() }>);
        return table;
    }
    if matches!(Owner::KIND, MoltTypeTag::Set | MoltTypeTag::FrozenSet) {
        table.nb_subtract = Some(native_container_binary::<false, { ts::Py_nb_subtract.as_abi() }>);
        table.nb_and = Some(native_container_binary::<false, { ts::Py_nb_and.as_abi() }>);
        table.nb_or = Some(native_container_binary::<false, { ts::Py_nb_or.as_abi() }>);
        table.nb_xor = Some(native_container_binary::<false, { ts::Py_nb_xor.as_abi() }>);
        if matches!(Owner::KIND, MoltTypeTag::Set) {
            table.nb_inplace_subtract =
                Some(native_container_binary::<false, { ts::Py_nb_inplace_subtract.as_abi() }>);
            table.nb_inplace_and =
                Some(native_container_binary::<false, { ts::Py_nb_inplace_and.as_abi() }>);
            table.nb_inplace_or =
                Some(native_container_binary::<false, { ts::Py_nb_inplace_or.as_abi() }>);
            table.nb_inplace_xor =
                Some(native_container_binary::<false, { ts::Py_nb_inplace_xor.as_abi() }>);
        }
        return table;
    }
    if matches!(Owner::KIND, MoltTypeTag::Bool) {
        table = builtin_number_table::<number_owner::Int>();
        binary!(nb_and, Py_nb_and);
        binary!(nb_or, Py_nb_or);
        binary!(nb_xor, Py_nb_xor);
        unary!(nb_invert, Py_nb_invert);
        return table;
    }
    binary!(nb_add, Py_nb_add);
    binary!(nb_subtract, Py_nb_subtract);
    binary!(nb_multiply, Py_nb_multiply);
    binary!(nb_true_divide, Py_nb_true_divide);
    table.nb_power = Some(native_number_power::<Owner>);
    unary!(nb_negative, Py_nb_negative);
    unary!(nb_positive, Py_nb_positive);
    unary!(nb_absolute, Py_nb_absolute);
    table.nb_bool = Some(native_number_bool::<Owner>);
    if !matches!(Owner::KIND, MoltTypeTag::Complex) {
        binary!(nb_remainder, Py_nb_remainder);
        binary!(nb_divmod, Py_nb_divmod);
        binary!(nb_floor_divide, Py_nb_floor_divide);
        unary!(nb_int, Py_nb_int);
        unary!(nb_float, Py_nb_float);
    }
    if matches!(Owner::KIND, MoltTypeTag::Int) {
        unary!(nb_invert, Py_nb_invert);
        unary!(nb_index, Py_nb_index);
        binary!(nb_lshift, Py_nb_lshift);
        binary!(nb_rshift, Py_nb_rshift);
        binary!(nb_and, Py_nb_and);
        binary!(nb_or, Py_nb_or);
        binary!(nb_xor, Py_nb_xor);
    }
    table
}

/// Install the builtin immutable mapping's declared protocol slots.
pub(crate) unsafe fn install_frozendict_slots() {
    use crate::abi_types::{
        PyFrozenDict_Type, PyMappingMethods, PyNumberMethods, PySequenceMethods,
    };
    static mut MAPPING: PyMappingMethods = unsafe { std::mem::zeroed() };
    static mut SEQUENCE: PySequenceMethods = unsafe { std::mem::zeroed() };
    static mut NUMBER: PyNumberMethods = unsafe { std::mem::zeroed() };

    unsafe {
        MAPPING.mp_length = Some(crate::api::mapping::PyDict_Size);
        MAPPING.mp_subscript = Some(subscript);
        SEQUENCE.sq_contains = Some(contains);
        NUMBER.nb_or = Some(binary::<{ ts::Py_nb_or.as_abi() }>);
        PyFrozenDict_Type.tp_as_mapping = (&raw mut MAPPING).cast();
        PyFrozenDict_Type.tp_as_sequence = (&raw mut SEQUENCE).cast();
        PyFrozenDict_Type.tp_as_number = (&raw mut NUMBER).cast();
    }
}
