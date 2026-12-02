//! Completion of native callbacks that borrow managed operand projections.
//!
//! Capture the callback's direct operands before reentry. Completion publishes
//! mutable views on success and failure through the bridge observation authority;
//! it never walks object fields or keeps a second dirty-object registry.

use crate::abi_types::PyObject;
use crate::api::{errors, mapping, refcount, sequences};
use crate::bridge::GLOBAL_BRIDGE;
use std::os::raw::c_int;
use std::ptr;

fn synchronize_operands(
    custody: &crate::hooks::ForeignExecutionGuard,
    operands: impl Iterator<Item = *mut PyObject>,
) -> bool {
    custody.validate();
    let mut synchronized = true;
    // Keep the first error in its original channel and observe its presence
    // independently of C-view projection.
    // Later observations run with both exact channels preserved on their
    // own stacks, so one failure never skips publication of other operands.
    for operand in operands {
        if operand.is_null() || GLOBAL_BRIDGE.molt_handle_for_pyobj(operand).is_none() {
            continue;
        }
        let observe = || {
            let observed = GLOBAL_BRIDGE.observed_handle_for_pyobj(operand).is_some();
            if !observed {
                unsafe {
                    crate::bridge::ensure_result_error(
                        c"native callback operand synchronization failed",
                    )
                };
            }
            observed && !errors::raised_error_pending()
        };
        let observed = if errors::raised_error_pending() {
            errors::with_preserved_error(observe)
        } else {
            observe()
        };
        synchronized &= observed;
    }
    synchronized
}

unsafe fn complete_callable_result(
    custody: &crate::hooks::ForeignExecutionGuard,
    operands: impl Iterator<Item = *mut PyObject>,
    result: *mut PyObject,
    operation: &str,
) -> *mut PyObject {
    custody.validate();
    let result = unsafe { errors::check_callable_result(result, operation) };
    if synchronize_operands(custody, operands) {
        result
    } else {
        unsafe { refcount::Py_XDECREF(result) };
        ptr::null_mut()
    }
}

/// Complete a fixed-arity vector call using the ingress's existing owners.
///
/// # Safety
/// Each view must have a strong reference owned by the ingress before the
/// callback runs, through this operation. The fixed vector owns the pointers
/// independently of any objects the callback may mutate. A non-null result
/// must be an owned reference returned by the callback.
#[doc(hidden)]
pub unsafe fn complete_owned_vector_callable_result(
    custody: &crate::hooks::ForeignExecutionGuard,
    views: &[*mut PyObject],
    result: *mut PyObject,
    operation: &str,
) -> *mut PyObject {
    let operands = views
        .iter()
        .copied()
        .enumerate()
        .filter_map(|(index, view)| (!views[..index].contains(&view)).then_some(view));
    unsafe { complete_callable_result(custody, operands, result, operation) }
}

/// Internal cross-crate runtime integration; not a C-API surface.
#[doc(hidden)]
pub struct CallbackOperands<const N: usize> {
    custody: crate::hooks::ForeignExecutionGuard,
    roots: [*mut PyObject; N],
    inline: [*mut PyObject; 8],
    inline_len: usize,
    spill: Vec<*mut PyObject>,
}

impl<const N: usize> CallbackOperands<N> {
    /// Fixed protocol operands stay on the stack; descriptor completion adds no
    /// allocation. Argument snapshots retain values even if a callback clears
    /// its kwargs dictionary or replaces a container entry during reentry.
    pub(crate) unsafe fn new(mut roots: [*mut PyObject; N]) -> Self {
        let custody = crate::hooks::ForeignExecutionGuard::capture();
        for index in 0..N {
            if roots[..index].contains(&roots[index]) {
                roots[index] = ptr::null_mut();
            } else {
                unsafe { refcount::Py_XINCREF(roots[index]) };
            }
        }
        Self {
            custody,
            roots,
            inline: [ptr::null_mut(); 8],
            inline_len: 0,
            spill: Vec::new(),
        }
    }

    fn reserve_arguments(&mut self, count: usize) -> bool {
        if self
            .spill
            .try_reserve_exact(count.saturating_sub(self.inline.len()))
            .is_err()
        {
            unsafe { errors::PyErr_NoMemory() };
            return false;
        }
        true
    }

    unsafe fn push_argument(&mut self, value: *mut PyObject) -> bool {
        if value.is_null() {
            if !errors::raised_error_pending() {
                unsafe { errors::PyErr_BadInternalCall() };
            }
            return false;
        }
        // Root and inline deduplication is bounded independently of arity.
        // The spill remains linear even for very large repeated argument lists.
        if self.roots.contains(&value) || self.inline[..self.inline_len].contains(&value) {
            return true;
        }
        if self.inline_len == self.inline.len() && self.spill.try_reserve(1).is_err() {
            unsafe { errors::PyErr_NoMemory() };
            return false;
        }
        unsafe { refcount::Py_INCREF(value) };
        if self.inline_len < self.inline.len() {
            self.inline[self.inline_len] = value;
            self.inline_len += 1;
        } else {
            self.spill.push(value);
        }
        true
    }

    /// Capture a native callback's direct vector operands.
    ///
    /// # Safety
    /// Non-null roots and every value must be live Python objects; values must
    /// remain readable through capture. Null roots denote absent operands.
    pub unsafe fn from_vector(roots: [*mut PyObject; N], values: &[*mut PyObject]) -> Option<Self> {
        let mut operands = unsafe { Self::new(roots) };
        if !operands.reserve_arguments(values.len()) {
            return None;
        }
        for &value in values {
            if !unsafe { operands.push_argument(value) } {
                return None;
            }
        }
        Some(operands)
    }

    /// Capture container operands and their direct entries before reentry.
    ///
    /// # Safety
    /// Non-null pointers must be live Python objects. `args` must be a tuple
    /// and `kwargs` a dictionary when present; roots may include either.
    pub unsafe fn from_tuple_dict(
        roots: [*mut PyObject; N],
        args: *mut PyObject,
        kwargs: *mut PyObject,
    ) -> Option<Self> {
        let mut operands = unsafe { Self::new(roots) };
        let positional = if args.is_null() {
            0
        } else {
            unsafe { sequences::PyTuple_Size(args) }
        };
        if positional < 0 {
            return None;
        }
        let keywords = if kwargs.is_null() {
            0
        } else {
            unsafe { mapping::PyDict_Size(kwargs) }
        };
        if keywords < 0 {
            return None;
        }
        let Some(count) = (keywords as usize)
            .checked_mul(2)
            .and_then(|count| count.checked_add(positional as usize))
        else {
            unsafe { errors::PyErr_NoMemory() };
            return None;
        };
        if !operands.reserve_arguments(count) {
            return None;
        }
        if !args.is_null() {
            for index in 0..positional {
                let value = unsafe { sequences::PyTuple_GetItem(args, index) };
                if !unsafe { operands.push_argument(value) } {
                    return None;
                }
            }
        }
        if !kwargs.is_null() {
            let (mut pos, mut key, mut value) = (0, ptr::null_mut(), ptr::null_mut());
            while unsafe {
                mapping::PyDict_Next(kwargs, &raw mut pos, &raw mut key, &raw mut value)
            } != 0
            {
                if !unsafe { operands.push_argument(key) }
                    || !unsafe { operands.push_argument(value) }
                {
                    return None;
                }
            }
        }
        Some(operands)
    }

    fn operands(&self) -> impl Iterator<Item = *mut PyObject> {
        self.roots
            .iter()
            .chain(&self.inline[..self.inline_len])
            .chain(&self.spill)
            .copied()
    }

    fn synchronize(&self) -> bool {
        synchronize_operands(&self.custody, self.operands())
    }

    /// Validate the native result and publish captured mutable projections.
    ///
    /// # Safety
    /// `result` is null or an owned Python reference returned by the callback.
    /// Completion consumes that reference on failure and lends it on success.
    pub unsafe fn complete_result(&self, result: *mut PyObject, operation: &str) -> *mut PyObject {
        self.custody.validate();
        let result = unsafe { errors::check_native_result(result, operation) };
        unsafe { self.synchronize_result(result) }
    }

    /// Complete an actual Python callable, whose successful pointer must have
    /// no error, then publish the same captured mutable operands.
    ///
    /// # Safety
    /// `result` is null or an owned Python reference returned by the callable.
    pub unsafe fn complete_callable_result(
        &self,
        result: *mut PyObject,
        operation: &str,
    ) -> *mut PyObject {
        unsafe { complete_callable_result(&self.custody, self.operands(), result, operation) }
    }

    unsafe fn synchronize_result(&self, result: *mut PyObject) -> *mut PyObject {
        if self.synchronize() {
            result
        } else {
            unsafe { crate::api::refcount::Py_XDECREF(result) };
            ptr::null_mut()
        }
    }

    pub(crate) unsafe fn complete_status(&self, status: c_int, operation: &str) -> c_int {
        self.custody.validate();
        let status = unsafe { errors::check_native_status(status, operation) };
        if self.synchronize() { status } else { -1 }
    }
}

impl<const N: usize> Drop for CallbackOperands<N> {
    fn drop(&mut self) {
        self.custody.validate();
        unsafe {
            for &object in &self.spill {
                crate::api::refcount::Py_XDECREF(object);
            }
            for &object in &self.inline[..self.inline_len] {
                crate::api::refcount::Py_XDECREF(object);
            }
            for &object in &self.roots {
                crate::api::refcount::Py_XDECREF(object);
            }
        }
    }
}
