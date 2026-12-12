//! Counted, mutable bytearray storage over one native bytes allocation.

use super::backing::{MutationLock, charge_alloc, release_alloc};
use super::buffer_exports::BufferExports;
use molt_cpython_abi::abi_types::PyBytesObject;
use molt_cpython_abi::api::refcount::OwnedPyObject;
use std::alloc::Layout;
use std::cell::UnsafeCell;
use std::ops::{Deref, DerefMut, Range};
use std::ptr::{self, NonNull};

pub(crate) struct ByteArrayStorage {
    lock: MutationLock,
    pub(crate) exports: BufferExports,
    value: UnsafeCell<ByteArrayContents>,
}

pub(crate) struct ByteArrayLock<'a>(&'a MutationLock);

impl Drop for ByteArrayLock<'_> {
    fn drop(&mut self) {
        self.0.release();
    }
}

impl ByteArrayStorage {
    pub(crate) fn new(len: usize, capacity: usize) -> Option<NonNull<Self>> {
        let value = ByteArrayContents::new(len, capacity)?;
        let layout = Layout::new::<Self>();
        if !charge_alloc(layout.size()) {
            return None;
        }
        let Some(storage) = NonNull::new(unsafe { std::alloc::alloc(layout) }.cast::<Self>())
        else {
            release_alloc(layout.size());
            return None;
        };
        unsafe {
            storage.as_ptr().write(Self {
                lock: MutationLock::new(),
                exports: BufferExports::new(),
                value: UnsafeCell::new(value),
            });
        }
        Some(storage)
    }

    pub(crate) fn lock(&self) -> ByteArrayLock<'_> {
        self.lock.acquire();
        ByteArrayLock(&self.lock)
    }

    /// The runtime execution token or an acquired backing lock guards the
    /// contents. The returned pointer does not extend that custody.
    pub(crate) fn contents(&self) -> *mut ByteArrayContents {
        self.value.get()
    }

    pub(crate) unsafe fn release(storage: *mut Self) {
        if !storage.is_null() {
            if unsafe { (*storage).exports.is_exported() } {
                eprintln!("molt fatal: destroying bytearray storage with live buffer exports");
                std::process::abort();
            }
            unsafe { drop(Box::from_raw(storage)) };
            release_alloc(std::mem::size_of::<Self>());
        }
    }
}

pub(crate) struct ByteArrayContents {
    owner: OwnedPyObject,
    len: usize,
}

impl ByteArrayContents {
    fn new(len: usize, capacity: usize) -> Option<Self> {
        let allocated = capacity.max(len).checked_add(1)?;
        let signed = isize::try_from(allocated).ok()?;
        let charge = PyBytesObject::allocation_layout(allocated)?.size();
        if !charge_alloc(charge) {
            return None;
        }
        let Some(owner) = molt_cpython_abi::api::strings::allocate_native_bytearray_backing(signed)
        else {
            release_alloc(charge);
            return None;
        };
        Some(Self { owner, len })
    }

    pub(crate) fn owner(&self) -> *mut PyBytesObject {
        self.owner.as_ptr().cast()
    }

    pub(crate) fn capacity(&self) -> usize {
        unsafe { (*self.owner()).ob_base.ob_size as usize - 1 }
    }

    pub(crate) fn data(&self) -> *mut u8 {
        unsafe { PyBytesObject::data(self.owner()) }
    }

    /// Return a displaced owner to the mutation transaction. Its destructor
    /// runs after the projection observes the replacement and the lock drops.
    pub(crate) fn reserve_for_len(&mut self, required: usize) -> Option<Option<Self>> {
        if required <= self.capacity() {
            return Some(None);
        }
        self.grow(required).map(Some)
    }

    #[cold]
    fn grow(&mut self, required: usize) -> Option<Self> {
        let target = super::backing::amortized_target_capacity(self.capacity(), required);
        let mut replacement = Self::new(self.len, target)?;
        replacement.copy_from_slice(self);
        Some(std::mem::replace(self, replacement))
    }

    pub(crate) fn clear(&mut self) {
        self.len = 0;
    }

    pub(crate) fn resize(&mut self, len: usize, value: u8) {
        assert!(len <= self.capacity());
        if len > self.len {
            unsafe { self.data().add(self.len).write_bytes(value, len - self.len) };
        }
        self.len = len;
    }

    pub(crate) fn push(&mut self, value: u8) {
        self.insert(self.len, value);
    }

    pub(crate) fn insert(&mut self, index: usize, value: u8) {
        self.replace_range(index..index, &[value]);
    }

    pub(crate) fn remove(&mut self, index: usize) -> u8 {
        let value = self[index];
        self.replace_range(index..index + 1, &[]);
        value
    }

    pub(crate) fn retain(&mut self, mut keep: impl FnMut(u8) -> bool) {
        let mut written = 0;
        for read in 0..self.len {
            let value = self[read];
            if keep(value) {
                self[written] = value;
                written += 1;
            }
        }
        self.len = written;
    }

    pub(crate) fn extend_from_slice(&mut self, bytes: &[u8]) {
        self.replace_range(self.len..self.len, bytes);
    }

    pub(crate) fn extend_from_within(&mut self, end: usize) {
        assert!(end <= self.len);
        let old_len = self.len;
        let new_len = old_len.checked_add(end).expect("admitted bytearray length");
        assert!(new_len <= self.capacity());
        unsafe { ptr::copy(self.data(), self.data().add(old_len), end) };
        self.len = new_len;
    }

    pub(crate) fn replace_range(&mut self, range: Range<usize>, bytes: &[u8]) {
        assert!(range.start <= range.end && range.end <= self.len);
        let new_len = (self.len - range.len())
            .checked_add(bytes.len())
            .expect("admitted bytearray length");
        assert!(new_len <= self.capacity());
        unsafe {
            let base = self.data();
            ptr::copy(
                base.add(range.end),
                base.add(range.start + bytes.len()),
                self.len - range.end,
            );
            ptr::copy_nonoverlapping(bytes.as_ptr(), base.add(range.start), bytes.len());
        }
        self.len = new_len;
    }
}

impl Drop for ByteArrayContents {
    fn drop(&mut self) {
        let size = PyBytesObject::allocation_layout(self.capacity() + 1)
            .expect("admitted bytearray backing")
            .size();
        release_alloc(size);
    }
}

impl Deref for ByteArrayContents {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.data(), self.len) }
    }
}

impl DerefMut for ByteArrayContents {
    fn deref_mut(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.data(), self.len) }
    }
}
