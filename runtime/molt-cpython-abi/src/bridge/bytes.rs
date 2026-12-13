//! Stable CPython byte-string storage and its single construction transition.

use super::*;
use crate::abi_types::{C_SEQUENCE_HASH_UNSET, Py_hash_t, PyBytesObject, PyVarObject};
use std::alloc::Layout;
use std::sync::atomic::{AtomicIsize, Ordering};

#[derive(Clone, Copy, Eq, PartialEq)]
enum BytesViewState {
    Writing,
    Published,
}

pub(super) struct BytesViewAllocation {
    object: NonNull<PyBytesObject>,
    layout: Layout,
    len: usize,
    state: BytesViewState,
}

impl BytesViewAllocation {
    pub(super) fn new(
        refs: isize,
        ty: *mut PyTypeObject,
        source: &[u8],
        hash: Py_hash_t,
    ) -> Option<Self> {
        let len = isize::try_from(source.len()).ok()?;
        let layout = PyBytesObject::allocation_layout(source.len())?;
        let object = NonNull::new(unsafe { std::alloc::alloc(layout) }.cast::<PyBytesObject>())?;
        let result = Self {
            object,
            layout,
            len: source.len(),
            state: BytesViewState::Published,
        };
        unsafe {
            object.as_ptr().write(PyBytesObject {
                ob_base: PyVarObject {
                    ob_base: PyObject::new(refs, ty),
                    ob_size: len,
                },
                ob_shash: AtomicIsize::new(hash),
                ob_sval: [0],
            });
            std::ptr::copy_nonoverlapping(source.as_ptr(), result.data(), source.len());
            result.data().add(source.len()).write(0);
        }
        Some(result)
    }

    pub(super) fn py_obj(&self) -> *mut PyObject {
        self.object.as_ptr().cast()
    }

    fn data(&self) -> *mut u8 {
        unsafe { PyBytesObject::data(self.object.as_ptr()) }
    }

    fn set_hash(&self, hash: Py_hash_t) {
        unsafe { &(*self.object.as_ptr()).ob_shash }.store(hash, Ordering::Relaxed);
    }
}

impl Drop for BytesViewAllocation {
    fn drop(&mut self) {
        unsafe { std::alloc::dealloc(self.object.as_ptr().cast(), self.layout) };
    }
}

impl ObjectBridge {
    /// The writable tail is exposed only to the constructor's sole C owner.
    pub(crate) fn begin_bytes_construction(&self, op: *mut PyObject) -> bool {
        let Some(bits) = self.molt_handle_for_pyobj(op).map(MoltValueHandle::bits) else {
            return false;
        };
        let mut handle = self.handle_shard(bits).lock();
        if let Some(ManagedView::Bytes(bytes)) =
            handle.to_py.get_mut(&bits).map(|entry| &mut entry.view)
        {
            bytes.state = BytesViewState::Writing;
            return true;
        }
        false
    }

    pub(super) fn commit_bytes_view(&self, bits: AbiHandle) -> bool {
        let (data, len) = {
            let handle = self.handle_shard(bits).lock();
            match handle.to_py.get(&bits).map(|entry| &entry.view) {
                Some(ManagedView::Bytes(view)) if view.state == BytesViewState::Writing => {
                    (view.data().cast_const(), view.len)
                }
                _ => return true,
            }
        };
        // The runtime copies into its original inline allocation without
        // running Python or changing the C owner/address.
        if unsafe { (crate::hooks::hooks_or_stubs().bytes_commit)(bits, data, len) } != 0 {
            unsafe { ensure_result_error(c"bytes construction commit failed") };
            return false;
        }
        let mut handle = self.handle_shard(bits).lock();
        let Some(ManagedView::Bytes(bytes)) =
            handle.to_py.get_mut(&bits).map(|entry| &mut entry.view)
        else {
            return false;
        };
        bytes.state = BytesViewState::Published;
        true
    }

    pub fn set_runtime_bytes_hash(&self, bits: AbiHandle, hash: Py_hash_t) {
        let handle = self.handle_shard(bits).lock();
        if let Some(ManagedView::Bytes(bytes)) = handle.to_py.get(&bits).map(|entry| &entry.view) {
            debug_assert_ne!(hash, C_SEQUENCE_HASH_UNSET);
            bytes.set_hash(hash);
        }
    }
}
