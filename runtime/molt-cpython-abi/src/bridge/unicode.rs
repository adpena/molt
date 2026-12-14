//! Object-owned PEP 393 exports and the Unicode construction transaction.

use super::*;
use crate::abi_types::{
    C_UNICODE_HASH_UNSET, CUnicodeInterning, CUnicodeKind, CUnicodeState, PyASCIIObject,
    PyCompactUnicodeObject, PyUnicodeObject,
};
use crate::api::strings::{PythonStringBytes, push_codepoint_utf8};
use std::ffi::c_void;

enum UnicodeUnits {
    One(Box<[u8]>),
    Two(Box<[u16]>),
    Four(Box<[u32]>),
}

impl UnicodeUnits {
    fn kind(&self) -> CUnicodeKind {
        match self {
            Self::One(_) => CUnicodeKind::OneByte,
            Self::Two(_) => CUnicodeKind::TwoByte,
            Self::Four(_) => CUnicodeKind::FourByte,
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::One(v) => v.len() - 1,
            Self::Two(v) => v.len() - 1,
            Self::Four(v) => v.len() - 1,
        }
    }

    fn data(&mut self) -> *mut c_void {
        match self {
            Self::One(v) => v.as_mut_ptr().cast(),
            Self::Two(v) => v.as_mut_ptr().cast(),
            Self::Four(v) => v.as_mut_ptr().cast(),
        }
    }

    fn read(&self, index: usize) -> u32 {
        match self {
            Self::One(v) => u32::from(v[index]),
            Self::Two(v) => u32::from(v[index]),
            Self::Four(v) => v[index],
        }
    }

    fn write(&mut self, index: usize, code: u32) -> bool {
        match self {
            Self::One(v) if code <= 0xff => v[index] = code as u8,
            Self::Two(v) if code <= 0xffff => v[index] = code as u16,
            Self::Four(v) if code <= 0x10ffff => v[index] = code,
            _ => return false,
        }
        true
    }
}

fn zeroed_units<T: Default + Clone>(len: usize) -> Option<Box<[T]>> {
    let total = len.checked_add(1)?;
    let mut values = Vec::new();
    values.try_reserve_exact(total).ok()?;
    values.resize(total, T::default());
    Some(values.into_boxed_slice())
}

pub(super) struct UnicodeProjection {
    object: Box<UnsafeCell<PyUnicodeObject>>,
    units: UnsafeCell<UnicodeUnits>,
    /// An ASCII construction uses a 1-byte buffer but admits only ASCII.
    maxchar: u32,
    open: bool,
    utf8: Option<Box<[u8]>>,
}

impl UnicodeProjection {
    fn zeroed(len: usize, maxchar: u32) -> Option<(UnicodeUnits, u32)> {
        if maxchar < 0x80 {
            Some((UnicodeUnits::One(zeroed_units(len)?), 0x7f))
        } else if maxchar <= 0xff {
            Some((UnicodeUnits::One(zeroed_units(len)?), 0xff))
        } else if maxchar <= 0xffff {
            Some((UnicodeUnits::Two(zeroed_units(len)?), 0xffff))
        } else if maxchar <= 0x10ffff {
            Some((UnicodeUnits::Four(zeroed_units(len)?), 0x10ffff))
        } else {
            None
        }
    }

    pub(super) fn py_obj(&self) -> *mut PyObject {
        self.object.get().cast()
    }

    pub(super) fn from_text(
        count: isize,
        class: *mut PyTypeObject,
        text: PythonStringBytes<'_>,
        interned: CUnicodeInterning,
    ) -> Option<Self> {
        let (len, maxchar) = text
            .code_points()
            .fold((0, 0), |(len, maxchar), cp| (len + 1, maxchar.max(cp)));
        let (mut units, maxchar) = Self::zeroed(len, maxchar)?;
        for (index, code) in text.code_points().enumerate() {
            units.write(index, code);
        }
        let data = units.data();
        let length = isize::try_from(len).ok()?;
        let ascii = maxchar < 0x80;
        let object = PyUnicodeObject {
            _base: PyCompactUnicodeObject {
                _base: PyASCIIObject {
                    ob_base: PyObject::new(count, class),
                    length,
                    hash: C_UNICODE_HASH_UNSET,
                    state: CUnicodeState::noncompact(units.kind(), ascii, interned),
                },
                utf8_length: if ascii { length } else { 0 },
                utf8: if ascii {
                    data.cast()
                } else {
                    std::ptr::null_mut()
                },
            },
            data,
        };
        Some(Self {
            object: Box::new(UnsafeCell::new(object)),
            units: UnsafeCell::new(units),
            maxchar,
            open: false,
            utf8: None,
        })
    }

    fn begin(&mut self, maxchar: u32) -> bool {
        let Some((mut units, maxchar)) = Self::zeroed(self.units.get_mut().len(), maxchar) else {
            return false;
        };
        let object = self.object.get();
        unsafe {
            (*object)._base._base.state = CUnicodeState::noncompact(
                units.kind(),
                maxchar < 0x80,
                CUnicodeInterning::NotInterned,
            );
            (*object)._base.utf8_length = 0;
            (*object)._base.utf8 = std::ptr::null_mut();
            (*object).data = units.data();
        }
        *self.units.get_mut() = units;
        self.open = true;
        self.maxchar = maxchar;
        self.utf8 = None;
        true
    }

    fn finish(&mut self) {
        self.open = false;
        if self.maxchar < 0x80 {
            let object = self.object.get();
            unsafe {
                (*object)._base.utf8 = (*object).data.cast();
                (*object)._base.utf8_length = (*object)._base._base.length;
            }
        }
    }

    fn python_bytes(&self) -> Option<Vec<u8>> {
        let units = unsafe { &*self.units.get() };
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(units.len().checked_mul(4)?).ok()?;
        for index in 0..units.len() {
            let code = units.read(index);
            if code > self.maxchar {
                return None;
            }
            push_codepoint_utf8(&mut bytes, code)?;
        }
        Some(bytes)
    }
}

impl ManagedView {
    fn unicode(&self) -> Option<&UnicodeProjection> {
        if let Self::Unicode(projection) = self {
            Some(projection)
        } else {
            None
        }
    }

    fn unicode_mut(&mut self) -> Option<&mut UnicodeProjection> {
        if let Self::Unicode(projection) = self {
            Some(projection)
        } else {
            None
        }
    }
}

impl ObjectBridge {
    /// Publish the runtime's interning transition into a stable C view. A
    /// mortal-to-immortal transition absorbs C references and their mirrors
    /// into the canonical lifetime while holding both bridge identity locks.
    pub fn set_runtime_unicode_interning(&self, bits: AbiHandle, state: CUnicodeInterning) {
        let address = {
            let handle = self.handle_shard(bits).lock();
            let Some(entry) = handle.to_py.get(&bits) else {
                return;
            };
            entry.view.py_obj().addr()
        };
        let (mut address_guard, handle) = self.lock_address_then_handle(address, bits);
        let Some(entry) = handle.to_py.get(&bits) else {
            return;
        };
        let projection = entry
            .view
            .unicode()
            .expect("interning requires a Unicode view");
        let header =
            unsafe { &mut *std::ptr::addr_of_mut!((*projection.object.get())._base._base.state) };
        if header.interning() == Some(CUnicodeInterning::InternedMortal)
            && state == CUnicodeInterning::InternedImmortal
        {
            assert!(matches!(entry.lifecycle, BridgeLifecycle::RuntimeOwned));
            unsafe {
                (*entry.view.py_obj())
                    .refcount
                    .set(crate::abi_types::IMMORTAL_REFCNT)
            };
            address_guard.projection_refs.remove(&address);
        }
        *header = header.with_interning(state);
    }

    /// Prepared before the C object is published: DATA and KIND only borrow
    /// this allocation and never cross the strict UTF-8 codec boundary.
    pub fn unicode_layout(&self, op: *mut PyObject) -> Option<(CUnicodeKind, *mut c_void, usize)> {
        let bits = self.molt_handle_for_pyobj(op)?.bits();
        let handle = self.handle_shard(bits).lock();
        let projection = handle.to_py.get(&bits)?.view.unicode()?;
        let units = unsafe { &mut *projection.units.get() };
        Some((units.kind(), units.data(), units.len()))
    }

    /// Called only for a newly allocated runtime string before its owned C
    /// reference is returned to the extension. No exported pointer can change.
    pub fn begin_unicode_construction(&self, op: *mut PyObject, maxchar: u32) -> bool {
        let Some(bits) = self.molt_handle_for_pyobj(op).map(MoltValueHandle::bits) else {
            return false;
        };
        let mut handle = self.handle_shard(bits).lock();
        let Some(entry) = handle.to_py.get_mut(&bits) else {
            return false;
        };
        entry
            .view
            .unicode_mut()
            .is_some_and(|projection| projection.begin(maxchar))
    }

    pub unsafe fn unicode_write(&self, op: *mut PyObject, index: usize, code: u32) -> bool {
        let Some(bits) = self.molt_handle_for_pyobj(op).map(MoltValueHandle::bits) else {
            return false;
        };
        let handle = self.handle_shard(bits).lock();
        let Some(projection) = handle
            .to_py
            .get(&bits)
            .and_then(|entry| entry.view.unicode())
        else {
            return false;
        };
        let units = unsafe { &mut *projection.units.get() };
        projection.open
            && unsafe { (*op).refcount.get() == 1 }
            && index < units.len()
            && code <= projection.maxchar
            && units.write(index, code)
    }

    pub fn unicode_is_open(&self, op: *mut PyObject) -> bool {
        let Some(bits) = self.molt_handle_for_pyobj(op).map(MoltValueHandle::bits) else {
            return false;
        };
        let handle = self.handle_shard(bits).lock();
        handle
            .to_py
            .get(&bits)
            .and_then(|entry| entry.view.unicode())
            .is_some_and(|projection| projection.open)
    }

    pub fn unicode_is_ascii(&self, op: *mut PyObject) -> bool {
        self.unicode_maxchar(op)
            .is_some_and(|maxchar| maxchar < 0x80)
    }

    pub fn unicode_maxchar(&self, op: *mut PyObject) -> Option<u32> {
        let bits = self.molt_handle_for_pyobj(op)?.bits();
        let handle = self.handle_shard(bits).lock();
        handle
            .to_py
            .get(&bits)
            .and_then(|entry| entry.view.unicode())
            .map(|projection| projection.maxchar)
    }

    pub fn unicode_utf8_cache(&self, bits: AbiHandle, bytes: &[u8]) -> Option<(*const u8, usize)> {
        let mut handle = self.handle_shard(bits).lock();
        let projection = handle.to_py.get_mut(&bits)?.view.unicode_mut()?;
        if projection.open {
            return None;
        }
        if projection.maxchar < 0x80 {
            let object = projection.object.get();
            return unsafe {
                Some((
                    (*object)._base.utf8.cast(),
                    (*object)._base.utf8_length as usize,
                ))
            };
        }
        if projection.utf8.is_none() {
            let length = isize::try_from(bytes.len()).ok()?;
            let mut terminated = Vec::new();
            terminated
                .try_reserve_exact(bytes.len().checked_add(1)?)
                .ok()?;
            terminated.extend_from_slice(bytes);
            terminated.push(0);
            let mut terminated = terminated.into_boxed_slice();
            let object = projection.object.get();
            unsafe {
                (*object)._base.utf8 = terminated.as_mut_ptr().cast();
                (*object)._base.utf8_length = length;
            }
            projection.utf8 = Some(terminated);
        }
        let cache = projection.utf8.as_ref()?;
        Some((cache.as_ptr(), cache.len() - 1))
    }

    pub(super) fn commit_unicode_view(&self, bits: AbiHandle) -> bool {
        let bytes = {
            let handle = self.handle_shard(bits).lock();
            let Some(projection) = handle
                .to_py
                .get(&bits)
                .and_then(|entry| entry.view.unicode())
            else {
                return true;
            };
            if !projection.open {
                return true;
            }
            projection.python_bytes()
        };
        let Some(bytes) = bytes else {
            unsafe {
                ensure_result_error(c"invalid Unicode construction data or allocation failure")
            };
            return false;
        };
        let status = unsafe {
            (crate::hooks::hooks_or_stubs().unicode_commit)(bits, bytes.as_ptr(), bytes.len())
        };
        if status != 0 {
            unsafe { ensure_result_error(c"Unicode construction commit failed") };
            return false;
        }
        let mut handle = self.handle_shard(bits).lock();
        let Some(projection) = handle
            .to_py
            .get_mut(&bits)
            .and_then(|entry| entry.view.unicode_mut())
        else {
            return false;
        };
        projection.finish();
        true
    }
}
