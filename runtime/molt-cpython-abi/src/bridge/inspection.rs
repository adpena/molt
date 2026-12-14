use super::{
    AbiHandle, GLOBAL_BRIDGE, ManagedView, ObjectBridge, ProjectionWriteGuard, ensure_result_error,
};
use crate::abi_types::{
    C_CODE_UNIT_BYTES, PyCoCached, PyCodeObject, PyObject, PyTracebackObject, PyTypeObject,
    PyVarObject,
};
use crate::api::errors::with_preserved_error;
use crate::api::refcount::OwnedPyObject;
use crate::hooks::{
    CodeInspectionPart, CodeInspectionSnapshot, TracebackInspection, hooks_or_stubs,
};
use molt_lang_obj_model::MoltObject;
use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::cell::UnsafeCell;
use std::mem::{MaybeUninit, offset_of};
use std::ptr::{self, NonNull};

pub(super) struct CodeViewAllocation {
    code: NonNull<PyCodeObject>,
    layout: Layout,
    cache: Box<UnsafeCell<PyCoCached>>,
}

impl CodeViewAllocation {
    pub(super) unsafe fn new(
        bits: AbiHandle,
        count: isize,
        class: *mut PyTypeObject,
    ) -> Option<Self> {
        let mut size = 0;
        let bytes = unsafe { (hooks_or_stubs().code_adaptive_bytes)(bits, &raw mut size) };
        if bytes.is_null() || size % C_CODE_UNIT_BYTES != 0 {
            return None;
        }
        let tail = offset_of!(PyCodeObject, co_code_adaptive);
        let layout = crate::abi_types::c_flexible_array_layout::<PyCodeObject, u8>(tail, size)?;
        let cache = Box::new(UnsafeCell::new(unsafe { std::mem::zeroed::<PyCoCached>() }));
        let Some(code) = NonNull::new(unsafe { alloc_zeroed(layout) }.cast::<PyCodeObject>())
        else {
            unsafe { crate::api::errors::PyErr_NoMemory() };
            return None;
        };
        unsafe {
            let pointer = code.as_ptr();
            (*pointer).ob_base = PyVarObject {
                ob_base: PyObject::new(count, class),
                ob_size: (size / C_CODE_UNIT_BYTES) as isize,
            };
            (*pointer)._co_cached = cache.get();
            ptr::copy_nonoverlapping(bytes, pointer.cast::<u8>().add(tail), size);
        }
        Some(Self {
            code,
            layout,
            cache,
        })
    }

    pub(super) fn py_obj(&self) -> *mut PyObject {
        self.code.as_ptr().cast()
    }

    pub(super) fn field(&self, part: CodeInspectionPart) -> *mut *mut PyObject {
        let code = self.code.as_ptr();
        let cache = self.cache.get();
        unsafe {
            match part {
                CodeInspectionPart::Bytecode => &raw mut (*cache)._co_code,
                CodeInspectionPart::Consts => &raw mut (*code).co_consts,
                CodeInspectionPart::Names => &raw mut (*code).co_names,
                CodeInspectionPart::ExceptionTable => &raw mut (*code).co_exceptiontable,
                CodeInspectionPart::Filename => &raw mut (*code).co_filename,
                CodeInspectionPart::Name => &raw mut (*code).co_name,
                CodeInspectionPart::Qualname => &raw mut (*code).co_qualname,
                CodeInspectionPart::LineTable => &raw mut (*code).co_linetable,
                CodeInspectionPart::VarNames => &raw mut (*cache)._co_varnames,
                CodeInspectionPart::CellVars => &raw mut (*cache)._co_cellvars,
                CodeInspectionPart::FreeVars => &raw mut (*cache)._co_freevars,
                CodeInspectionPart::LocalsPlusNames => &raw mut (*code).co_localsplusnames,
                CodeInspectionPart::LocalsPlusKinds => &raw mut (*code).co_localspluskinds,
            }
        }
    }
}

impl Drop for CodeViewAllocation {
    fn drop(&mut self) {
        unsafe { dealloc(self.code.as_ptr().cast(), self.layout) };
    }
}

pub(super) struct TracebackViewAllocation {
    object: Box<UnsafeCell<PyTracebackObject>>,
    /// Last published managed edge. The physical, independently C-owned
    /// pointer can change without passing a C API setter.
    published_next: *mut PyTracebackObject,
}

impl TracebackViewAllocation {
    pub(super) fn new(count: isize, class: *mut PyTypeObject) -> Self {
        Self {
            object: Box::new(UnsafeCell::new(PyTracebackObject {
                ob_base: PyObject::new(count, class),
                tb_next: ptr::null_mut(),
                tb_frame: ptr::null_mut(),
                tb_lasti: -1,
                tb_lineno: -1,
            })),
            published_next: ptr::null_mut(),
        }
    }

    pub(super) fn traceback(&self) -> *mut PyTracebackObject {
        self.object.get()
    }

    pub(super) fn py_obj(&self) -> *mut PyObject {
        self.traceback().cast()
    }

    fn replace_next(&mut self, next: OwnedPyObject) -> OwnedPyObject {
        let next = next.into_ptr().cast();
        self.published_next = next;
        unsafe {
            OwnedPyObject::from_owned(
                ptr::replace(&raw mut (*self.traceback()).tb_next, next).cast(),
            )
        }
    }
}

/// Own the next C edge before the runtime can change its authoritative
/// dictionary slot. Once the slot is committed, publication cannot allocate.
pub struct PreparedTracebackNext {
    bits: AbiHandle,
    pointer: Option<OwnedPyObject>,
}

impl PreparedTracebackNext {
    pub fn publish(self) {
        let Some(pointer) = self.pointer else {
            return;
        };
        let retired = {
            let mut handle = GLOBAL_BRIDGE.handle_shard(self.bits).lock();
            match handle
                .to_py
                .get_mut(&self.bits)
                .map(|entry| &mut entry.view)
            {
                Some(ManagedView::Traceback(view)) => view.replace_next(pointer),
                _ => pointer,
            }
        };
        with_preserved_error(|| drop(retired));
    }
}

impl ObjectBridge {
    pub fn prepare_traceback_next(
        &self,
        bits: AbiHandle,
        next: AbiHandle,
    ) -> Option<PreparedTracebackNext> {
        if !self.commit_traceback_view(bits) {
            return None;
        }
        let concrete = matches!(
            self.handle_shard(bits)
                .lock()
                .to_py
                .get(&bits)
                .map(|entry| &entry.view),
            Some(ManagedView::Traceback(_))
        );
        let pointer = if !concrete {
            None
        } else if MoltObject::from_bits(next).is_none() {
            Some(unsafe { OwnedPyObject::from_owned(ptr::null_mut()) })
        } else {
            let pointer = unsafe { self.borrowed_handle_to_new_pyobj(next) };
            if pointer.is_null() {
                return None;
            }
            Some(unsafe { OwnedPyObject::from_owned(pointer) })
        };
        Some(PreparedTracebackNext { bits, pointer })
    }

    pub(super) fn commit_traceback_view(&self, bits: AbiHandle) -> bool {
        let Some(_sync) = ProjectionWriteGuard::enter(bits) else {
            return true;
        };
        loop {
            let snapshot = {
                let handle = self.handle_shard(bits).lock();
                let Some(ManagedView::Traceback(view)) =
                    handle.to_py.get(&bits).map(|entry| &entry.view)
                else {
                    return true;
                };
                let pointer = unsafe { (*view.traceback()).tb_next };
                if view.published_next == pointer {
                    return true;
                }
                pointer
            };
            let next = if snapshot.is_null() {
                0
            } else {
                let Some(next) = self.managed_handle_for_pyobj(snapshot.cast()) else {
                    unsafe { ensure_result_error(c"invalid direct traceback edge") };
                    return false;
                };
                next
            };
            let _pin = unsafe { OwnedPyObject::from_borrowed(snapshot.cast()) };
            if unsafe { (hooks_or_stubs().traceback_write_next)(bits, next) } != 0 {
                unsafe { ensure_result_error(c"could not commit direct traceback edge") };
                return false;
            }
            let mut handle = self.handle_shard(bits).lock();
            let Some(ManagedView::Traceback(view)) =
                handle.to_py.get_mut(&bits).map(|entry| &mut entry.view)
            else {
                return true;
            };
            if unsafe { (*view.traceback()).tb_next } == snapshot {
                view.published_next = snapshot;
                return true;
            }
        }
    }

    pub(super) fn refresh_traceback_view(&self, bits: AbiHandle) -> bool {
        let hooks = hooks_or_stubs();
        let mut captured = MaybeUninit::<TracebackInspection>::uninit();
        if unsafe { (hooks.traceback_inspection)(bits, captured.as_mut_ptr()) } != 0 {
            unsafe { ensure_result_error(c"could not capture traceback fields") };
            return false;
        }
        let captured = unsafe { captured.assume_init() };
        let next = if captured.next == 0 {
            ptr::null_mut()
        } else {
            unsafe { self.owned_handle_to_pyobj(captured.next) }
        };
        if captured.next != 0 && next.is_null() {
            with_preserved_error(|| unsafe { (hooks.dec_ref)(captured.frame) });
            return false;
        }
        let next = unsafe { OwnedPyObject::from_owned(next) };
        let frame = unsafe { self.owned_handle_to_pyobj(captured.frame) };
        if frame.is_null() {
            with_preserved_error(|| drop(next));
            return false;
        }
        let frame = unsafe { OwnedPyObject::from_owned(frame) };
        let retired = {
            let mut handle = self.handle_shard(bits).lock();
            match handle.to_py.get_mut(&bits).map(|entry| &mut entry.view) {
                Some(ManagedView::Traceback(view)) => {
                    let old_next = view.replace_next(next);
                    let object = view.traceback();
                    let old_frame = unsafe {
                        (*object).tb_lasti = captured.lasti;
                        (*object).tb_lineno = captured.lineno;
                        OwnedPyObject::from_owned(
                            ptr::replace(&raw mut (*object).tb_frame, frame.into_ptr().cast())
                                .cast(),
                        )
                    };
                    Some((old_next, old_frame))
                }
                _ => None,
            }
        };
        let committed = retired.is_some();
        with_preserved_error(|| drop(retired));
        if !committed {
            unsafe { ensure_result_error(c"could not publish traceback fields") };
        }
        committed
    }

    pub(crate) fn has_code_layout(&self, pointer: *mut PyObject) -> bool {
        let Some(handle) = self.molt_handle_for_pyobj(pointer) else {
            return false;
        };
        let bits = handle.bits();
        self.handle_shard(bits)
            .lock()
            .to_py
            .get(&bits)
            .is_some_and(|entry| {
                matches!(entry.view, ManagedView::Code(_)) && entry.view.py_obj() == pointer
            })
    }

    /// Fill the published Building view without holding a bridge lock across
    /// handle projection. Retirement uses the same owned-field inventory.
    pub(super) fn refresh_code_view(&self, bits: AbiHandle) -> bool {
        let hooks = hooks_or_stubs();
        let mut captured = MaybeUninit::<CodeInspectionSnapshot>::uninit();
        if unsafe { (hooks.code_inspection)(bits, captured.as_mut_ptr()) } != 0 {
            unsafe { ensure_result_error(c"could not capture code metadata") };
            return false;
        }
        let captured = unsafe { captured.assume_init() };
        let mut staged = [ptr::null_mut(); CodeInspectionPart::METADATA.len()];
        let prepared = captured
            .objects
            .into_iter()
            .enumerate()
            .all(|(index, object)| {
                let Some(pointer) = self.list_projection_pointer(object) else {
                    return false;
                };
                staged[index] = pointer;
                true
            });
        let committed = if prepared {
            let mut handle = self.handle_shard(bits).lock();
            match handle.to_py.get_mut(&bits).map(|entry| &mut entry.view) {
                Some(ManagedView::Code(allocation)) => unsafe {
                    let code = allocation.code.as_ptr();
                    (*code).co_flags = captured.flags;
                    (*code).co_argcount = captured.argcount;
                    (*code).co_posonlyargcount = captured.posonlyargcount;
                    (*code).co_kwonlyargcount = captured.kwonlyargcount;
                    (*code).co_firstlineno = captured.firstlineno;
                    (*code).co_stacksize = captured.stacksize;
                    (*code).co_nlocals = captured.nlocals;
                    (*code).co_nlocalsplus = captured.nlocalsplus;
                    (*code).co_ncellvars = captured.ncellvars;
                    (*code).co_nfreevars = captured.nfreevars;
                    for part in CodeInspectionPart::METADATA {
                        let field = allocation.field(part);
                        staged[part.index()] = field.replace(staged[part.index()]);
                    }
                    true
                },
                _ => false,
            }
        } else {
            false
        };
        with_preserved_error(|| {
            for pointer in staged {
                unsafe { self.projection_decref(pointer) };
            }
            for object in captured.objects {
                unsafe { (hooks.dec_ref)(object) };
            }
        });
        if !committed {
            unsafe { ensure_result_error(c"could not publish code metadata") };
        }
        committed
    }
}
