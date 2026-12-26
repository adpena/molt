//! Physical memoryview, type, tuple and list projection preparation and transactions.
//!
//! Storage remains in the parent bridge; this module preserves the single
//! projection-ledger authority and the existing shard-lock/release ordering.

use super::*;

// Physical sequence projection preparation and publication.
impl ObjectBridge {
    pub(super) fn refresh_dict_view(&self, bits: AbiHandle) -> bool {
        let mut snapshot = crate::abi_types::DictViewState::default();
        let status = unsafe { (crate::hooks::hooks_or_stubs().dict_snapshot)(bits, &mut snapshot) };
        if unsafe { crate::api::errors::check_native_status(status, "dict_snapshot") } < 0 {
            return false;
        }
        if snapshot.keys.is_null() || snapshot.used < 0 {
            unsafe { ensure_result_error(c"invalid dictionary backing snapshot") };
            return false;
        }
        unsafe { self.update_dict_view(bits, snapshot) };
        true
    }

    /// Update the physical C projection while the runtime owns its backing.
    ///
    /// # Safety
    /// The snapshot must represent the live dictionary under its mutation custody.
    pub unsafe fn update_dict_view(
        &self,
        bits: AbiHandle,
        snapshot: crate::abi_types::DictViewState,
    ) {
        let handle = self.handle_shard(bits).lock();
        if let Some(ManagedView::Dictionary(object)) =
            handle.to_py.get(&bits).map(|entry| &entry.view)
        {
            unsafe {
                (*object.get()).ma_used = snapshot.used;
                (*object.get()).ma_keys = snapshot.keys;
            }
        }
    }

    pub(super) fn refresh_bytearray_view(&self, bits: AbiHandle) -> bool {
        let mut snapshot = crate::hooks::ByteArrayViewState::default();
        let status =
            unsafe { (crate::hooks::hooks_or_stubs().bytearray_snapshot)(bits, &mut snapshot) };
        if unsafe { crate::api::errors::check_native_status(status, "bytearray_snapshot") } < 0 {
            return false;
        }
        unsafe { self.update_bytearray_view(bits, snapshot) };
        true
    }

    /// Publish fields while the runtime retains both the new backing and any
    /// displaced backing. No path calls back into the runtime under the shard.
    ///
    /// # Safety
    /// The snapshot requires live runtime ownership until the view is replaced.
    pub unsafe fn update_bytearray_view(
        &self,
        bits: AbiHandle,
        snapshot: crate::hooks::ByteArrayViewState,
    ) {
        let handle = self.handle_shard(bits).lock();
        if let Some(ManagedView::ByteArray(object)) =
            handle.to_py.get(&bits).map(|entry| &entry.view)
        {
            unsafe { snapshot.publish(object.get()) };
        }
    }

    /// Publish an exact name/qualname projection before the runtime slot commits.
    /// Handles are borrowed from the mutation's existing owner. Projection
    /// creation runs outside map locks; release follows publication of every C
    /// field. Static bound heap shells share their existing normal-C ownership.
    pub fn update_type_identity_view(
        &self,
        bits: AbiHandle,
        value: AbiHandle,
        qualname: bool,
    ) -> bool {
        let _gil = crate::hooks::RuntimeGilGuard::ensure();
        let (pointer, heap, mirrored) = {
            let handle = self.handle_shard(bits).lock();
            if let Some(entry) = handle.to_py.get(&bits) {
                let ManagedView::Type { object, .. } = &entry.view else {
                    return true;
                };
                (object.get(), object.heap(), true)
            } else if let Some(raw) = handle.raw_py.get(&bits) {
                let pointer = std::ptr::with_exposed_provenance_mut::<PyTypeObject>(raw.address);
                (
                    pointer,
                    crate::abi_types::process_heap_type_storage(pointer),
                    false,
                )
            } else {
                return true;
            }
        };
        unsafe {
            let _view_owner = crate::api::refcount::OwnedPyObject::from_borrowed(pointer.cast());
            let Some(heap) = heap else {
                ensure_result_error(c"compact type identity cannot change");
                return false;
            };
            let mut name = None;
            let mut shell_name = OwnedTypeName(std::ptr::null_mut());
            if !qualname {
                let mut length = 0;
                let bytes = (crate::hooks::hooks_or_stubs().str_data)(value, &raw mut length);
                if bytes.is_null() {
                    ensure_result_error(c"type name source is missing");
                    return false;
                }
                let source = std::slice::from_raw_parts(bytes, length);
                if source.contains(&0) {
                    ensure_result_error(c"invalid managed type name");
                    return false;
                }
                if mirrored {
                    let Some(size) = length.checked_add(1) else {
                        crate::api::errors::PyErr_NoMemory();
                        return false;
                    };
                    let mut owned = Vec::new();
                    if owned.try_reserve_exact(size).is_err() {
                        crate::api::errors::PyErr_NoMemory();
                        return false;
                    }
                    owned.extend_from_slice(source);
                    owned.push(0);
                    name = Some(std::ffi::CString::from_vec_with_nul_unchecked(owned));
                } else {
                    let Some(prepared) = OwnedTypeName::copy(bytes, length) else {
                        return false;
                    };
                    shell_name = prepared;
                }
            }
            let projected = self.handle_to_borrowed_pyobj(value);
            if projected.is_null() {
                ensure_result_error(c"type name projection is missing");
                return false;
            }
            if mirrored {
                if !self.projection_incref(projected) {
                    return false;
                }
            } else {
                crate::api::refcount::Py_INCREF(projected);
            }
            let mut retired_name = std::ptr::null_mut();
            let mut retired_cstring = None;
            let mut old = std::ptr::null_mut();
            let committed = {
                let (address, mut handle) = self.lock_address_then_handle(pointer.addr(), bits);
                let same = Self::type_projection_matches(
                    &address,
                    &handle,
                    bits,
                    pointer,
                    Some(heap),
                    mirrored,
                );
                if same {
                    if let Some(name) = name {
                        let Some(entry) = handle.to_py.get_mut(&bits) else {
                            unreachable!()
                        };
                        let ManagedView::Type { _name, .. } = &mut entry.view else {
                            unreachable!()
                        };
                        (*pointer).tp_name = name.as_ptr();
                        retired_cstring = Some(std::mem::replace(_name, name));
                    } else if !shell_name.0.is_null() {
                        retired_name = (&raw mut (*heap)._ht_tpname).replace(shell_name.take());
                        (*pointer).tp_name = (*heap)._ht_tpname;
                    }
                    old = (if qualname {
                        &raw mut (*heap).ht_qualname
                    } else {
                        &raw mut (*heap).ht_name
                    })
                    .replace(projected);
                }
                same
            };
            if !committed {
                ensure_result_error(c"type identity changed before name publication");
            }
            crate::api::memory::PyMem_Free(retired_name.cast());
            drop(retired_cstring);
            let retire = || {
                let release = if committed { old } else { projected };
                if mirrored {
                    self.projection_decref(release);
                } else {
                    crate::api::refcount::Py_XDECREF(release);
                }
            };
            if committed {
                retire();
            } else {
                crate::api::errors::with_preserved_error(retire);
            }
            committed
        }
    }

    /// Populate the packed tuple projection from the sole runtime tuple
    /// authority before the pointer is published. Every non-NULL physical slot
    /// owns one projection-ledger C edge. Open tuples legitimately expose NULL
    /// construction slots; after publication they change only through the
    /// exact fixed-slot `PreparedTupleValue` transaction.
    pub fn refresh_tuple_view(&self, bits: AbiHandle) -> bool {
        let is_tuple = {
            let handle = self.handle_shard(bits).lock();
            matches!(
                handle.to_py.get(&bits).map(|entry| &entry.view),
                Some(ManagedView::Tuple { .. })
            )
        };
        if !is_tuple {
            return true;
        }
        let hooks = crate::hooks::hooks_or_stubs();
        let Some(len) =
            unsafe { hooks.tuple_len(bits) }.checked_add(unsafe { (hooks.tuple_hidden_len)(bits) })
        else {
            unsafe { crate::api::errors::PyErr_NoMemory() };
            return false;
        };
        let mut staged: Vec<*mut PyObject> = Vec::new();
        if staged.try_reserve_exact(len).is_err() {
            unsafe { crate::api::errors::PyErr_NoMemory() };
            return false;
        }
        for index in 0..len {
            let result = unsafe { hooks.tuple_item(bits, index) };
            let pointer = match result.decode() {
                crate::hooks::DecodedHandleResult::Ok(item_bits) => {
                    let Some(pointer) = self.list_projection_pointer(item_bits) else {
                        for pointer in staged {
                            unsafe { self.projection_decref(pointer) };
                        }
                        return false;
                    };
                    pointer
                }
                crate::hooks::DecodedHandleResult::Missing => std::ptr::null_mut(),
                crate::hooks::DecodedHandleResult::Error => {
                    for pointer in staged {
                        unsafe { self.projection_decref(pointer) };
                    }
                    return false;
                }
            };
            staged.push(pointer);
        }
        let mut handle = self.handle_shard(bits).lock();
        let valid_tuple_view = matches!(
            handle.to_py.get(&bits).map(|entry| &entry.view),
            Some(ManagedView::Tuple { .. })
        );
        if !valid_tuple_view {
            drop(handle);
            for pointer in staged.into_iter().filter(|pointer| !pointer.is_null()) {
                unsafe { self.projection_decref(pointer) };
            }
            return false;
        }
        let entry = handle
            .to_py
            .get_mut(&bits)
            .expect("tuple view disappeared while its handle shard was locked");
        let ManagedView::Tuple { allocation } = &mut entry.view else {
            unreachable!("tuple view changed kind while its handle shard was locked")
        };
        if allocation.len != len {
            drop(handle);
            for pointer in staged.into_iter().filter(|pointer| !pointer.is_null()) {
                unsafe { self.projection_decref(pointer) };
            }
            return false;
        }
        for (index, staged_item) in staged.iter_mut().enumerate() {
            std::mem::swap(&mut allocation.items_mut()[index], staged_item);
        }
        drop(handle);
        for pointer in staged.into_iter().filter(|pointer| !pointer.is_null()) {
            unsafe { self.projection_decref(pointer) };
        }
        true
    }

    /// Adopt the reference stolen by `PyTuple_SetItem` before runtime mutation.
    /// Failure consumes that stolen reference exactly as CPython requires.
    pub unsafe fn prepare_tuple_value(
        &self,
        bits: AbiHandle,
        index: usize,
        value_bits: AbiHandle,
        pointer: *mut PyObject,
    ) -> Option<PreparedTupleValue> {
        let valid_slot = {
            let handle = self.handle_shard(bits).lock();
            matches!(
                handle.to_py.get(&bits).map(|entry| &entry.view),
                Some(ManagedView::Tuple { allocation }) if index < allocation.len
            )
        };
        if !valid_slot || (!pointer.is_null() && !self.pyobj_matches_handle(pointer, value_bits)) {
            unsafe { crate::api::refcount::Py_XDECREF(pointer) };
            if !crate::api::errors::raised_error_pending() {
                unsafe {
                    crate::api::errors::PyErr_SetString(
                        (&raw mut crate::abi_types::PyExc_SystemError).cast::<PyObject>(),
                        c"PyTuple_SetItem projection identity mismatch".as_ptr(),
                    )
                };
            }
            return None;
        }
        if !unsafe { self.projection_adopt_owned_ref(pointer) } {
            unsafe {
                crate::api::refcount::Py_XDECREF(pointer);
            }
            return None;
        }
        Some(PreparedTupleValue {
            bits,
            index,
            pointer: Some(pointer),
        })
    }

    pub fn tuple_view_item_pointer(&self, bits: AbiHandle, index: usize) -> Option<*mut PyObject> {
        let handle = self.handle_shard(bits).lock();
        let entry = handle.to_py.get(&bits)?;
        let ManagedView::Tuple { allocation } = &entry.view else {
            return None;
        };
        allocation.items().get(index).copied()
    }

    pub(super) fn list_projection_pointer(&self, item_bits: AbiHandle) -> Option<*mut PyObject> {
        if crate::api::numbers::is_numeric_handle(item_bits) {
            let (pointer, already_owned) =
                unsafe { crate::api::numbers::materialize_numeric_borrowed_handle(item_bits) };
            if pointer.is_null() {
                return None;
            }
            if already_owned {
                if !unsafe { self.projection_adopt_owned_ref(pointer) } {
                    unsafe { crate::api::refcount::Py_DECREF(pointer) };
                    return None;
                }
            } else if !unsafe { self.projection_incref(pointer) } {
                return None;
            }
            return Some(pointer);
        }
        let pointer = unsafe { self.handle_to_borrowed_pyobj(item_bits) };
        if pointer.is_null() {
            return None;
        }
        if !unsafe { self.projection_incref(pointer) } {
            return None;
        }
        Some(pointer)
    }

    fn prepare_list_value(
        &self,
        bits: AbiHandle,
        item_bits: AbiHandle,
        item_ptr: *mut PyObject,
        reserve_insert: bool,
    ) -> Option<PreparedListValue> {
        let expected_len = {
            let handle = self.handle_shard(bits).lock();
            let entry = handle.to_py.get(&bits)?;
            let ManagedView::List { allocation } = &entry.view else {
                return None;
            };
            if !allocation.sealed || allocation.items != allocation.shadow {
                drop(handle);
                unsafe {
                    crate::api::errors::PyErr_SetString(
                        (&raw mut crate::abi_types::PyExc_SystemError).cast::<PyObject>(),
                        c"cannot mutate a dirty or incomplete list projection".as_ptr(),
                    )
                };
                return None;
            }
            allocation.items.len()
        };
        let pointer = if item_ptr.is_null() {
            self.list_projection_pointer(item_bits)?
        } else {
            if !self.pyobj_matches_handle(item_ptr, item_bits) {
                unsafe {
                    crate::api::errors::PyErr_SetString(
                        (&raw mut crate::abi_types::PyExc_SystemError).cast::<PyObject>(),
                        c"list mutation origin pointer does not match its runtime handle".as_ptr(),
                    )
                };
                return None;
            }
            if !unsafe { self.projection_incref(item_ptr) } {
                return None;
            }
            item_ptr
        };
        if reserve_insert {
            let reserved = {
                let mut handle = self.handle_shard(bits).lock();
                match handle.to_py.get_mut(&bits) {
                    Some(entry) => match &mut entry.view {
                        ManagedView::List { allocation }
                            if allocation.sealed
                                && allocation.items == allocation.shadow
                                && allocation.items.len() == expected_len =>
                        {
                            let items = allocation.items.try_reserve(1).is_ok();
                            // `items` may have moved even if a later reserve
                            // fails, so keep the C-visible pointer truthful.
                            let shadow = allocation.shadow.try_reserve(1).is_ok();
                            let initialized = allocation.initialized.try_reserve(1).is_ok();
                            allocation.publish_storage();
                            items && shadow && initialized
                        }
                        _ => false,
                    },
                    None => false,
                }
            };
            if !reserved {
                unsafe {
                    self.projection_decref(pointer);
                    crate::api::errors::PyErr_NoMemory();
                }
                return None;
            }
        }
        Some(PreparedListValue {
            bits,
            expected_len,
            pointer: Some(pointer),
        })
    }
}

// Prepared list insert/set/projection transactions.
impl ObjectBridge {
    /// Stage one physical projection edge plus capacity for an insertion.
    pub fn prepare_list_insert(
        &self,
        bits: AbiHandle,
        item_bits: AbiHandle,
    ) -> Option<PreparedListValue> {
        self.prepare_list_value(bits, item_bits, std::ptr::null_mut(), true)
    }

    /// Stage an insertion from the exact originating C object. This preserves
    /// CPython identity and reuses the existing carrier instead of allocating
    /// an equivalent scalar proxy.
    pub fn prepare_list_insert_from_pyobj(
        &self,
        bits: AbiHandle,
        item_bits: AbiHandle,
        item_ptr: *mut PyObject,
    ) -> Option<PreparedListValue> {
        self.prepare_list_value(bits, item_bits, item_ptr, true)
    }

    /// Stage one physical projection edge for an indexed replacement.
    pub fn prepare_list_set(
        &self,
        bits: AbiHandle,
        item_bits: AbiHandle,
    ) -> Option<PreparedListValue> {
        self.prepare_list_value(bits, item_bits, std::ptr::null_mut(), false)
    }

    pub fn prepare_list_set_from_pyobj(
        &self,
        bits: AbiHandle,
        item_bits: AbiHandle,
        item_ptr: *mut PyObject,
    ) -> Option<PreparedListValue> {
        self.prepare_list_value(bits, item_bits, item_ptr, false)
    }

    /// Stage a complete future list projection without mutating the live view.
    /// This is the batch path for splice/reorder transactions; common indexed
    /// and append mutations use delta publication instead.
    pub fn prepare_list_projection(
        &self,
        bits: AbiHandle,
        handles: &[AbiHandle],
    ) -> Option<PreparedListProjection> {
        self.prepare_list_projection_inner(bits, handles, None)
    }

    /// Stage a complete future projection from exact physical objects. This is
    /// the batch counterpart of exact-origin append/insert and is the sole path
    /// for slice/extend/repeat transactions that must preserve C identity.
    pub fn prepare_list_projection_from_pyobjs(
        &self,
        bits: AbiHandle,
        handles: &[AbiHandle],
        pointers: &[*mut PyObject],
    ) -> Option<PreparedListProjection> {
        if handles.len() != pointers.len() {
            unsafe {
                crate::api::errors::PyErr_SetString(
                    (&raw mut crate::abi_types::PyExc_SystemError).cast::<PyObject>(),
                    c"list projection handle/pointer length mismatch".as_ptr(),
                )
            };
            return None;
        }
        self.prepare_list_projection_inner(bits, handles, Some(pointers))
    }

    fn prepare_list_projection_inner(
        &self,
        bits: AbiHandle,
        handles: &[AbiHandle],
        exact_pointers: Option<&[*mut PyObject]>,
    ) -> Option<PreparedListProjection> {
        {
            let handle = self.handle_shard(bits).lock();
            let entry = handle.to_py.get(&bits)?;
            let ManagedView::List { allocation } = &entry.view else {
                return None;
            };
            if !allocation.sealed || allocation.items != allocation.shadow {
                unsafe {
                    crate::api::errors::PyErr_SetString(
                        (&raw mut crate::abi_types::PyExc_SystemError).cast::<PyObject>(),
                        c"cannot stage a runtime mutation for a dirty list projection".as_ptr(),
                    )
                };
                return None;
            }
        }
        let mut items: Vec<*mut PyObject> = Vec::new();
        let mut shadow: Vec<*mut PyObject> = Vec::new();
        let mut initialized: Vec<bool> = Vec::new();
        if items.try_reserve_exact(handles.len()).is_err()
            || shadow.try_reserve_exact(handles.len()).is_err()
            || initialized.try_reserve_exact(handles.len()).is_err()
        {
            unsafe { crate::api::errors::PyErr_NoMemory() };
            return None;
        }
        for (index, &item_bits) in handles.iter().enumerate() {
            let pointer = if let Some(pointers) = exact_pointers {
                let pointer = pointers[index];
                if !self.pyobj_matches_handle(pointer, item_bits)
                    || !unsafe { self.projection_incref(pointer) }
                {
                    None
                } else {
                    Some(pointer)
                }
            } else {
                self.list_projection_pointer(item_bits)
            };
            let Some(pointer) = pointer else {
                for pointer in items.into_iter().filter(|pointer| !pointer.is_null()) {
                    unsafe { self.projection_decref(pointer) };
                }
                return None;
            };
            items.push(pointer);
        }
        shadow.extend_from_slice(&items);
        initialized.resize(handles.len(), true);
        Some(PreparedListProjection {
            bits,
            items: Some(items),
            shadow: Some(shadow),
            initialized: Some(initialized),
        })
    }

    pub(super) fn publish_prepared_list_projection(
        &self,
        prepared: &mut PreparedListProjection,
    ) -> RetiredListProjection {
        let next_items = prepared
            .items
            .take()
            .expect("prepared list projection published twice");
        let next_shadow = prepared
            .shadow
            .take()
            .expect("prepared list projection shadow missing");
        let next_initialized = prepared
            .initialized
            .take()
            .expect("prepared list projection initialization missing");
        let old = {
            let mut handle = self.handle_shard(prepared.bits).lock();
            let Some(entry) = handle.to_py.get_mut(&prepared.bits) else {
                eprintln!("molt fatal: list view disappeared during prepared publication");
                std::process::abort();
            };
            let ManagedView::List { allocation } = &mut entry.view else {
                eprintln!("molt fatal: list view changed kind during prepared publication");
                std::process::abort();
            };
            if !allocation.sealed || allocation.items != allocation.shadow {
                eprintln!("molt fatal: list projection became dirty during runtime mutation");
                std::process::abort();
            }
            let old = std::mem::take(&mut allocation.shadow);
            allocation.items = next_items;
            allocation.shadow = next_shadow;
            allocation.initialized = next_initialized;
            allocation.uninitialized_count = 0;
            allocation.sealed = true;
            allocation.publish_storage();
            old
        };
        RetiredListProjection { pointers: old }
    }
}

// In-place list projection mutations that reuse already-prepared storage.
impl ObjectBridge {
    /// Move a clean complete physical projection off the live list and publish
    /// an empty PyListObject without changing projection reference counts.
    /// The returned projection can be reordered and restored after arbitrary
    /// sort callbacks without any fallible allocation.
    pub fn detach_list_projection_for_sort(
        &self,
        bits: AbiHandle,
    ) -> Option<PreparedListProjection> {
        let mut handle = self.handle_shard(bits).lock();
        let entry = handle.to_py.get_mut(&bits)?;
        let ManagedView::List { allocation } = &mut entry.view else {
            return None;
        };
        if !allocation.sealed || allocation.items != allocation.shadow {
            drop(handle);
            unsafe {
                crate::api::errors::PyErr_SetString(
                    (&raw mut crate::abi_types::PyExc_SystemError).cast::<PyObject>(),
                    c"cannot sort a dirty or incomplete list projection".as_ptr(),
                )
            };
            return None;
        }
        let items = std::mem::take(&mut allocation.items);
        let shadow = std::mem::take(&mut allocation.shadow);
        let initialized = std::mem::take(&mut allocation.initialized);
        allocation.sealed = true;
        allocation.publish_storage();
        Some(PreparedListProjection {
            bits,
            items: Some(items),
            shadow: Some(shadow),
            initialized: Some(initialized),
        })
    }

    /// Publish an in-place runtime swap into a clean physical list projection.
    /// Reordering retains the same projection references, so this is O(1),
    /// allocation-free, and performs no refcount traffic.
    pub fn publish_list_swap(&self, bits: AbiHandle, left: usize, right: usize) -> bool {
        let mut handle = self.handle_shard(bits).lock();
        let Some(entry) = handle.to_py.get_mut(&bits) else {
            return false;
        };
        let ManagedView::List { allocation } = &mut entry.view else {
            return false;
        };
        if !allocation.sealed
            || allocation.items != allocation.shadow
            || left >= allocation.items.len()
            || right >= allocation.items.len()
        {
            drop(handle);
            unsafe {
                crate::api::errors::PyErr_SetString(
                    (&raw mut crate::abi_types::PyExc_SystemError).cast::<PyObject>(),
                    c"cannot reorder a dirty, incomplete, or invalid list projection".as_ptr(),
                )
            };
            return false;
        }
        allocation.items.swap(left, right);
        allocation.shadow.swap(left, right);
        allocation.initialized.swap(left, right);
        allocation.publish_storage();
        true
    }

    /// Publish one runtime removal without allocation. The displaced physical
    /// edge is returned for release after the runtime generation is visible.
    pub fn publish_list_remove(&self, bits: AbiHandle, index: usize) -> Option<RetiredListItem> {
        let pointer = {
            let mut handle = self.handle_shard(bits).lock();
            let entry = handle.to_py.get_mut(&bits)?;
            let ManagedView::List { allocation } = &mut entry.view else {
                return None;
            };
            if !allocation.sealed
                || allocation.items != allocation.shadow
                || index >= allocation.items.len()
            {
                return None;
            }
            allocation.items.remove(index);
            let pointer = allocation.shadow.remove(index);
            let was_initialized = allocation.initialized.remove(index);
            if !was_initialized {
                allocation.uninitialized_count = allocation.uninitialized_count.saturating_sub(1);
            }
            allocation.publish_storage();
            pointer
        };
        Some(RetiredListItem {
            pointer: Some(pointer),
        })
    }

    /// Publish a complete-list reversal with no allocation or refcount traffic.
    pub fn publish_list_reverse(&self, bits: AbiHandle) -> bool {
        let mut handle = self.handle_shard(bits).lock();
        let Some(entry) = handle.to_py.get_mut(&bits) else {
            return false;
        };
        let ManagedView::List { allocation } = &mut entry.view else {
            return false;
        };
        if !allocation.sealed || allocation.items != allocation.shadow {
            return false;
        }
        allocation.items.reverse();
        allocation.shadow.reverse();
        allocation.initialized.reverse();
        true
    }

    /// Publish an empty physical list and retire all projection edges without
    /// allocating a replacement pointer array.
    pub fn publish_list_clear(&self, bits: AbiHandle) -> Option<RetiredListProjection> {
        let pointers = {
            let mut handle = self.handle_shard(bits).lock();
            let entry = handle.to_py.get_mut(&bits)?;
            let ManagedView::List { allocation } = &mut entry.view else {
                return None;
            };
            if !allocation.sealed || allocation.items != allocation.shadow {
                return None;
            }
            allocation.items = Vec::new();
            let pointers = std::mem::take(&mut allocation.shadow);
            allocation.initialized.clear();
            allocation.uninitialized_count = 0;
            allocation.sealed = true;
            allocation.publish_storage();
            pointers
        };
        Some(RetiredListProjection { pointers })
    }

    /// Pull the canonical runtime list into its CPython pointer-array
    /// projection. Every published item owns one separately ledgered C edge;
    /// old edges are released only after the new object header and buffer have
    /// been published under the handle shard.
    pub fn refresh_list_view(&self, bits: AbiHandle) -> bool {
        let (old_len, initialized) = {
            let handle = self.handle_shard(bits).lock();
            let Some(entry) = handle.to_py.get(&bits) else {
                return true;
            };
            let ManagedView::List { allocation } = &entry.view else {
                return true;
            };
            (allocation.items.len(), allocation.initialized.clone())
        };
        let hooks = crate::hooks::hooks_or_stubs();
        let len = unsafe { (hooks.list_len)(bits) };
        let preserve_uninitialized = len == old_len && initialized.iter().any(|value| !*value);
        let next_initialized = if preserve_uninitialized {
            initialized
        } else {
            vec![true; len]
        };
        let mut staged: Vec<*mut PyObject> = Vec::new();
        if staged.try_reserve_exact(len).is_err() {
            unsafe { crate::api::errors::PyErr_NoMemory() };
            return false;
        }
        for (index, is_initialized) in next_initialized.iter().copied().enumerate() {
            if !is_initialized {
                staged.push(std::ptr::null_mut());
                continue;
            }
            let result = unsafe { (hooks.list_item)(bits, index) };
            let crate::hooks::DecodedHandleResult::Ok(item_bits) = result.decode() else {
                for pointer in staged.into_iter().filter(|pointer| !pointer.is_null()) {
                    unsafe { self.projection_decref(pointer) };
                }
                unsafe { ensure_result_error(c"runtime list snapshot item missing") };
                return false;
            };
            let Some(pointer) = self.list_projection_pointer(item_bits) else {
                for pointer in staged.into_iter().filter(|pointer| !pointer.is_null()) {
                    unsafe { self.projection_decref(pointer) };
                }
                return false;
            };
            staged.push(pointer);
        }
        let old = {
            let mut handle = self.handle_shard(bits).lock();
            let Some(entry) = handle.to_py.get_mut(&bits) else {
                drop(handle);
                for pointer in staged.into_iter().filter(|pointer| !pointer.is_null()) {
                    unsafe { self.projection_decref(pointer) };
                }
                return false;
            };
            let ManagedView::List { allocation } = &mut entry.view else {
                drop(handle);
                for pointer in staged.into_iter().filter(|pointer| !pointer.is_null()) {
                    unsafe { self.projection_decref(pointer) };
                }
                return false;
            };
            let old = std::mem::take(&mut allocation.shadow);
            allocation.items = staged;
            allocation.shadow = allocation.items.clone();
            allocation.initialized = next_initialized;
            allocation.uninitialized_count = allocation
                .initialized
                .iter()
                .filter(|value| !**value)
                .count();
            allocation.sealed = allocation.uninitialized_count == 0;
            allocation.publish_storage();
            old
        };
        for pointer in old.into_iter().filter(|pointer| !pointer.is_null()) {
            unsafe { self.projection_decref(pointer) };
        }
        true
    }
}

// Direct list construction slots and stolen-reference publication.
impl ObjectBridge {
    /// Put a freshly allocated list projection into CPython's construction
    /// state: logical size is retained, but every C-visible item slot is NULL.
    pub fn mark_list_view_uninitialized(&self, bits: AbiHandle) -> bool {
        let old = {
            let mut handle = self.handle_shard(bits).lock();
            let Some(entry) = handle.to_py.get_mut(&bits) else {
                return false;
            };
            let ManagedView::List { allocation } = &mut entry.view else {
                return false;
            };
            let old = std::mem::take(&mut allocation.shadow);
            allocation.items.fill(std::ptr::null_mut());
            allocation
                .shadow
                .resize(allocation.items.len(), std::ptr::null_mut());
            allocation.mark_uninitialized();
            old
        };
        for pointer in old.into_iter().filter(|pointer| !pointer.is_null()) {
            unsafe { self.projection_decref(pointer) };
        }
        true
    }

    pub fn list_view_item_initialized(&self, bits: AbiHandle, index: usize) -> Option<bool> {
        let handle = self.handle_shard(bits).lock();
        let entry = handle.to_py.get(&bits)?;
        let ManagedView::List { allocation } = &entry.view else {
            return None;
        };
        allocation.initialized.get(index).copied()
    }

    /// Borrow the exact physical object stored in a clean initialized list
    /// slot. C list reads are identity reads, not value rematerialization:
    /// returning a fresh equal numeric carrier here violates `is` and loses the
    /// originating extension object's address. The allocation's projection
    /// edge owns the pointer for the duration of the ordinary CPython borrowed
    /// reference contract.
    pub fn list_view_item_pointer(&self, bits: AbiHandle, index: usize) -> Option<*mut PyObject> {
        let handle = self.handle_shard(bits).lock();
        let entry = handle.to_py.get(&bits)?;
        let ManagedView::List { allocation } = &entry.view else {
            return None;
        };
        if allocation.initialized.get(index).copied() != Some(true) {
            return None;
        }
        allocation
            .items
            .get(index)
            .copied()
            .filter(|ptr| !ptr.is_null())
    }

    /// Publish one successful runtime indexed store into the physical list.
    /// `pointer` is the reference stolen by PyList_SetItem; ownership is
    /// transferred directly into the projection rather than decrefing and
    /// rematerializing the complete list. The old projection edge is released
    /// only after the sidecar is coherent, so its finalizer may safely re-enter.
    pub fn publish_list_set_from_stolen(
        &self,
        bits: AbiHandle,
        index: usize,
        pointer: *mut PyObject,
    ) -> bool {
        let old = {
            let mut handle = self.handle_shard(bits).lock();
            let Some(entry) = handle.to_py.get_mut(&bits) else {
                eprintln!("molt fatal: list view disappeared during indexed publication");
                std::process::abort();
            };
            let ManagedView::List { allocation } = &mut entry.view else {
                eprintln!("molt fatal: list view changed kind during indexed publication");
                std::process::abort();
            };
            let Some(current) = allocation.items.get_mut(index) else {
                eprintln!("molt fatal: runtime accepted an out-of-range list store");
                std::process::abort();
            };
            let old = allocation.shadow[index];
            if *current != old {
                eprintln!("molt fatal: indexed list store began with a dirty direct slot");
                std::process::abort();
            }
            *current = pointer;
            allocation.shadow[index] = pointer;
            let initialized = !pointer.is_null();
            if allocation.initialized[index] != initialized {
                if initialized {
                    allocation.uninitialized_count -= 1;
                } else {
                    allocation.uninitialized_count += 1;
                }
                allocation.initialized[index] = initialized;
            }
            allocation.sealed = allocation.uninitialized_count == 0;
            old
        };
        if !old.is_null() {
            unsafe { self.projection_decref(old) };
        }
        true
    }

    /// Reserve and publish projection-ledger ownership for the reference that
    /// PyList_SetItem will steal. This must happen before the runtime store so
    /// the subsequent physical publication is allocation-free.
    pub unsafe fn prepare_list_set_stolen_ref(&self, pointer: *mut PyObject) -> bool {
        unsafe { self.projection_adopt_owned_ref(pointer) }
    }

    /// Roll back a prepared stolen-reference ledger edge when the runtime store
    /// fails before physical publication. The caller still owns the C
    /// reference, so this changes only ledger state and performs no DECREF.
    pub unsafe fn cancel_list_set_stolen_ref(&self, pointer: *mut PyObject) {
        unsafe { self.projection_unadopt_owned_ref(pointer) };
    }
}

// C-written list projection validation, runtime commit, traversal, and clear.
impl ObjectBridge {
    /// Commit what C wrote into a PyListObject: stealing stores through
    /// `ob_item`, and a new `ob_size` within `allocated`. Partial mode supports
    /// PyList_SetItem filling a construction list out of order; complete mode is
    /// required at every C-to-runtime observation boundary.
    pub(super) fn commit_list_view_inner(&self, bits: AbiHandle, require_complete: bool) -> bool {
        let _runtime_gil = crate::hooks::RuntimeGilGuard::ensure();
        let Some(sync) = ListSyncGuard::enter(bits) else {
            unsafe {
                crate::api::errors::PyErr_SetString(
                    (&raw mut crate::abi_types::PyExc_SystemError).cast::<PyObject>(),
                    c"recursive direct PyListObject synchronization".as_ptr(),
                )
            };
            return false;
        };
        let (changes, resized, remaining_uninitialized, has_null_change) = {
            let handle = self.handle_shard(bits).lock();
            let Some(entry) = handle.to_py.get(&bits) else {
                return true;
            };
            let ManagedView::List { allocation } = &entry.view else {
                return true;
            };
            let object = unsafe { &*allocation.object.get() };
            let storage = if allocation.items.capacity() == 0 {
                std::ptr::null_mut()
            } else {
                allocation.items.as_ptr().cast_mut()
            };
            let written = usize::try_from(object.ob_base.ob_size)
                .ok()
                .filter(|&written| written <= allocation.items.capacity());
            let Some(written) = written.filter(|_| std::ptr::eq(object.ob_item, storage)) else {
                // Error materialization re-enters bridge identity/projection
                // lookup. No Python operation may run under a shard lock.
                drop(handle);
                unsafe {
                    crate::api::errors::PyErr_SetString(
                        (&raw mut crate::abi_types::PyExc_SystemError).cast::<PyObject>(),
                        c"invalid direct PyListObject layout state".as_ptr(),
                    )
                };
                return false;
            };
            // Slots past the length that C wrote are no longer list items.
            let live = written.min(allocation.items.len());
            let mut remaining_uninitialized = allocation.uninitialized_count
                - allocation.initialized[live..]
                    .iter()
                    .filter(|initialized| !**initialized)
                    .count();
            let mut change_count = 0usize;
            let mut has_null_change = false;
            for ((current, shadow), was_initialized) in allocation.items[..live]
                .iter()
                .copied()
                .zip(allocation.shadow.iter().copied())
                .zip(allocation.initialized.iter().copied())
            {
                if current != shadow || (!was_initialized && !current.is_null()) {
                    change_count += 1;
                    has_null_change |= current.is_null();
                    if !was_initialized && !current.is_null() {
                        remaining_uninitialized = remaining_uninitialized.saturating_sub(1);
                    }
                }
            }
            let mut changes = Vec::new();
            if change_count != 0 {
                if changes.try_reserve_exact(change_count).is_err() {
                    drop(handle);
                    unsafe { crate::api::errors::PyErr_NoMemory() };
                    return false;
                }
                for (index, ((current, shadow), was_initialized)) in allocation.items[..live]
                    .iter()
                    .copied()
                    .zip(allocation.shadow.iter().copied())
                    .zip(allocation.initialized.iter().copied())
                    .enumerate()
                {
                    if current != shadow || (!was_initialized && !current.is_null()) {
                        changes.push((index, current, shadow));
                    }
                }
            }
            let resized = (written != allocation.items.len()).then_some(written);
            (changes, resized, remaining_uninitialized, has_null_change)
        };
        if has_null_change {
            unsafe {
                crate::api::errors::PyErr_SetString(
                    (&raw mut crate::abi_types::PyExc_SystemError).cast::<PyObject>(),
                    c"direct PyListObject replacement published a NULL item".as_ptr(),
                )
            };
            return false;
        }
        // A new length ends construction: the runtime list takes it only whole.
        if (require_complete || resized.is_some()) && remaining_uninitialized != 0 {
            unsafe {
                crate::api::errors::PyErr_SetString(
                    (&raw mut crate::abi_types::PyExc_SystemError).cast::<PyObject>(),
                    c"PyList_New result escaped with uninitialized item slots".as_ptr(),
                )
            };
            return false;
        }
        if changes.is_empty() {
            drop(sync);
            return resized.is_none_or(|written| self.commit_list_view_length(bits, written));
        }
        let hooks = crate::hooks::hooks_or_stubs();
        let mut staged: Vec<DirectListCommitCell> = Vec::new();
        if staged.try_reserve_exact(changes.len()).is_err() {
            unsafe { crate::api::errors::PyErr_NoMemory() };
            return false;
        }
        for (index, pointer, old_projection) in changes.iter().copied() {
            let Some(new_bits) = self.acquire_direct_list_value(pointer) else {
                for cell in staged {
                    unsafe { (hooks.dec_ref)(cell.new_bits) };
                }
                return false;
            };
            staged.push(DirectListCommitCell {
                index,
                pointer,
                old_projection,
                new_bits,
                old_bits: None,
                rollback_displaced: None,
            });
        }
        for (adopted, cell) in staged.iter().enumerate() {
            if !unsafe { self.projection_adopt_owned_ref(cell.pointer) } {
                for rollback in staged.iter().take(adopted) {
                    unsafe { self.projection_unadopt_owned_ref(rollback.pointer) };
                }
                for cell in staged {
                    unsafe { (hooks.dec_ref)(cell.new_bits) };
                }
                return false;
            }
        }
        let mut apply_failed = false;
        for cell in &mut staged {
            match unsafe { (hooks.list_set)(bits, cell.index, cell.new_bits) }.decode() {
                crate::hooks::DecodedHandleResult::Ok(old_bits) => {
                    cell.old_bits = Some(old_bits);
                }
                crate::hooks::DecodedHandleResult::Missing
                | crate::hooks::DecodedHandleResult::Error => {
                    apply_failed = true;
                    break;
                }
            }
        }
        if apply_failed {
            for cell in staged.iter_mut().rev() {
                let Some(old_bits) = cell.old_bits else {
                    continue;
                };
                let crate::hooks::DecodedHandleResult::Ok(displaced) =
                    (unsafe { (hooks.list_set)(bits, cell.index, old_bits) }).decode()
                else {
                    eprintln!(
                        "molt fatal: direct list commit rollback failed under the runtime GIL"
                    );
                    std::process::abort();
                };
                cell.rollback_displaced = Some(displaced);
            }
            for cell in &staged {
                unsafe { self.projection_unadopt_owned_ref(cell.pointer) };
            }
            drop(sync);
            for cell in staged {
                if let Some(displaced) = cell.rollback_displaced {
                    unsafe { (hooks.dec_ref)(displaced) };
                }
                if let Some(old_bits) = cell.old_bits {
                    unsafe { (hooks.dec_ref)(old_bits) };
                }
                unsafe { (hooks.dec_ref)(cell.new_bits) };
            }
            unsafe { ensure_result_error(c"runtime list snapshot commit failed") };
            return false;
        }

        {
            let mut handle = self.handle_shard(bits).lock();
            let Some(entry) = handle.to_py.get_mut(&bits) else {
                eprintln!("molt fatal: list view disappeared during direct commit");
                std::process::abort();
            };
            let ManagedView::List { allocation } = &mut entry.view else {
                eprintln!("molt fatal: list view changed kind during direct commit");
                std::process::abort();
            };
            for cell in &staged {
                if allocation.items[cell.index] != cell.pointer
                    || allocation.shadow[cell.index] != cell.old_projection
                {
                    eprintln!("molt fatal: direct list slots changed under the runtime GIL");
                    std::process::abort();
                }
                allocation.shadow[cell.index] = cell.pointer;
                if !allocation.initialized[cell.index] {
                    allocation.uninitialized_count =
                        allocation.uninitialized_count.saturating_sub(1);
                    allocation.initialized[cell.index] = true;
                }
            }
            allocation.sealed = allocation.uninitialized_count == 0;
        }

        // A direct store moves no reference count: C owns the pointer that it
        // took out of the slot, and releases it or stores it elsewhere.
        for cell in &staged {
            unsafe { self.projection_unadopt_owned_ref(cell.old_projection) };
        }
        // The slots are now coherent. Take the new length, then release the
        // displaced runtime edges, so that a finalizer sees the final list.
        drop(sync);
        let committed = resized.is_none_or(|written| self.commit_list_view_length(bits, written));
        for cell in staged {
            unsafe {
                (hooks.dec_ref)(cell.new_bits);
                (hooks.dec_ref)(
                    cell.old_bits
                        .expect("successful list commit missing old value"),
                );
            }
        }
        committed
    }

    /// Own the runtime value of a pointer that C stored in a list slot. It
    /// publishes numeric identity and never observes a managed child: a raw
    /// slot may legally point back to its list.
    fn acquire_direct_list_value(&self, pointer: *mut PyObject) -> Option<AbiHandle> {
        match self.semantic_handle_for_pyobj(pointer) {
            Ok(Some(value)) => {
                unsafe { (crate::hooks::hooks_or_stubs().inc_ref)(value.bits()) };
                Some(value.bits())
            }
            Ok(None) => unsafe { self.molt_value_for_pyobj(pointer) },
            Err(()) => None,
        }
    }

    /// Take the length that C wrote with `Py_SET_SIZE` into the runtime list.
    /// The slots both lengths share are already committed. The C view first
    /// returns to the runtime's length; one slice store then moves both.
    fn commit_list_view_length(&self, bits: AbiHandle, written: usize) -> bool {
        let (len, tail, added) = {
            let mut handle = self.handle_shard(bits).lock();
            let Some(entry) = handle.to_py.get_mut(&bits) else {
                return true;
            };
            let ManagedView::List { allocation } = &mut entry.view else {
                return true;
            };
            let len = allocation.items.len();
            let mut tail: Vec<*mut PyObject> = Vec::new();
            let mut added: Vec<*mut PyObject> = Vec::new();
            if tail.try_reserve_exact(len.saturating_sub(written)).is_err()
                || added
                    .try_reserve_exact(written.saturating_sub(len))
                    .is_err()
            {
                drop(handle);
                unsafe { crate::api::errors::PyErr_NoMemory() };
                return false;
            }
            tail.extend_from_slice(&allocation.shadow[written.min(len)..]);
            // SAFETY: ingress checked `written` against the capacity of this
            // allocation, and C stores a slot before it counts the slot.
            added.extend(
                (len..written).map(|index| unsafe { *allocation.items.as_ptr().add(index) }),
            );
            if added.is_empty() || added.iter().all(|pointer| !pointer.is_null()) {
                allocation.publish_storage();
            }
            (len, tail, added)
        };
        if added.iter().any(|pointer| pointer.is_null()) {
            unsafe {
                crate::api::errors::PyErr_SetString(
                    (&raw mut crate::abi_types::PyExc_SystemError).cast::<PyObject>(),
                    c"direct PyListObject growth published a NULL item".as_ptr(),
                )
            };
            return false;
        }
        if written < len {
            self.restore_list_view_tail(bits, written, tail)
                && self.store_list_view_tail(bits, written, len, &[], &[])
        } else {
            let hooks = crate::hooks::hooks_or_stubs();
            let mut values: Vec<AbiHandle> = Vec::new();
            let mut stored = values.try_reserve_exact(added.len()).is_ok();
            if !stored {
                unsafe { crate::api::errors::PyErr_NoMemory() };
            }
            for &pointer in &added {
                if !stored {
                    break;
                }
                match self.acquire_direct_list_value(pointer) {
                    Some(value) => values.push(value),
                    None => stored = false,
                }
            }
            stored = stored && self.store_list_view_tail(bits, len, len, &values, &added);
            // The store took its own references. The slots of C held these.
            for value in values {
                unsafe { (hooks.dec_ref)(value) };
            }
            for pointer in added {
                unsafe { crate::api::refcount::Py_DECREF(pointer) };
            }
            stored
        }
    }

    /// Give each slot past `written` the item that the runtime list still
    /// holds there. C keeps the reference of each item that the slot had.
    fn restore_list_view_tail(
        &self,
        bits: AbiHandle,
        written: usize,
        mut tail: Vec<*mut PyObject>,
    ) -> bool {
        let hooks = crate::hooks::hooks_or_stubs();
        let mut placeholders: Vec<usize> = Vec::new();
        for offset in 0..tail.len() {
            if !tail[offset].is_null() {
                continue;
            }
            // This slot never held an item. The runtime list has a placeholder.
            let item = unsafe { (hooks.list_item)(bits, written + offset) };
            let pointer = match item.decode() {
                crate::hooks::DecodedHandleResult::Ok(item) => self.list_projection_pointer(item),
                _ => None,
            };
            let Some(pointer) = pointer.filter(|_| placeholders.try_reserve(1).is_ok()) else {
                for offset in placeholders {
                    unsafe { self.projection_decref(tail[offset]) };
                }
                unsafe { ensure_result_error(c"runtime list placeholder missing") };
                return false;
            };
            tail[offset] = pointer;
            placeholders.push(offset);
        }
        let mut next = placeholders.iter().copied().peekable();
        for (offset, &pointer) in tail.iter().enumerate() {
            if next.next_if_eq(&offset).is_none() {
                unsafe { crate::api::refcount::Py_INCREF(pointer) };
            }
        }
        let mut handle = self.handle_shard(bits).lock();
        let Some(entry) = handle.to_py.get_mut(&bits) else {
            eprintln!("molt fatal: list view disappeared during length commit");
            std::process::abort();
        };
        let ManagedView::List { allocation } = &mut entry.view else {
            eprintln!("molt fatal: list view changed kind during length commit");
            std::process::abort();
        };
        allocation.items[written..].copy_from_slice(&tail);
        allocation.shadow[written..].copy_from_slice(&tail);
        allocation.initialized[written..].fill(true);
        allocation.uninitialized_count = 0;
        allocation.sealed = true;
        true
    }

    /// Replace `[low, high)`, the end of the list, in the runtime and C views.
    fn store_list_view_tail(
        &self,
        bits: AbiHandle,
        low: usize,
        high: usize,
        values: &[AbiHandle],
        pointers: &[*mut PyObject],
    ) -> bool {
        let mut future: Vec<*mut PyObject> = Vec::new();
        if future.try_reserve_exact(low + pointers.len()).is_err() {
            unsafe { crate::api::errors::PyErr_NoMemory() };
            return false;
        }
        {
            let handle = self.handle_shard(bits).lock();
            if let Some(entry) = handle.to_py.get(&bits)
                && let ManagedView::List { allocation } = &entry.view
            {
                future.extend_from_slice(&allocation.items[..low]);
            }
        }
        future.extend_from_slice(pointers);
        let status = unsafe {
            (crate::hooks::hooks_or_stubs().list_set_slice)(
                bits,
                low as isize,
                high as isize,
                values.as_ptr(),
                values.len(),
                future.as_ptr(),
                future.len(),
            )
        };
        if status < 0 {
            unsafe { ensure_result_error(c"runtime list length commit failed") };
        }
        status >= 0
    }
}

// Completed list projection commit wrappers, GC traversal, and clear.
impl ObjectBridge {
    pub fn commit_list_view_partial(&self, bits: AbiHandle) -> bool {
        self.commit_list_view_inner(bits, false)
    }

    pub fn commit_list_view(&self, bits: AbiHandle) -> bool {
        self.commit_list_view_inner(bits, true)
    }

    /// Visit independently owned physical C edges in the mixed GC graph.
    /// Exception members and CFunction.m_module are ordinary C owners. Clean
    /// list slots mirror runtime edges; only dirty direct C writes add an edge.
    /// Copy pointers under the parent lock and classify after dropping it so
    /// self/same-shard edges cannot deadlock. Fixed layouts stay on the stack.
    pub fn visit_physical_owned_edges_for_gc(
        &self,
        bits: AbiHandle,
        visit: &mut dyn FnMut(crate::NativeGcEdge),
    ) {
        enum Fields {
            Fixed([*mut PyObject; EXCEPTION_VIEW_POINTER_FIELDS]),
            List(Vec<*mut PyObject>),
        }

        let fields = {
            let handle = self.handle_shard(bits).lock();
            let Some(entry) = handle.to_py.get(&bits) else {
                return;
            };
            match &entry.view {
                ManagedView::Exception(allocation) => {
                    Fields::Fixed(unsafe { allocation.state().pointers() })
                }
                ManagedView::CFunction(object) => {
                    let mut fields = [std::ptr::null_mut(); EXCEPTION_VIEW_POINTER_FIELDS];
                    fields[0] = unsafe { (*object.get()).func.m_module };
                    Fields::Fixed(fields)
                }
                ManagedView::List { allocation } => Fields::List(
                    allocation
                        .items
                        .iter()
                        .copied()
                        .zip(allocation.shadow.iter().copied())
                        .filter_map(|(current, shadow)| {
                            (current != shadow && !current.is_null()).then_some(current)
                        })
                        .collect(),
                ),
                _ => return,
            }
        };
        let fields: &[*mut PyObject] = match &fields {
            Fields::Fixed(fields) => fields,
            Fields::List(fields) => fields,
        };
        for &field in fields {
            if let Some(edge) = crate::NativeGcEdge::from_pyobj(self, field) {
                visit(edge);
            }
        }
    }

    /// Publish an empty list projection before releasing its C ownership edges.
    pub fn clear_list_view(&self, bits: AbiHandle) -> Option<RetiredClearedListProjection> {
        let (items, shadow) = {
            let mut handle = self.handle_shard(bits).lock();
            let entry = handle.to_py.get_mut(&bits)?;
            let ManagedView::List { allocation } = &mut entry.view else {
                return None;
            };
            let items = std::mem::take(&mut allocation.items);
            let shadow = std::mem::take(&mut allocation.shadow);
            let initialized = std::mem::take(&mut allocation.initialized);
            allocation.uninitialized_count = 0;
            allocation.sealed = true;
            allocation.publish_storage();
            drop(initialized);
            (items, shadow)
        };
        debug_assert_eq!(items.len(), shadow.len());
        Some(RetiredClearedListProjection { items, shadow })
    }
}
