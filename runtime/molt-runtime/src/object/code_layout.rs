//! Code-object local/cell/free slot projection, shared by frame consumers.
//!
//! Public code metadata determines logical slots, not a binding's physical
//! storage at a particular instruction. PEP 709 can temporarily replace a
//! plain local with an isolated cell at the same index.

use std::collections::HashMap;

use super::layout::{
    code_argcount, code_cellvars_bits, code_freevars_bits, code_kwonlyargcount, code_vararg_bits,
    code_varkw_bits, code_varnames_bits,
};
use crate::{PyToken, TYPE_ID_CODE, TYPE_ID_STRING, TYPE_ID_TUPLE, obj_from_bits, object_type_id};

/// The runtime's canonical atom for an admitted code name.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct CodeNameId(usize);

#[derive(Clone, Copy, Debug)]
pub(crate) enum CodeNameAdmissionError {
    NotString,
    Allocation,
}

#[derive(Clone, Copy)]
pub(crate) struct CodeName {
    pub(crate) bits: u64,
    pub(crate) id: CodeNameId,
}

impl CodeName {
    pub(crate) fn admit(py: &PyToken<'_>, bits: u64) -> Result<Self, CodeNameAdmissionError> {
        Ok(Self {
            bits,
            id: CodeNameId::admit(py, bits)?,
        })
    }
}

impl CodeNameId {
    fn string(bits: u64) -> Option<*mut u8> {
        obj_from_bits(bits)
            .as_ptr()
            .filter(|ptr| unsafe { object_type_id(*ptr) } == TYPE_ID_STRING)
    }

    unsafe fn bytes<'a>(ptr: *mut u8) -> &'a [u8] {
        unsafe { std::slice::from_raw_parts(super::string_bytes(ptr), super::string_len(ptr)) }
    }

    fn canonical(ptr: *mut u8) -> Option<Self> {
        const ATOM: u32 = super::HEADER_FLAG_INTERNED | super::HEADER_FLAG_IMMORTAL;
        unsafe {
            let flags = (*super::header_from_obj_ptr(ptr)).load_synchronized_flags();
            (flags & ATOM == ATOM).then_some(Self(ptr.addr()))
        }
    }

    pub(crate) fn lookup(py: &PyToken<'_>, bits: u64) -> Option<Self> {
        let ptr = Self::string(bits)?;
        Self::canonical(ptr).or_else(|| {
            super::builders::existing_interned_string(py, unsafe { Self::bytes(ptr) }).map(Self)
        })
    }

    pub(crate) fn builtin(bits: u64) -> Option<crate::NameId> {
        crate::NameId::from_bytes(unsafe { Self::bytes(Self::string(bits)?) })
    }

    fn admit(py: &PyToken<'_>, bits: u64) -> Result<Self, CodeNameAdmissionError> {
        let ptr = Self::string(bits).ok_or(CodeNameAdmissionError::NotString)?;
        if let Some(id) = Self::canonical(ptr) {
            return Ok(id);
        }
        let atom = super::builders::alloc_interned_string(py, unsafe { Self::bytes(ptr) });
        if atom.is_null() {
            return Err(CodeNameAdmissionError::Allocation);
        }
        Ok(Self(atom.addr()))
    }
}

/// Establish the atom for each borrowed lexical edge before publishing its
/// tuple. Later frame inspection and cleanup use lookup only.
pub(crate) fn admit_code_names(py: &PyToken<'_>, tuple: u64) -> Result<(), ()> {
    let admitted = with_name_tuple(tuple, |names| {
        names
            .iter()
            .try_for_each(|&name| CodeNameId::admit(py, name).map(|_| ()))
    });
    match admitted {
        Ok(Ok(())) => Ok(()),
        Ok(Err(CodeNameAdmissionError::Allocation)) => {
            if !crate::exception_pending(py) {
                crate::record_memory_error_without_allocation(py);
            }
            Err(())
        }
        _ => {
            crate::raise_exception::<()>(
                py,
                crate::BuiltinExc::TypeError,
                "code slots require a tuple of names",
            );
            Err(())
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CodeSlotRole {
    Local,
    Cell,
    LocalCell,
    Free,
}

/// Name edges borrow from the code object. Its owner must outlive this view.
pub(crate) struct CodeSlots {
    pub(crate) names: Vec<u64>,
}

fn with_name_tuple<R>(bits: u64, visit: impl FnOnce(&[u64]) -> R) -> Result<R, &'static str> {
    // Unpublished synthetic code objects may not have lexical tables yet.
    if bits == 0 || obj_from_bits(bits).is_none() {
        return Ok(visit(&[]));
    }
    obj_from_bits(bits)
        .as_ptr()
        .filter(|ptr| unsafe { object_type_id(*ptr) } == TYPE_ID_TUPLE)
        .and_then(|ptr| unsafe { super::seq_access::with_immutable_tuple_slice(ptr, visit) })
        .ok_or("code slot names are not a tuple")
}

fn str_items(bits: u64) -> Result<Vec<u64>, &'static str> {
    with_name_tuple(bits, |items| {
        if items.iter().any(|&bits| {
            obj_from_bits(bits)
                .as_ptr()
                .is_none_or(|ptr| unsafe { object_type_id(ptr) } != TYPE_ID_STRING)
        }) {
            return Err("code slot names are not all str");
        }
        Ok(items.to_vec())
    })?
}

/// The first slot of a name in an admitted frame layout. The immutable
/// `co_varnames` tuple already has the indices of the locals it names.
/// Cell-only and free-variable slots use the full localsplus projection.
/// # Safety
/// Hold the GIL and keep `code_ptr` live. Its lexical layout must already
/// have passed `code_slots` admission for the frame that owns it.
pub(crate) unsafe fn admitted_code_slot_for_name(
    py: &PyToken<'_>,
    code_ptr: *mut u8,
    name: CodeNameId,
) -> Option<usize> {
    unsafe {
        crate::gil_assert();
        let matches = |bits| CodeNameId::lookup(py, bits) == Some(name);
        let local = with_name_tuple(code_varnames_bits(code_ptr), |names| {
            names.iter().copied().position(matches)
        })
        .ok()?;
        local.or_else(|| {
            code_slots(py, code_ptr)
                .ok()?
                .names
                .into_iter()
                .position(matches)
        })
    }
}

/// Derive CPython's localsplus indices without comparing every name pair.
///
/// Local/cell overlaps always merge in place, including non-parameter locals
/// introduced by inlined comprehensions. Cell-only slots and then free slots
/// follow the locals. This does not infer physical cell storage from spelling.
///
/// # Safety
/// `code_ptr` must be a live runtime object, kept alive throughout this call
/// and while the returned borrowed name edges are used. Hold the GIL.
pub(crate) unsafe fn code_slots(
    py: &PyToken<'_>,
    code_ptr: *mut u8,
) -> Result<CodeSlots, &'static str> {
    unsafe { project_code_slots(py, code_ptr, |_, _| {}) }
}

/// Record the lexical role of each logical slot for the public C inspection
/// view. This uses the frame layout's own overlap and ordering rules.
pub(crate) unsafe fn project_code_slots(
    py: &PyToken<'_>,
    code_ptr: *mut u8,
    mut role: impl FnMut(usize, CodeSlotRole),
) -> Result<CodeSlots, &'static str> {
    unsafe {
        crate::gil_assert();
        if object_type_id(code_ptr) != TYPE_ID_CODE {
            return Err("frame binding layout requires a code object");
        }
        let varnames = str_items(code_varnames_bits(code_ptr))?;
        let cellvars = str_items(code_cellvars_bits(code_ptr))?;
        let freevars = str_items(code_freevars_bits(code_ptr))?;
        let declared = |bits: u64| usize::from(bits != 0 && !obj_from_bits(bits).is_none());
        usize::try_from(code_argcount(code_ptr))
            .ok()
            .zip(usize::try_from(code_kwonlyargcount(code_ptr)).ok())
            .and_then(|(positional, keyword)| positional.checked_add(keyword))
            .and_then(|count| count.checked_add(declared(code_vararg_bits(code_ptr))))
            .and_then(|count| count.checked_add(declared(code_varkw_bits(code_ptr))))
            .filter(|&count| count <= varnames.len())
            .ok_or("code parameters exceed co_varnames")?;

        for index in 0..varnames.len() {
            role(index, CodeSlotRole::Local);
        }
        let mut names = varnames;
        names.reserve(cellvars.len() + freevars.len());
        if !cellvars.is_empty() {
            let mut local_names = HashMap::with_capacity(names.len());
            for (index, &name) in names.iter().enumerate() {
                // Preserve repeated locals. As in the CPython constructor,
                // an overlapping cell belongs to the first matching local.
                local_names
                    .entry(CodeNameId::lookup(py, name).ok_or("local name was not admitted")?)
                    .or_insert(index);
            }
            for name in cellvars {
                let id = CodeNameId::lookup(py, name).ok_or("cell name was not admitted")?;
                if let Some(&index) = local_names.get(&id) {
                    role(index, CodeSlotRole::LocalCell);
                } else {
                    role(names.len(), CodeSlotRole::Cell);
                    names.push(name);
                }
            }
        }
        for index in names.len()..names.len() + freevars.len() {
            role(index, CodeSlotRole::Free);
        }
        names.extend(freevars);
        Ok(CodeSlots { names })
    }
}

/// The position of the free variable `name` among the code's free variables,
/// with their count: its localsplus slot is that far into the trailing free
/// slots ([`code_slots`]).
///
/// # Safety
/// As [`code_slots`].
pub(crate) unsafe fn code_free_variable(
    code_ptr: *mut u8,
    name: crate::NameId,
) -> Result<Option<(usize, usize)>, &'static str> {
    unsafe {
        crate::gil_assert();
        if object_type_id(code_ptr) != TYPE_ID_CODE {
            return Err("frame binding layout requires a code object");
        }
        let freevars = str_items(code_freevars_bits(code_ptr))?;
        let position = freevars
            .iter()
            .position(|&bits| CodeNameId::builtin(bits) == Some(name));
        Ok(position.map(|position| (position, freevars.len())))
    }
}

#[cfg(test)]
mod tests;
