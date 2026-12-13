//! CPython memoryview projection over a borrowed runtime buffer lease.

use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::ffi::CString;
use std::mem::offset_of;
use std::ptr::{self, NonNull};

use crate::abi_types::{
    _Py_MEMORYVIEW_C, _Py_MEMORYVIEW_FORTRAN, _Py_MEMORYVIEW_RELEASED, _Py_MEMORYVIEW_RESTRICTED,
    _Py_MEMORYVIEW_SCALAR, C_SEQUENCE_HASH_UNSET, CMemoryViewGeometry, Py_buffer, Py_ssize_t,
    PyBUF_MAX_NDIM, PyMemoryViewObject, PyObject, PyTypeObject, PyVarObject,
    c_flexible_array_layout,
};
use crate::api::buffer::PyBuffer_IsContiguous;
use crate::api::errors::PyErr_NoMemory;
use crate::hooks::{MemoryViewSnapshot, MemoryViewSnapshotStatus, hooks_or_stubs};

use super::{AbiHandle, ManagedView, ObjectBridge};

#[derive(Clone, Copy)]
enum Exporter {
    Unowned,
    Runtime(AbiHandle),
    Native(*mut PyObject),
}

pub(super) struct MemoryViewAllocation {
    object: NonNull<PyMemoryViewObject>,
    layout: Layout,
    exporter: Exporter,
    _format: Option<CString>,
}

impl MemoryViewAllocation {
    pub(super) unsafe fn new(
        bits: AbiHandle,
        refs: isize,
        class: *mut PyTypeObject,
    ) -> Option<Self> {
        let mut snapshot = MemoryViewSnapshot::default();
        let status = unsafe { (hooks_or_stubs().memoryview_snapshot)(bits, &mut snapshot) };
        let buffer = &snapshot.descriptor;
        let (format, rank, exporter) = match status {
            MemoryViewSnapshotStatus::Error => return None,
            MemoryViewSnapshotStatus::Released => (None, 0, Exporter::Unowned),
            MemoryViewSnapshotStatus::Live => {
                let rank = buffer.ndim as usize;
                if rank > PyBUF_MAX_NDIM || snapshot.format.is_null() {
                    unsafe { super::ensure_result_error(c"invalid memoryview geometry") };
                    return None;
                }
                let format_slice =
                    unsafe { std::slice::from_raw_parts(snapshot.format, snapshot.format_len) };
                let Ok(format) = CString::new(format_slice) else {
                    unsafe { super::ensure_result_error(c"invalid memoryview format") };
                    return None;
                };
                let exporter = if !snapshot.native_base.is_null() {
                    Exporter::Native(snapshot.native_base)
                } else if buffer.base != 0 {
                    Exporter::Runtime(buffer.base)
                } else {
                    Exporter::Unowned
                };
                (Some(format), rank, exporter)
            }
        };
        let Ok(len) = Py_ssize_t::try_from(buffer.len) else {
            unsafe { super::ensure_result_error(c"invalid memoryview length") };
            return None;
        };
        let Ok(itemsize) = Py_ssize_t::try_from(buffer.itemsize) else {
            unsafe { super::ensure_result_error(c"invalid memoryview item size") };
            return None;
        };
        let items = CMemoryViewGeometry::SEGMENTS * rank;
        let layout = c_flexible_array_layout::<PyMemoryViewObject, Py_ssize_t>(
            offset_of!(PyMemoryViewObject, ob_array),
            items,
        )
        .expect("bounded CPython memoryview dimensions");
        let Some(object) =
            NonNull::new(unsafe { alloc_zeroed(layout) }.cast::<PyMemoryViewObject>())
        else {
            unsafe { PyErr_NoMemory() };
            return None;
        };
        let pointer = object.as_ptr();
        unsafe {
            (*pointer).ob_base = PyVarObject {
                ob_base: PyObject::new(refs, class),
                ob_size: items as Py_ssize_t,
            };
            (*pointer).hash = C_SEQUENCE_HASH_UNSET;
            if let Some(format) = &format {
                let mut view = Py_buffer {
                    buf: buffer.data.cast(),
                    obj: ptr::null_mut(),
                    len,
                    itemsize,
                    readonly: buffer.readonly as i32,
                    ndim: buffer.ndim as i32,
                    format: format.as_ptr().cast_mut(),
                    shape: ptr::null_mut(),
                    strides: ptr::null_mut(),
                    suboffsets: ptr::null_mut(),
                    internal: ptr::null_mut(),
                };
                if rank != 0 {
                    let tail = (&raw mut (*pointer).ob_array).cast::<Py_ssize_t>();
                    view.shape = tail.add(CMemoryViewGeometry::Shape.offset(rank));
                    view.strides = tail.add(CMemoryViewGeometry::Strides.offset(rank));
                    ptr::copy_nonoverlapping(buffer.shape.as_ptr(), view.shape, rank);
                    ptr::copy_nonoverlapping(buffer.strides.as_ptr(), view.strides, rank);
                }
                let mut flags = if rank == 0 { _Py_MEMORYVIEW_SCALAR } else { 0 };
                if PyBuffer_IsContiguous(&view, b'C' as std::ffi::c_char) != 0 {
                    flags |= _Py_MEMORYVIEW_C;
                }
                if PyBuffer_IsContiguous(&view, b'F' as std::ffi::c_char) != 0 {
                    flags |= _Py_MEMORYVIEW_FORTRAN;
                }
                if snapshot.restricted {
                    flags |= _Py_MEMORYVIEW_RESTRICTED;
                }
                (*pointer).flags = flags;
                (*pointer).exports = snapshot.exports;
                (*pointer).view = view;
            } else {
                (*pointer).flags = _Py_MEMORYVIEW_RELEASED;
            }
        }
        Some(Self {
            object,
            layout,
            exporter,
            _format: format,
        })
    }

    pub(super) fn py_obj(&self) -> *mut PyObject {
        self.object.as_ptr().cast()
    }

    fn publish_exporter(&mut self, owner: *mut PyObject) {
        unsafe {
            let object = self.object.as_ptr();
            if (*object).flags & _Py_MEMORYVIEW_RELEASED == 0 {
                (*object).view.obj = owner;
            }
        }
    }

    fn invalidate(&mut self) {
        self.exporter = Exporter::Unowned;
        unsafe {
            let object = self.object.as_ptr();
            (*object).flags |= _Py_MEMORYVIEW_RELEASED;
            (&raw mut (*object).view).write(std::mem::zeroed());
        }
    }
}

impl Drop for MemoryViewAllocation {
    fn drop(&mut self) {
        unsafe { dealloc(self.object.as_ptr().cast(), self.layout) };
    }
}

impl ObjectBridge {
    /// The backing owner remains a runtime edge. Resolve its borrowed C
    /// projection outside the shard lock since it may have to be materialized.
    pub(super) fn refresh_memoryview_view(&self, bits: AbiHandle) -> bool {
        let exporter = {
            let handle = self.handle_shard(bits).lock();
            let Some(ManagedView::MemoryView(view)) =
                handle.to_py.get(&bits).map(|entry| &entry.view)
            else {
                return false;
            };
            view.exporter
        };
        let pointer = match exporter {
            Exporter::Unowned => ptr::null_mut(),
            Exporter::Native(pointer) => pointer,
            Exporter::Runtime(value) => {
                let pointer = unsafe { self.handle_to_borrowed_pyobj(value) };
                if pointer.is_null() {
                    return false;
                }
                pointer
            }
        };
        let mut handle = self.handle_shard(bits).lock();
        let Some(ManagedView::MemoryView(view)) =
            handle.to_py.get_mut(&bits).map(|entry| &mut entry.view)
        else {
            return false;
        };
        view.publish_exporter(pointer);
        true
    }

    /// Clear all borrows before any exporter release can execute callbacks.
    pub fn invalidate_memoryview_view(&self, bits: AbiHandle) {
        let mut handle = self.handle_shard(bits).lock();
        if let Some(ManagedView::MemoryView(view)) =
            handle.to_py.get_mut(&bits).map(|entry| &mut entry.view)
        {
            view.invalidate();
        }
    }

    pub fn set_memoryview_exports(&self, bits: AbiHandle, exports: Py_ssize_t) {
        let mut handle = self.handle_shard(bits).lock();
        if let Some(ManagedView::MemoryView(view)) =
            handle.to_py.get_mut(&bits).map(|entry| &mut entry.view)
        {
            unsafe { (*view.object.as_ptr()).exports = exports };
        }
    }
}
