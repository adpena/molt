use crate::{obj_from_bits, resolve_ptr};
use molt_codegen_abi::POINTER_PAYLOAD_BITS;

pub(crate) fn resolve_task_ptr(bits: u64) -> Option<*mut u8> {
    let obj = obj_from_bits(bits);
    if let Some(ptr) = obj.as_ptr() {
        if crate::object::object_poll_fn(ptr) == 0 {
            return None;
        }
        return Some(ptr);
    }
    if !obj.is_float() {
        return None;
    }
    let high = bits >> POINTER_PAYLOAD_BITS;
    if high == 0 || high == u64::MAX >> POINTER_PAYLOAD_BITS {
        let addr = usize::try_from(bits).ok()?;
        if addr < 4096 || (addr & 0x7) != 0 {
            return None;
        }
        let ptr = resolve_ptr(bits)?;
        if crate::object::object_poll_fn(ptr) == 0 {
            return None;
        }
        return Some(ptr);
    }
    None
}
