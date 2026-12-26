use super::*;
use crate::RuntimeName;
use crate::object::builders::PtrDropGuard;

/// An attribute or comparison result transfers one owned reference. Keep that
/// ownership explicit across every later descriptor callback.
pub(super) struct DcValue<'guard> {
    pub(super) bits: u64,
    guard: PtrDropGuard<'guard>,
}

impl<'guard> DcValue<'guard> {
    pub(super) fn owned(py: &'guard PyToken<'guard>, bits: u64) -> Self {
        Self {
            bits,
            guard: PtrDropGuard::new(
                py,
                obj_from_bits(bits).as_ptr().unwrap_or(std::ptr::null_mut()),
            ),
        }
    }

    pub(super) fn into_bits(mut self) -> u64 {
        self.guard.release();
        self.bits
    }
}

pub(super) fn dc_result<'guard>(
    py: &'guard PyToken<'guard>,
    bits: u64,
) -> Result<DcValue<'guard>, ()> {
    let value = DcValue::owned(py, bits);
    if exception_pending(py) {
        Err(())
    } else {
        Ok(value)
    }
}

pub(super) fn dc_attr<'guard>(
    py: &'guard PyToken<'guard>,
    object: u64,
    name: crate::NameId,
) -> Result<DcValue<'guard>, ()> {
    let name = DcValue::owned(py, name.owned_bits(py).ok_or(())?);
    dc_result(
        py,
        crate::builtins::attributes::molt_get_attr_name_attached_body(py, object, name.bits),
    )
}
