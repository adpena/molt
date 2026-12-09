//! Read frame locations from the owning Python code object's linetable.

pub(crate) use molt_codegen_abi::code_location::{CodeLocation, LocationRows};

use crate::{TYPE_ID_BYTES, code_firstlineno, code_linetable_bits, obj_from_bits, object_type_id};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LocationId(u64);

impl LocationId {
    pub(crate) const ABSENT: Self = Self(molt_codegen_abi::FRAME_LOCATION_ABSENT);

    pub(crate) fn from_word(word: u64) -> Self {
        Self(word)
    }

    pub(crate) const fn word(self) -> u64 {
        self.0
    }

    pub(crate) fn lasti(self) -> Option<i64> {
        if self == Self::ABSENT {
            Some(-1)
        } else {
            i64::try_from(self.0).ok()?.checked_mul(2)
        }
    }
}

/// Borrow immutable code metadata; no Python callbacks occur while decoding it.
pub(crate) unsafe fn code_location(code: *mut u8, id: LocationId) -> Option<CodeLocation> {
    if id == LocationId::ABSENT {
        return None;
    }
    unsafe {
        let table = obj_from_bits(code_linetable_bits(code)).as_ptr()?;
        if object_type_id(table) != TYPE_ID_BYTES {
            return None;
        }
        let bytes = std::slice::from_raw_parts(crate::bytes_data(table), crate::bytes_len(table));
        LocationRows::new(bytes, code_firstlineno(code))
            .nth(usize::try_from(id.word()).ok()?)?
            .ok()
    }
}
