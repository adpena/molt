//! `PyType_FromSpecWithBases` must process `spec->slots` — the review finding #1
//! reproduction (P0, E1-critical). Before the fix the function set only
//! tp_name/basicsize/itemsize/flags and marked the type READY with a generic
//! alloc/new, silently dropping EVERY custom slot (methods, tp_new/tp_init,
//! number/sequence/mapping protocol, repr/hash/richcompare). A numpy/scipy type
//! built via `PyType_FromSpec` therefore carried zero custom behaviour =
//! fail-open type creation = silent wrong results at runtime.
//!
//! These tests build a `PyType_Spec` with representative slots across every
//! dispatch family the fix must cover and assert the resulting type actually
//! carries them:
//!   * `Py_tp_new`      → `tp_new` set to the supplied function
//!   * `Py_tp_repr`     → `tp_repr` set to the supplied function
//!   * `Py_tp_methods`  → the method is resolvable in `tp_dict`
//!   * `Py_nb_add`      → `tp_as_number` allocated with `nb_add` set
//!   * `Py_tp_doc`      → doc string copied into fresh storage
//!   * `Py_TPFLAGS_READY` present (PyType_Ready ran the full pipeline)
//!
//! plus the fail-closed path: an unrecognised slot id returns NULL with a
//! pending exception (no silent drop).

#![allow(non_snake_case)]

mod support;

use molt_cpython_abi::abi_types::*;
use molt_cpython_abi::hooks::RuntimeHooks;
use std::ffi::{CStr, c_void};
use std::os::raw::c_int;
use std::ptr;

// Shared dictionary/string/foreign ownership capability model.

fn install_hooks() -> support::AbiTestThreadStateTransaction {
    let mut hooks: RuntimeHooks = molt_cpython_abi::hooks::STUB_HOOKS;
    support::fake_runtime::wire(&mut hooks);
    support::enter_runtime_class_abi_test(hooks)
}

// ── Slot callbacks whose identity the test verifies survives dispatch ────────

unsafe extern "C" fn spec_new(
    _t: *mut PyTypeObject,
    _a: *mut PyObject,
    _k: *mut PyObject,
) -> *mut PyObject {
    ptr::null_mut()
}

unsafe extern "C" fn spec_repr(_o: *mut PyObject) -> *mut PyObject {
    ptr::null_mut()
}

unsafe extern "C" fn spec_nb_add(_a: *mut PyObject, _b: *mut PyObject) -> *mut PyObject {
    ptr::null_mut()
}

unsafe extern "C" fn spec_method(_self: *mut PyObject, _args: *mut PyObject) -> *mut PyObject {
    ptr::null_mut()
}

// Slot ids (CPython 3.12 Include/typeslots.h).

#[test]
fn fromspec_uses_last_layout_member_and_keeps_the_zero_offset_descriptor() {
    use molt_cpython_abi::api::{mapping, refcount, typeobj};
    let _abi_test = install_hooks();
    let offset = std::mem::size_of::<PyObject>() as Py_ssize_t;
    let member = |name: &CStr, offset| PyMemberDef {
        name: name.as_ptr(),
        type_: MemberType::PYSSIZET,
        flags: MemberFlags::READONLY,
        offset,
        doc: ptr::null(),
    };
    let mut declarations = [
        member(c"__dictoffset__", offset),
        member(c"__dictoffset__", 0),
        member(c"__weaklistoffset__", offset),
        unsafe { std::mem::zeroed() },
    ];
    let mut slots = [
        PyType_Slot {
            slot: molt_cpython_abi::type_slots::Py_tp_members,
            pfunc: declarations.as_mut_ptr().cast(),
        },
        PyType_Slot {
            slot: molt_cpython_abi::type_slots::TypeSlotCode::END,
            pfunc: ptr::null_mut(),
        },
    ];
    let mut spec = PyType_Spec {
        name: c"molt.LayoutMembers".as_ptr(),
        basicsize: (offset + std::mem::size_of::<*mut PyObject>() as Py_ssize_t) as c_int,
        itemsize: 0,
        flags: PyType_Spec::flags_from_tp_flags(Py_TPFLAGS_BASETYPE),
        slots: slots.as_mut_ptr(),
    };
    unsafe {
        let owner = refcount::OwnedPyObject::from_owned(typeobj::PyType_FromSpec(&raw mut spec));
        assert!(
            !owner.as_ptr().is_null(),
            "{:?}",
            support::take_current_error_text()
        );
        let class = owner.as_ptr().cast::<PyTypeObject>();
        assert_eq!((*class).tp_dictoffset, 0);
        assert_eq!((*class).tp_weaklistoffset, offset);
        assert!(
            !mapping::PyDict_GetItemString((*class).tp_dict, c"__dictoffset__".as_ptr()).is_null()
        );
        assert!(
            mapping::PyDict_GetItemString((*class).tp_dict, c"__weaklistoffset__".as_ptr())
                .is_null()
        );
        assert_eq!(typeobj::molt_type_clear(owner.as_ptr()), 0);
    }
}

#[test]
fn fromspec_relative_members_are_normalized_before_descriptor_dispatch() {
    use molt_cpython_abi::api::{errors, numbers, object, refcount, strings, typeobj};
    let _abi_test = install_hooks();
    let mut declarations = [
        PyMemberDef {
            name: c"number".as_ptr(),
            type_: MemberType::INT, // T_INT
            offset: 0,
            flags: MemberFlags::RELATIVE_OFFSET,
            doc: ptr::null(),
        },
        PyMemberDef {
            name: c"inline_text".as_ptr(),
            type_: MemberType::STRING_INPLACE, // T_STRING_INPLACE
            offset: 8,
            flags: MemberFlags::RELATIVE_OFFSET.with(MemberFlags::READONLY), // READONLY survives normalization.
            doc: ptr::null(),
        },
        unsafe { std::mem::zeroed() },
    ];
    let mut slots = [
        PyType_Slot {
            slot: molt_cpython_abi::type_slots::Py_tp_members,
            pfunc: declarations.as_mut_ptr().cast(),
        },
        PyType_Slot {
            slot: molt_cpython_abi::type_slots::TypeSlotCode::END,
            pfunc: ptr::null_mut(),
        },
    ];
    let mut spec = PyType_Spec {
        name: c"molt.RelativeMembers".as_ptr(),
        basicsize: -32,
        itemsize: 0,
        flags: PyType_Spec::flags_from_tp_flags(Py_TPFLAGS_BASETYPE),
        slots: slots.as_mut_ptr(),
    };
    unsafe {
        let owner = refcount::OwnedPyObject::from_owned(typeobj::PyType_FromSpec(&raw mut spec));
        assert!(
            !owner.as_ptr().is_null(),
            "{:?}",
            support::take_current_error_text()
        );
        let class = owner.as_ptr().cast::<PyTypeObject>();
        let members = (*class).tp_members;
        assert!(!members.is_null());
        assert_ne!(members, declarations.as_mut_ptr());
        assert_eq!((*members).flags, MemberFlags::NONE);
        assert_eq!((*members.add(1)).flags, MemberFlags::READONLY);
        let number_offset = (*members).offset;
        let text_offset = (*members.add(1)).offset;
        assert!(number_offset >= std::mem::size_of::<PyObject>() as isize);
        assert_eq!(text_offset - number_offset, 8);
        assert!((*class).tp_basicsize >= number_offset + 32);
        assert_eq!(declarations[0].flags, MemberFlags::RELATIVE_OFFSET);
        assert_eq!(declarations[0].offset, 0);
        assert_eq!(
            declarations[1].flags,
            MemberFlags::RELATIVE_OFFSET.with(MemberFlags::READONLY)
        );
        assert_eq!(declarations[1].offset, 8);

        let instance = refcount::OwnedPyObject::from_owned(typeobj::PyType_GenericAlloc(class, 0));
        assert!(!instance.as_ptr().is_null());
        let data = instance.as_ptr().cast::<u8>();
        let text = b"inline value\0";
        ptr::copy_nonoverlapping(text.as_ptr(), data.offset(text_offset), text.len());
        let value = refcount::OwnedPyObject::from_owned(numbers::PyLong_FromLong(137));
        assert!(!value.as_ptr().is_null());
        assert_eq!(
            object::PyObject_SetAttrString(instance.as_ptr(), c"number".as_ptr(), value.as_ptr()),
            0
        );
        assert_eq!(
            ptr::read_unaligned(data.offset(number_offset).cast::<c_int>()),
            137
        );
        let number = refcount::OwnedPyObject::from_owned(object::PyObject_GetAttrString(
            instance.as_ptr(),
            c"number".as_ptr(),
        ));
        assert!(!number.as_ptr().is_null());
        assert_eq!(numbers::PyLong_AsLong(number.as_ptr()), 137);
        let inline = refcount::OwnedPyObject::from_owned(object::PyObject_GetAttrString(
            instance.as_ptr(),
            c"inline_text".as_ptr(),
        ));
        assert!(!inline.as_ptr().is_null());
        let utf8 = strings::PyUnicode_AsUTF8(inline.as_ptr());
        assert!(!utf8.is_null());
        assert_eq!(CStr::from_ptr(utf8).to_bytes(), b"inline value");
        for replacement in [value.as_ptr(), ptr::null_mut()] {
            assert_eq!(
                object::PyObject_SetAttrString(
                    instance.as_ptr(),
                    c"inline_text".as_ptr(),
                    replacement,
                ),
                -1
            );
            assert_eq!(
                errors::PyErr_ExceptionMatches((&raw mut PyExc_AttributeError).cast()),
                1
            );
            assert_eq!(
                support::take_current_error_text().as_deref(),
                Some("readonly attribute")
            );
            assert_eq!(
                std::slice::from_raw_parts(data.offset(text_offset), text.len()),
                text
            );
        }
        assert!(errors::PyErr_Occurred().is_null());
        drop(instance);
        // A ready heap type owns its MRO and descriptor cycles. The fixture
        // has no collector: use the production cycle-breaking slot while this
        // external type owner is still live, as the other FromSpec cases do.
        assert_eq!(typeobj::molt_type_clear(owner.as_ptr()), 0);
    }
}

// ===========================================================================
// (1) Every representative slot is installed and PyType_Ready runs fully.
// ===========================================================================
#[test]
fn fromspec_installs_all_slot_families() {
    let _abi_test = install_hooks();

    let mut methods = [
        PyMethodDef {
            ml_name: c"do_it".as_ptr(),
            ml_meth: Some(spec_method),
            ml_flags: METH_VARARGS,
            ml_doc: ptr::null(),
        },
        PyMethodDef {
            ml_name: ptr::null(),
            ml_meth: None,
            ml_flags: 0,
            ml_doc: ptr::null(),
        },
    ];

    const DOC: &CStr = c"a spec-built type with real slots";

    // Coerce each callback to a typed function pointer, then to a raw data
    // pointer for the slot's pfunc. Comparing these raw pointers later verifies
    // the exact function survived dispatch (a function-pointer -> raw-pointer
    // cast avoids the fn-item-to-integer and fn-pointer `==` lints).
    let new_fp: unsafe extern "C" fn(
        *mut PyTypeObject,
        *mut PyObject,
        *mut PyObject,
    ) -> *mut PyObject = spec_new;
    let repr_fp: unsafe extern "C" fn(*mut PyObject) -> *mut PyObject = spec_repr;
    let nb_add_fp: unsafe extern "C" fn(*mut PyObject, *mut PyObject) -> *mut PyObject =
        spec_nb_add;
    let new_ptr = new_fp as *mut c_void;
    let repr_ptr = repr_fp as *mut c_void;
    let nb_add_ptr = nb_add_fp as *mut c_void;

    let mut slots = [
        PyType_Slot {
            slot: molt_cpython_abi::type_slots::Py_tp_new,
            pfunc: new_ptr,
        },
        PyType_Slot {
            slot: molt_cpython_abi::type_slots::Py_tp_repr,
            pfunc: repr_ptr,
        },
        PyType_Slot {
            slot: molt_cpython_abi::type_slots::Py_nb_add,
            pfunc: nb_add_ptr,
        },
        PyType_Slot {
            slot: molt_cpython_abi::type_slots::Py_tp_methods,
            pfunc: methods.as_mut_ptr().cast::<c_void>(),
        },
        PyType_Slot {
            slot: molt_cpython_abi::type_slots::Py_tp_doc,
            pfunc: DOC.as_ptr() as *mut c_void,
        },
        PyType_Slot {
            slot: molt_cpython_abi::type_slots::TypeSlotCode::END,
            pfunc: ptr::null_mut(),
        },
    ];

    let mut spec = PyType_Spec {
        name: c"molt.SpecType".as_ptr(),
        basicsize: std::mem::size_of::<PyObject>() as c_int,
        itemsize: 0,
        flags: PyType_Spec::flags_from_tp_flags(Py_TPFLAGS_BASETYPE),
        slots: slots.as_mut_ptr(),
    };

    let obj = unsafe {
        molt_cpython_abi::api::typeobj::PyType_FromSpecWithBases(&mut spec, ptr::null_mut())
    };
    assert!(
        !obj.is_null(),
        "PyType_FromSpecWithBases returned NULL: {:?}",
        support::take_current_error_text()
    );
    let tp = obj.cast::<PyTypeObject>();

    unsafe {
        // READY — the full inherit/dict/mro pipeline ran.
        assert_ne!(
            (*tp).tp_flags & Py_TPFLAGS_READY,
            0,
            "type must be marked READY"
        );

        // tp_new carries the supplied function (not the generic default).
        assert_eq!(
            (*tp).tp_new.map(|f| f as *mut c_void),
            Some(new_ptr),
            "Py_tp_new slot must install tp_new"
        );
        assert_eq!(
            molt_cpython_abi::api::typeobj::PyType_GetSlot(
                tp,
                molt_cpython_abi::type_slots::Py_tp_new
            ),
            new_ptr,
            "PyType_GetSlot must read the same tp_new field FromSpec populated"
        );

        // tp_repr carries the supplied function.
        assert_eq!(
            (*tp).tp_repr.map(|f| f as *mut c_void),
            Some(repr_ptr),
            "Py_tp_repr slot must install tp_repr"
        );
        assert_eq!(
            molt_cpython_abi::api::typeobj::PyType_GetSlot(
                tp,
                molt_cpython_abi::type_slots::Py_tp_repr
            ),
            repr_ptr,
            "PyType_GetSlot must read direct function slots"
        );

        // tp_as_number allocated and nb_add set to the supplied function.
        assert!(
            !(*tp).tp_as_number.is_null(),
            "Py_nb_add slot must allocate tp_as_number"
        );
        let num = (*tp).tp_as_number;
        assert_eq!(
            (*num).nb_add.map(|f| f as *mut c_void),
            Some(nb_add_ptr),
            "nb_add field must hold the supplied function"
        );
        assert_eq!(
            molt_cpython_abi::api::typeobj::PyType_GetSlot(
                tp,
                molt_cpython_abi::type_slots::Py_nb_add
            ),
            nb_add_ptr,
            "PyType_GetSlot must read protocol sub-table slots"
        );
        // A sibling number field we never set stays null (no stray writes).
        assert!(
            (*num).nb_subtract.is_none(),
            "unset number fields must remain null"
        );

        // tp_doc copied into fresh storage (distinct pointer, equal bytes).
        assert!(!(*tp).tp_doc.is_null(), "Py_tp_doc slot must set tp_doc");
        assert_ne!(
            (*tp).tp_doc,
            DOC.as_ptr(),
            "tp_doc must be a fresh copy, not the caller's pointer"
        );
        assert_eq!(
            CStr::from_ptr((*tp).tp_doc),
            DOC,
            "tp_doc copy must equal the source string"
        );
        assert_eq!(
            molt_cpython_abi::api::typeobj::PyType_GetSlot(
                tp,
                molt_cpython_abi::type_slots::Py_tp_doc
            ),
            (*tp).tp_doc.cast_mut().cast::<c_void>(),
            "PyType_GetSlot must return direct data slot pointers"
        );

        // Method installed into tp_dict by PyType_Ready.
        assert!(!(*tp).tp_dict.is_null(), "tp_dict must be built");
        let key = molt_cpython_abi::api::strings::PyUnicode_FromString(c"do_it".as_ptr());
        let found = molt_cpython_abi::api::mapping::PyDict_GetItem((*tp).tp_dict, key);
        assert!(
            !found.is_null(),
            "Py_tp_methods entry must be resolvable in tp_dict"
        );
        molt_cpython_abi::api::refcount::Py_DECREF(key);

        // Heap types own their MRO, whose tuple in turn owns the type. Break
        // that collector-visible cycle through the production clear slot
        // before releasing this test's external reference.
        assert_eq!(molt_cpython_abi::api::typeobj::molt_type_clear(obj), 0);
        molt_cpython_abi::api::refcount::Py_DECREF(obj);
    }
}

#[test]
fn getslot_invalid_id_fails_closed() {
    let _abi_test = install_hooks();
    unsafe { molt_cpython_abi::api::errors::PyErr_Clear() };
    let mut ty: PyTypeObject = unsafe { std::mem::zeroed() };

    let result = unsafe {
        molt_cpython_abi::api::typeobj::PyType_GetSlot(&mut ty, TypeSlotCode::from_abi(9999))
    };

    assert!(result.is_null());
    assert!(!unsafe { molt_cpython_abi::api::errors::PyErr_Occurred() }.is_null());
    unsafe { molt_cpython_abi::api::errors::PyErr_Clear() };
}

// ===========================================================================
// (2) An unrecognised slot id fails closed (no silent drop).
// ===========================================================================
#[test]
fn fromspec_unknown_slot_fails_closed() {
    let _abi_test = install_hooks();
    unsafe {
        // Clear any stale exception from earlier tests in this binary.
        molt_cpython_abi::api::errors::PyErr_Clear();
    }

    let mut slots = [
        PyType_Slot {
            slot: TypeSlotCode::from_abi(9999), // Invalid foreign wire code
            pfunc: ptr::null_mut(),
        },
        PyType_Slot {
            slot: molt_cpython_abi::type_slots::TypeSlotCode::END,
            pfunc: ptr::null_mut(),
        },
    ];
    let mut spec = PyType_Spec {
        name: c"molt.BadSpec".as_ptr(),
        basicsize: std::mem::size_of::<PyObject>() as c_int,
        itemsize: 0,
        flags: 0,
        slots: slots.as_mut_ptr(),
    };

    let obj = unsafe {
        molt_cpython_abi::api::typeobj::PyType_FromSpecWithBases(&mut spec, ptr::null_mut())
    };
    assert!(
        obj.is_null(),
        "an unknown slot id must fail closed (return NULL)"
    );
    unsafe {
        assert!(
            !molt_cpython_abi::api::errors::PyErr_Occurred().is_null(),
            "an unknown slot id must set a pending exception"
        );
        molt_cpython_abi::api::errors::PyErr_Clear();
    }
}

// ===========================================================================
// HEAPTYPE: a spec-built type is a real PyHeapTypeObject — Py_TPFLAGS_HEAPTYPE
// set, ht_name populated, and ht_module an in-bounds field the public getter
// resolves. Pre-fix the type was a bare Box<PyTypeObject>, so ht_* reads/writes
// ran OOB past the 416-byte allocation and module state was dropped (matrix
// PyTypeObject #3, L3 / ABI-TYPEOBJECT-L4 #4).
// ===========================================================================
#[test]
fn fromspec_type_is_heaptype_with_inbounds_ht_module_and_name() {
    let _abi_test = install_hooks();
    let mut term = [PyType_Slot {
        slot: molt_cpython_abi::type_slots::TypeSlotCode::END,
        pfunc: ptr::null_mut(),
    }];
    let mut spec = PyType_Spec {
        name: c"mymod.MyHeapType".as_ptr(),
        basicsize: std::mem::size_of::<PyObject>() as c_int,
        itemsize: 0,
        flags: PyType_Spec::flags_from_tp_flags(Py_TPFLAGS_BASETYPE),
        slots: term.as_mut_ptr(),
    };
    let obj = unsafe {
        molt_cpython_abi::api::typeobj::PyType_FromSpecWithBases(&mut spec, ptr::null_mut())
    };
    assert!(!obj.is_null(), "PyType_FromSpecWithBases returned NULL");
    let tp = obj.cast::<PyTypeObject>();
    unsafe {
        // (1) HEAPTYPE is set (pre-fix: a bare Box<PyTypeObject> never ORed it).
        assert_ne!(
            (*tp).tp_flags & Py_TPFLAGS_HEAPTYPE,
            0,
            "a spec-built type must carry Py_TPFLAGS_HEAPTYPE"
        );
        // (2) The allocation is a full PyHeapTypeObject: the ht_* tail is in
        //     bounds, and ht_name (segment after the last '.') was populated.
        let et = obj.cast::<PyHeapTypeObject>();
        assert!(!(*et).ht_name.is_null(), "ht_name populated (in-bounds)");
        // (3) ht_module is an in-bounds field: install a module pointer and read it
        //     back through the public getter. Pre-fix this offset lay OOB past the
        //     416-byte PyTypeObject (a corrupting write).
        let fake_module: *mut PyObject = &raw mut Py_None;
        molt_cpython_abi::api::refcount::Py_INCREF(fake_module);
        (*et).ht_module = fake_module;
        assert_eq!(
            molt_cpython_abi::api::typeobj::PyType_GetModule(tp),
            fake_module,
            "PyType_GetModule reads the in-bounds ht_module"
        );
        // (4) A non-heap builtin (int) has no module: GetModule errors, not OOB.
        let no_module = molt_cpython_abi::api::typeobj::PyType_GetModule(&raw mut PyLong_Type);
        assert!(no_module.is_null(), "non-heap type has no module -> NULL");
        molt_cpython_abi::api::errors::PyErr_Clear();

        // `molt_type_clear` owns the cycle-breaking contract for heap types
        // and balances the strong ht_module reference installed above.
        assert_eq!(molt_cpython_abi::api::typeobj::molt_type_clear(obj), 0);
        molt_cpython_abi::api::refcount::Py_DECREF(obj);
    }
}
