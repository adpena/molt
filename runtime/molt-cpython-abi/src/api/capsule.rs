//! Native C capsules and import through the interpreter's module bindings.

use crate::abi_types::{
    Inquiry, PyCapsuleDestructor, PyCapsuleObject, PyGcTraverseProc, PyGcVisitProc, PyObject,
};
use crate::api::errors;
use crate::api::memory;
use crate::api::refcount::ProtectedPyObject;
use crate::hooks::{RuntimeGilGuard, hooks_or_stubs};
use std::ffi::{CStr, CString, c_void};
use std::os::raw::{c_char, c_int};
use std::ptr;

#[allow(non_camel_case_types)]
pub type PyCapsule_Destructor = Option<PyCapsuleDestructor>;

unsafe fn capsule_object(object: *mut PyObject) -> Option<*mut PyCapsuleObject> {
    (!object.is_null()
        && ptr::eq(
            unsafe { (*object).ob_type },
            &raw const crate::abi_types::PyCapsule_Type,
        ))
    .then_some(object.cast())
}

unsafe fn capsule_name_matches(stored: *const c_char, requested: *const c_char) -> bool {
    if stored.is_null() || requested.is_null() {
        stored == requested
    } else {
        unsafe { CStr::from_ptr(stored) == CStr::from_ptr(requested) }
    }
}

unsafe fn capsule_value_error(message: &'static CStr) {
    unsafe {
        errors::PyErr_SetString(
            (&raw mut crate::abi_types::PyExc_ValueError).cast(),
            message.as_ptr(),
        );
    }
}

unsafe fn require_capsule(
    object: *mut PyObject,
    invalid: &'static CStr,
) -> Option<*mut PyCapsuleObject> {
    let capsule = unsafe { capsule_object(object) }
        .filter(|&capsule| unsafe { !(*capsule).pointer.is_null() });
    if capsule.is_none() {
        unsafe { capsule_value_error(invalid) };
    }
    capsule
}

pub unsafe extern "C" fn molt_capsule_dealloc(object: *mut PyObject) {
    let Some(capsule) = (unsafe { capsule_object(object) }) else {
        return;
    };
    unsafe {
        if (*capsule).traverse_func.is_some() {
            memory::PyObject_GC_UnTrack(object.cast());
        }
        if let Some(destructor) = (*capsule).destructor {
            destructor(object);
        }
        memory::PyObject_GC_Del(object.cast());
    }
}

pub unsafe extern "C" fn molt_capsule_traverse(
    object: *mut PyObject,
    visit: Option<PyGcVisitProc>,
    context: *mut c_void,
) -> c_int {
    let Some(capsule) = (unsafe { capsule_object(object) }) else {
        return -1;
    };
    if let Some(traverse) = unsafe { (*capsule).traverse_func } {
        if visit.is_none() {
            return -1;
        }
        return unsafe { traverse(object, visit, context) };
    }
    0
}

pub unsafe extern "C" fn molt_capsule_clear(object: *mut PyObject) -> c_int {
    let Some(capsule) = (unsafe { capsule_object(object) }) else {
        return -1;
    };
    unsafe { (*capsule).clear_func }.map_or(0, |clear| unsafe { clear(object) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyCapsule_New(
    pointer: *mut c_void,
    name: *const c_char,
    destructor: PyCapsule_Destructor,
) -> *mut PyObject {
    if pointer.is_null() {
        unsafe { capsule_value_error(c"PyCapsule_New called with null pointer") };
        return ptr::null_mut();
    }
    crate::bridge::molt_cpython_abi_init();
    let capsule = unsafe { memory::PyMem_Malloc(std::mem::size_of::<PyCapsuleObject>()) }
        .cast::<PyCapsuleObject>();
    if capsule.is_null() {
        return unsafe { errors::PyErr_NoMemory() };
    }
    // The optional callback publication enrolls the node in the existing
    // native collector. Ordinary capsules carry no outgoing Python edges.
    unsafe {
        capsule.write(PyCapsuleObject {
            ob_base: PyObject::new(1, &raw mut crate::abi_types::PyCapsule_Type),
            pointer,
            name,
            context: ptr::null_mut(),
            destructor,
            traverse_func: None,
            clear_func: None,
        });
    }
    capsule.cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyCapsule_CheckExact(capsule: *mut PyObject) -> c_int {
    unsafe { capsule_object(capsule).is_some() as c_int }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyCapsule_GetPointer(
    object: *mut PyObject,
    name: *const c_char,
) -> *mut c_void {
    let Some(capsule) =
        (unsafe { require_capsule(object, c"PyCapsule_GetPointer called with invalid capsule") })
    else {
        return ptr::null_mut();
    };
    if !unsafe { capsule_name_matches((*capsule).name, name) } {
        unsafe { capsule_value_error(c"PyCapsule_GetPointer called with incorrect name") };
        return ptr::null_mut();
    }
    unsafe { (*capsule).pointer }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyCapsule_GetName(object: *mut PyObject) -> *const c_char {
    unsafe { require_capsule(object, c"PyCapsule_GetName called with invalid capsule") }
        .map_or(ptr::null(), |capsule| unsafe { (*capsule).name })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyCapsule_GetContext(object: *mut PyObject) -> *mut c_void {
    unsafe { require_capsule(object, c"PyCapsule_GetContext called with invalid capsule") }
        .map_or(ptr::null_mut(), |capsule| unsafe { (*capsule).context })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyCapsule_GetDestructor(object: *mut PyObject) -> PyCapsule_Destructor {
    unsafe {
        require_capsule(
            object,
            c"PyCapsule_GetDestructor called with invalid capsule",
        )
    }
    .and_then(|capsule| unsafe { (*capsule).destructor })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyCapsule_IsValid(object: *mut PyObject, name: *const c_char) -> c_int {
    unsafe {
        capsule_object(object).is_some_and(|capsule| {
            !(*capsule).pointer.is_null() && capsule_name_matches((*capsule).name, name)
        }) as c_int
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyCapsule_SetPointer(
    object: *mut PyObject,
    pointer: *mut c_void,
) -> c_int {
    let Some(capsule) =
        (unsafe { require_capsule(object, c"PyCapsule_SetPointer called with invalid capsule") })
    else {
        return -1;
    };
    if pointer.is_null() {
        unsafe { capsule_value_error(c"PyCapsule_SetPointer called with null pointer") };
        return -1;
    }
    unsafe { (*capsule).pointer = pointer };
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyCapsule_SetContext(
    object: *mut PyObject,
    context: *mut c_void,
) -> c_int {
    let Some(capsule) =
        (unsafe { require_capsule(object, c"PyCapsule_SetContext called with invalid capsule") })
    else {
        return -1;
    };
    unsafe { (*capsule).context = context };
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyCapsule_SetName(object: *mut PyObject, name: *const c_char) -> c_int {
    let Some(capsule) =
        (unsafe { require_capsule(object, c"PyCapsule_SetName called with invalid capsule") })
    else {
        return -1;
    };
    unsafe { (*capsule).name = name };
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyCapsule_SetDestructor(
    object: *mut PyObject,
    destructor: PyCapsule_Destructor,
) -> c_int {
    let Some(capsule) = (unsafe {
        require_capsule(
            object,
            c"PyCapsule_SetDestructor called with invalid capsule",
        )
    }) else {
        return -1;
    };
    unsafe { (*capsule).destructor = destructor };
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _PyCapsule_SetTraverse(
    object: *mut PyObject,
    traverse: Option<PyGcTraverseProc>,
    clear: Option<Inquiry>,
) -> c_int {
    let _gil = RuntimeGilGuard::ensure();
    let Some(capsule) = (unsafe {
        require_capsule(
            object,
            c"_PyCapsule_SetTraverse called with invalid capsule",
        )
    }) else {
        return -1;
    };
    if traverse.is_none() || clear.is_none() {
        unsafe { capsule_value_error(c"_PyCapsule_SetTraverse() called with NULL callback") };
        return -1;
    }
    let hooks = hooks_or_stubs();
    let fresh = unsafe { (*capsule).traverse_func.is_none() };
    let address = object.addr();
    if fresh
        && unsafe {
            errors::check_native_status(hooks.native_gc_allocate(address), "capsule enrollment")
        } < 0
    {
        return -1;
    }
    if unsafe { (hooks.native_gc_is_tracked)(address) } == 0
        && unsafe {
            errors::check_native_status((hooks.native_gc_track)(address), "capsule tracking")
        } < 0
    {
        if fresh {
            unsafe { memory::native_gc_node_deallocate(address) };
        }
        return -1;
    }
    unsafe {
        (*capsule).traverse_func = traverse;
        (*capsule).clear_func = clear;
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyCapsule_Import(name: *const c_char, _no_block: c_int) -> *mut c_void {
    if name.is_null() {
        unsafe { errors::PyErr_BadInternalCall() };
        return ptr::null_mut();
    }
    let name = unsafe { CStr::from_ptr(name) };
    crate::capi_trace::trace_call("PyCapsule_Import", Some(&name.to_string_lossy()));
    let mut path = Vec::new();
    if path
        .try_reserve_exact(name.to_bytes_with_nul().len())
        .is_err()
    {
        unsafe { errors::PyErr_NoMemory() };
        return ptr::null_mut();
    }
    path.extend(
        name.to_bytes_with_nul()
            .iter()
            .map(|byte| if *byte == b'.' { 0 } else { *byte }),
    );
    let mut parts = path.split_inclusive(|byte| *byte == 0);
    let module = CStr::from_bytes_with_nul(parts.next().expect("terminated capsule path"))
        .expect("one terminated path component");
    let mut object = unsafe {
        ProtectedPyObject::from_owned(crate::api::imports::PyImport_ImportModule(module.as_ptr()))
    };
    if object.as_ptr().is_null() {
        let message = CString::new(format!(
            "PyCapsule_Import could not import module \"{}\"",
            module.to_string_lossy(),
        ))
        .expect("capsule name has no interior NUL");
        unsafe {
            errors::PyErr_SetString(
                (&raw mut crate::abi_types::PyExc_ImportError).cast(),
                message.as_ptr(),
            );
        }
        return ptr::null_mut();
    }
    for part in parts {
        let part = CStr::from_bytes_with_nul(part).expect("one terminated path component");
        let next =
            unsafe { crate::api::object::PyObject_GetAttrString(object.as_ptr(), part.as_ptr()) };
        object = unsafe { ProtectedPyObject::from_owned(next) };
        if next.is_null() {
            return ptr::null_mut();
        }
    }
    if unsafe { PyCapsule_IsValid(object.as_ptr(), name.as_ptr()) } == 0 {
        let message = CString::new(format!(
            "PyCapsule_Import \"{}\" is not valid",
            name.to_string_lossy()
        ))
        .expect("capsule name has no interior NUL");
        unsafe {
            errors::PyErr_SetString(
                (&raw mut crate::abi_types::PyExc_AttributeError).cast(),
                message.as_ptr(),
            );
        }
        return ptr::null_mut();
    }
    unsafe { (*object.as_ptr().cast::<PyCapsuleObject>()).pointer }
}
