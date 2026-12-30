use crate::BuiltinExc;
use crate::RuntimeName;
pub(crate) mod bind;
pub(crate) mod class_init;
mod class_signatures_generated;
pub(crate) mod dispatch;
pub(crate) mod function;
pub(crate) mod type_policy;

use crate::builtins::attr::{DescriptorCallPolicy, bind_slot_method, class_attr_lookup_raw_mro};
use crate::{
    MoltObject, PyToken, TYPE_ID_STATICMETHOD, TYPE_ID_TYPE, builtin_classes, dec_ref_bits,
    inc_ref_bits, obj_from_bits, object_class_bits, object_type_id, raise_exception,
    raise_not_callable, staticmethod_func_bits,
};

/// Preserve the caller's handler-stack baseline across every runtime invocation.
/// This scalar marker is distinct from the exception stack and pending exception;
/// callbacks may change those objects, and this guard never clears or replaces them.
pub(crate) struct ExceptionBaselineGuard {
    previous: usize,
}

impl ExceptionBaselineGuard {
    #[inline]
    pub(crate) fn new() -> Self {
        Self {
            previous: crate::exception_stack_baseline_get(),
        }
    }

    /// Raw compiled bodies have no ordinary function-entry prologue. Their
    /// handler cleanup starts above the caller's currently installed levels.
    /// Only cold body dispatch uses this; normal call wrappers retain their
    /// existing save/restore behavior.
    #[inline]
    pub(crate) fn enter_at_current_depth(_py: &PyToken<'_>) -> Self {
        let guard = Self::new();
        crate::exception_stack_baseline_set(crate::builtins::exceptions::exception_stack_depth());
        guard
    }
}

impl Drop for ExceptionBaselineGuard {
    #[inline]
    fn drop(&mut self) {
        crate::exception_stack_baseline_set(self.previous);
    }
}

/// Consume the owned result of a call whose value is intentionally ignored.
///
/// All Python-call boundaries return a new owning reference, including the
/// `None` success sentinel.  Keeping the discard at a named boundary prevents
/// statement-like consumers (`__set__`, `__delete__`, and lifecycle hooks)
/// from silently leaking successful heap-valued returns.
#[inline]
pub(crate) fn discard_owned_call_result(_py: &PyToken<'_>, result_bits: u64) {
    dec_ref_bits(_py, result_bits);
}

use crate::AttributeLookup;

/// A builtin `staticmethod.__call__` transparently forwards to its wrapped
/// object. The owned target keeps the wrapper chain's recursion charge alive
/// through the target operation. Subclasses use it only while their resolved
/// __call__ is the builtin method; overrides retain ordinary Python dispatch.
pub(crate) enum StaticmethodCallTarget<'guard, 'py> {
    NotStaticmethod,
    Owned(OwnedStaticmethodCallTarget<'guard, 'py>),
    Raised,
}

struct StaticmethodResolutionDepth<'guard, 'py> {
    py: &'guard PyToken<'py>,
    entered: usize,
}

impl<'guard, 'py> StaticmethodResolutionDepth<'guard, 'py> {
    fn new(py: &'guard PyToken<'py>) -> Self {
        Self { py, entered: 0 }
    }

    fn enter(&mut self) -> bool {
        if crate::state::recursion::recursion_guard_enter(self.py) {
            self.entered += 1;
            true
        } else {
            let _ = raise_exception::<u64>(
                self.py,
                BuiltinExc::RecursionError,
                "maximum recursion depth exceeded while resolving staticmethod call target",
            );
            false
        }
    }
}

impl Drop for StaticmethodResolutionDepth<'_, '_> {
    fn drop(&mut self) {
        for _ in 0..self.entered {
            crate::state::recursion::recursion_guard_exit(self.py);
        }
    }
}

pub(crate) struct OwnedStaticmethodCallTarget<'guard, 'py> {
    py: &'guard PyToken<'py>,
    bits: u64,
    _depth: StaticmethodResolutionDepth<'guard, 'py>,
}

impl OwnedStaticmethodCallTarget<'_, '_> {
    #[inline]
    pub(crate) fn bits(&self) -> u64 {
        self.bits
    }
}

impl Drop for OwnedStaticmethodCallTarget<'_, '_> {
    fn drop(&mut self) {
        // Release the retained target while the wrapper recursion charge is
        // still active. `_depth` unwinds immediately after this drop body.
        dec_ref_bits(self.py, self.bits);
    }
}

#[inline]
pub(crate) unsafe fn is_exact_staticmethod_wrapper(py: &PyToken<'_>, ptr: *mut u8) -> bool {
    unsafe {
        if object_type_id(ptr) != TYPE_ID_STATICMETHOD {
            return false;
        }
        let class_bits = object_class_bits(ptr);
        class_bits == 0 || class_bits == builtin_classes(py).staticmethod
    }
}

unsafe fn has_builtin_staticmethod_call(py: &PyToken<'_>, ptr: *mut u8) -> Result<bool, ()> {
    unsafe {
        Ok(object_type_id(ptr) == TYPE_ID_STATICMETHOD
            && crate::builtins::types::wrappers::wrapper_uses_default_method(
                py,
                ptr,
                crate::NameId::DunderCall,
                fn_key!(molt_staticmethod_call),
            )?)
    }
}

/// Flatten a builtin-staticmethod wrapper chain without recursive Rust calls.
/// Each successor is retained before its predecessor is released, so future
/// mutable wrapper storage cannot invalidate the next edge during resolution.
pub(crate) unsafe fn resolve_staticmethod_call_target<'guard, 'py>(
    py: &'guard PyToken<'py>,
    call_bits: u64,
) -> StaticmethodCallTarget<'guard, 'py> {
    unsafe {
        let Some(call_ptr) = obj_from_bits(call_bits).as_ptr() else {
            return StaticmethodCallTarget::NotStaticmethod;
        };
        match has_builtin_staticmethod_call(py, call_ptr) {
            Ok(true) => {}
            Ok(false) => return StaticmethodCallTarget::NotStaticmethod,
            Err(()) => return StaticmethodCallTarget::Raised,
        }

        let mut depth = StaticmethodResolutionDepth::new(py);
        let mut current_bits = call_bits;
        let mut current_owned = None;
        loop {
            let Some(current_ptr) = obj_from_bits(current_bits).as_ptr() else {
                return StaticmethodCallTarget::Owned(OwnedStaticmethodCallTarget {
                    py,
                    bits: current_owned.expect("staticmethod target must be retained"),
                    _depth: depth,
                });
            };
            match has_builtin_staticmethod_call(py, current_ptr) {
                Ok(true) => {}
                Ok(false) => {
                    return StaticmethodCallTarget::Owned(OwnedStaticmethodCallTarget {
                        py,
                        bits: current_owned.expect("staticmethod target must be retained"),
                        _depth: depth,
                    });
                }
                Err(()) => {
                    if let Some(bits) = current_owned {
                        dec_ref_bits(py, bits);
                    }
                    return StaticmethodCallTarget::Raised;
                }
            }
            if !depth.enter() {
                if let Some(bits) = current_owned {
                    dec_ref_bits(py, bits);
                }
                return StaticmethodCallTarget::Raised;
            }

            let next_bits = staticmethod_func_bits(current_ptr);
            if crate::builtins::methods::is_missing_bits(py, next_bits) {
                if let Some(bits) = current_owned {
                    dec_ref_bits(py, bits);
                }
                let _ = raise_exception::<u64>(
                    py,
                    BuiltinExc::RuntimeError,
                    "uninitialized staticmethod object",
                );
                return StaticmethodCallTarget::Raised;
            }
            inc_ref_bits(py, next_bits);
            if let Some(previous_bits) = current_owned.replace(next_bits) {
                dec_ref_bits(py, previous_bits);
            }
            current_bits = next_bits;
        }
    }
}

unsafe fn call_class_ptr(py: &PyToken<'_>, obj_ptr: *mut u8) -> Option<*mut u8> {
    let class_bits = crate::type_of_bits(py, MoltObject::from_ptr(obj_ptr).bits());
    let class_ptr = obj_from_bits(class_bits).as_ptr()?;
    (unsafe { object_type_id(class_ptr) } == TYPE_ID_TYPE).then_some(class_ptr)
}

pub(crate) unsafe fn lookup_call_attr(_py: &PyToken<'_>, obj_ptr: *mut u8) -> AttributeLookup {
    unsafe {
        let Some(class_ptr) = call_class_ptr(_py, obj_ptr) else {
            return AttributeLookup::Missing;
        };
        let class_bits = MoltObject::from_ptr(class_ptr).bits();
        let obj_bits = MoltObject::from_ptr(obj_ptr).bits();
        // Raw special-method lookup returns a borrowed descriptor. Keep both
        // arguments alive through descriptor binding because `__get__` may run
        // arbitrary user code and drop their original owners.
        inc_ref_bits(_py, class_bits);
        inc_ref_bits(_py, obj_bits);
        let call_name_bits = crate::NameId::DunderCall.bits(_py);
        let result = match class_attr_lookup_raw_mro(_py, class_ptr, call_name_bits) {
            Ok(Some(raw_bits)) => {
                let policy = DescriptorCallPolicy::of_slot(crate::NameId::DunderCall);
                match bind_slot_method(_py, raw_bits, class_bits, obj_bits, policy) {
                    Ok(Some(bits)) => AttributeLookup::Found(bits),
                    Ok(None) => AttributeLookup::Missing,
                    Err(()) => AttributeLookup::Error,
                }
            }
            Ok(None) => AttributeLookup::Missing,
            Err(()) => AttributeLookup::Error,
        };
        dec_ref_bits(_py, obj_bits);
        dec_ref_bits(_py, class_bits);
        result
    }
}

pub(crate) unsafe fn require_call_attr(
    _py: &PyToken<'_>,
    obj_ptr: *mut u8,
    obj: MoltObject,
) -> Result<u64, u64> {
    unsafe {
        match lookup_call_attr(_py, obj_ptr) {
            AttributeLookup::Found(bits) => Ok(bits),
            AttributeLookup::Missing => Err(raise_not_callable(_py, obj)),
            AttributeLookup::Error => Err(MoltObject::none().bits()),
        }
    }
}

pub(crate) unsafe fn has_type_call_attr(_py: &PyToken<'_>, obj_ptr: *mut u8) -> bool {
    unsafe {
        let Some(class_ptr) = call_class_ptr(_py, obj_ptr) else {
            return false;
        };
        // A nonraising inquiry preserves both error channels. Managed classes
        // currently derive presence from their declaration namespace; dispatch
        // separately owns fallible descriptor binding.
        molt_cpython_abi::api::errors::with_preserved_error(|| {
            let call_name_bits = crate::NameId::DunderCall.bits(_py);
            matches!(
                class_attr_lookup_raw_mro(_py, class_ptr, call_name_bits),
                Ok(Some(_))
            )
        })
    }
}
