//! Handle-resolution entrypoints that bridge NaN-boxed object handles to
//! runtime pointers. This is the ABI surface for resolve paths.

use crate::{HANDLE_RESOLVE_COUNT, object::accessors::resolve_obj_ptr, profile_hit_unchecked};

#[cfg(target_arch = "wasm32")]
#[unsafe(no_mangle)]
pub extern "C" fn molt_handle_resolve(bits: u64) -> *mut u8 {
    // GIL-exempt: decoding is read-only and does not dereference the result.
    // The caller owns the exposed allocation's lifetime and any later access.
    profile_hit_unchecked(&HANDLE_RESOLVE_COUNT);
    resolve_obj_ptr(bits).unwrap_or(std::ptr::null_mut())
}

#[cfg(not(target_arch = "wasm32"))]
#[unsafe(no_mangle)]
pub extern "C" fn molt_handle_resolve(bits: u64) -> u64 {
    // GIL-exempt: decoding is read-only and does not dereference the result.
    // The caller owns the exposed allocation's lifetime and any later access.
    profile_hit_unchecked(&HANDLE_RESOLVE_COUNT);
    resolve_obj_ptr(bits).map_or(0, |ptr| ptr as u64)
}

#[cfg(test)]
mod tests {
    use super::molt_handle_resolve;
    use crate::{
        MoltHeader, MoltObject, ObjectAuxPreselection, TYPE_ID_OBJECT,
        object::{alloc_object_zeroed_with_aux, dec_ref_ptr},
    };

    #[test]
    fn handle_resolve_is_gil_free_for_pointer_bits() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        let total_size = std::mem::size_of::<MoltHeader>() + 8;
        let (ptr, bits) = crate::with_gil_entry_nopanic!(_py, {
            let ptr = alloc_object_zeroed_with_aux(
                _py,
                total_size,
                TYPE_ID_OBJECT,
                ObjectAuxPreselection::Default,
            );
            assert!(!ptr.is_null());
            let bits = MoltObject::from_ptr(ptr).bits();
            (ptr, bits)
        });
        #[cfg(not(target_arch = "wasm32"))]
        assert!(
            !crate::concurrency::gil::gil_held(),
            "resolve caller must be detached from the GIL"
        );
        #[cfg(target_arch = "wasm32")]
        {
            let resolved = molt_handle_resolve(bits);
            assert_eq!(resolved, ptr);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let resolved = molt_handle_resolve(bits);
            assert_eq!(resolved, ptr as u64);
        }
        crate::with_gil_entry_nopanic!(_py, {
            unsafe { dec_ref_ptr(_py, ptr) };
        });
    }
}
