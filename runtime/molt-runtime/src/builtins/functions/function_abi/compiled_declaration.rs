//! Materialize a source callable's static facts only when its code slot is empty.

use super::{
    FunctionMetadata, function_metadata_target, function_set_globals_from_module_name,
    initialize_function_metadata, set_function_declaration_attributes,
};
use crate::object::backing::{tracked_vec_box_from_raw, tracked_vec_box_with_capacity};
use crate::object::layout::{
    CodeExecutionKind, code_declaration_is_published, code_doc_bits, code_name_bits,
    code_qualname_bits, function_code_bits, prepare_function_code_bits,
};
use crate::object::seq_access::{
    PinnedSequenceItem, PinnedSequenceSnapshot, with_immutable_tuple_slice,
};
use crate::{
    BuiltinExc, MoltObject, PyToken, TYPE_ID_BYTES, TYPE_ID_CODE, alloc_code_obj, alloc_string,
    alloc_tuple, bytes_data, bytes_len, exception_pending, obj_from_bits, object_type_id,
    raise_exception, record_memory_error_without_allocation, runtime_state,
};

#[derive(Clone, Copy)]
struct DeclarationBytes<'a>(&'a [u8]);

impl<'a> DeclarationBytes<'a> {
    fn word(&mut self) -> Option<u32> {
        let (value, rest) = self.0.split_first_chunk::<4>()?;
        self.0 = rest;
        Some(u32::from_le_bytes(*value))
    }

    fn byte(&mut self) -> Option<u8> {
        let (value, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(*value)
    }

    fn string(&mut self) -> Option<Option<&'a [u8]>> {
        let len = self.word()?;
        if len == u32::MAX {
            return Some(None);
        }
        let (value, rest) = self.0.split_at_checked(len as usize)?;
        if !crate::builtins::strings::is_wtf8(value) {
            return None;
        }
        self.0 = rest;
        Some(Some(value))
    }

    fn names(&mut self) -> Option<Names<'a>> {
        let len = self.word()? as usize;
        let start = *self;
        for _ in 0..len {
            self.string()??;
        }
        Some(Names { len, start })
    }
}

struct Names<'a> {
    len: usize,
    start: DeclarationBytes<'a>,
}

type Owned<'a, 'py> = PinnedSequenceItem<'a, 'py>;

fn own_ptr<'a, 'py>(py: &'a PyToken<'py>, ptr: *mut u8) -> Option<Owned<'a, 'py>> {
    (!ptr.is_null())
        .then(|| unsafe { Owned::from_owned_bits(py, MoltObject::from_ptr(ptr).bits()) })
}

impl Names<'_> {
    fn allocate<'a, 'py>(&self, py: &'a PyToken<'py>) -> Option<Owned<'a, 'py>> {
        if self.len == 0 {
            return own_ptr(py, alloc_tuple(py, &[]));
        }
        let Some(words) = tracked_vec_box_with_capacity::<u64>(self.len) else {
            record_memory_error_without_allocation(py);
            return None;
        };
        let mut words = unsafe { tracked_vec_box_from_raw(words) };
        let mut reader = self.start;
        let initialized = (|| {
            for _ in 0..self.len {
                let text = reader
                    .string()
                    .flatten()
                    .expect("admitted declaration names");
                words.push(own_ptr(py, alloc_string(py, text))?.into_bits());
            }
            Some(())
        })();
        let words = PinnedSequenceSnapshot::from_owned_values(py, words);
        initialized?;
        own_ptr(py, alloc_tuple(py, &words))
    }
}

struct Declaration<'a> {
    first_line: u32,
    posonly: u32,
    positional: usize,
    keyword_only: usize,
    execution: CodeExecutionKind,
    vararg: bool,
    varkw: bool,
    name: &'a [u8],
    qualname: &'a [u8],
    filename: &'a [u8],
    doc: Option<&'a [u8]>,
    varnames: Names<'a>,
    code_names: Names<'a>,
    freevars: Names<'a>,
    cellvars: Names<'a>,
}

impl<'a> Declaration<'a> {
    fn read(bytes: &'a [u8]) -> Option<Self> {
        let mut input = DeclarationBytes(bytes);
        let first_line = input.word()?;
        let posonly = input.word()?;
        let positional = input.word()? as usize;
        let keyword_only = input.word()? as usize;
        let execution = match input.byte()? {
            0 => CodeExecutionKind::Direct,
            1 => CodeExecutionKind::Generator,
            2 => CodeExecutionKind::Coroutine,
            3 => CodeExecutionKind::AsyncGenerator,
            _ => return None,
        };
        let flags = input.byte()?;
        let vararg = flags & 1 != 0;
        let varkw = flags & 2 != 0;
        let name = input.string()??;
        let qualname = input.string()??;
        let filename = input.string()??;
        let doc = input.string()?;
        let varnames = input.names()?;
        let code_names = input.names()?;
        let freevars = input.names()?;
        let cellvars = input.names()?;
        let parameters = positional
            .checked_add(keyword_only)?
            .checked_add(usize::from(vararg) + usize::from(varkw))?;
        if !input.0.is_empty()
            || flags > 3
            || posonly as usize > positional
            || parameters > varnames.len
        {
            return None;
        }
        Some(Self {
            first_line,
            posonly,
            positional,
            keyword_only,
            execution,
            vararg,
            varkw,
            name,
            qualname,
            filename,
            doc,
            varnames,
            code_names,
            freevars,
            cellvars,
        })
    }

    fn create<'a1, 'py>(
        &self,
        py: &'a1 PyToken<'py>,
        function: *mut u8,
        module: u64,
        defaults: u64,
        keyword_defaults: u64,
        locations: u64,
    ) -> Option<Owned<'a1, 'py>> {
        let none = MoltObject::none().bits();
        let name = own_ptr(py, alloc_string(py, self.name))?;
        let qualname = own_ptr(py, alloc_string(py, self.qualname))?;
        let filename = own_ptr(py, alloc_string(py, self.filename))?;
        let doc = match self.doc {
            Some(text) => Some(own_ptr(py, alloc_string(py, text))?),
            None => None,
        };
        let varnames = self.varnames.allocate(py)?;
        let code_names = self.code_names.allocate(py)?;
        let freevars = self.freevars.allocate(py)?;
        let cellvars = self.cellvars.allocate(py)?;
        let varnames_ptr = obj_from_bits(varnames.bits())
            .as_ptr()
            .expect("owned tuple");
        let (positional, kwonly, vararg, varkw) = unsafe {
            with_immutable_tuple_slice(varnames_ptr, |names| {
                let posonly_end = self.positional;
                let keyword_end = posonly_end + self.keyword_only;
                Some((
                    own_ptr(py, alloc_tuple(py, &names[..posonly_end]))?,
                    own_ptr(py, alloc_tuple(py, &names[posonly_end..keyword_end]))?,
                    if self.vararg {
                        names[keyword_end]
                    } else {
                        none
                    },
                    if self.varkw {
                        names[keyword_end + usize::from(self.vararg)]
                    } else {
                        none
                    },
                ))
            })
        }
        .expect("allocated exact tuple")?;
        let code = own_ptr(
            py,
            alloc_code_obj(
                py,
                filename.bits(),
                name.bits(),
                i64::from(self.first_line),
                locations,
                varnames.bits(),
                code_names.bits(),
                self.positional as u64,
                u64::from(self.posonly),
                self.keyword_only as u64,
            ),
        )?;
        initialize_function_metadata(
            py,
            function,
            FunctionMetadata {
                name_bits: name.bits(),
                qualname_bits: qualname.bits(),
                module_bits: module,
                arg_names_bits: positional.bits(),
                posonly_bits: MoltObject::from_int(i64::from(self.posonly)).bits(),
                kwonly_bits: kwonly.bits(),
                vararg_bits: vararg,
                varkw_bits: varkw,
                defaults_bits: defaults,
                kwdefaults_bits: keyword_defaults,
                doc_bits: doc.as_ref().map_or(none, Owned::bits),
                lexical: Some((freevars.bits(), cellvars.bits(), self.execution)),
            },
            code.bits(),
            none,
        );
        (!exception_pending(py)).then_some(code)
    }
}

fn reuse(
    py: &PyToken<'_>,
    function: *mut u8,
    code: u64,
    module: u64,
    defaults: u64,
    keyword_defaults: u64,
) -> bool {
    let Some(ptr) = obj_from_bits(code).as_ptr().filter(|&ptr| unsafe {
        object_type_id(ptr) == TYPE_ID_CODE && code_declaration_is_published(ptr)
    }) else {
        raise_exception::<u64>(
            py,
            BuiltinExc::SystemError,
            "unpublished compiled declaration",
        );
        return false;
    };
    unsafe {
        if prepare_function_code_bits(py, function, code, None, None).is_err()
            || !set_function_declaration_attributes(
                py,
                function,
                code_name_bits(ptr),
                code_qualname_bits(ptr),
                module,
                defaults,
                keyword_defaults,
                code_doc_bits(ptr),
            )
            || function_set_globals_from_module_name(py, function, module).is_err()
        {
            return false;
        }
        let Ok(prepared) = prepare_function_code_bits(py, function, code, None, None) else {
            return false;
        };
        // The compiler creates the function immediately before this initializer.
        // No observer has obtained it, so attaching a cached immutable code
        // affects neither another function's cache nor this function's epoch.
        prepared.publish(py, function).release(py);
    }
    !exception_pending(py)
}

#[allow(clippy::too_many_arguments, reason = "compiler/runtime call ABI")]
pub(super) fn initialize(
    py: &PyToken<'_>,
    code_id: u64,
    function: u64,
    module: u64,
    defaults: u64,
    keyword_defaults: u64,
    declaration: u64,
    locations: u64,
) -> u64 {
    let none = MoltObject::none().bits();
    let Some(function) = function_metadata_target(py, function) else {
        return none;
    };
    if unsafe { function_code_bits(function) } != 0 {
        return raise_exception::<u64>(
            py,
            BuiltinExc::SystemError,
            "expected fresh compiled function",
        );
    }
    let Some(slot) = runtime_state(py).code_slots.get().and_then(|slots| {
        usize::try_from(code_id)
            .ok()
            .and_then(|index| slots.get(index))
    }) else {
        return raise_exception::<u64>(
            py,
            BuiltinExc::SystemError,
            "compiled declaration has no slot",
        );
    };
    let published = slot.acquire_code(py);
    if published != 0 {
        let published = unsafe { Owned::from_owned_bits(py, published) };
        return if reuse(
            py,
            function,
            published.bits(),
            module,
            defaults,
            keyword_defaults,
        ) {
            published.into_bits()
        } else {
            none
        };
    }
    let declaration = obj_from_bits(declaration)
        .as_ptr()
        .filter(|&ptr| unsafe { object_type_id(ptr) == TYPE_ID_BYTES })
        .and_then(|ptr| {
            Declaration::read(unsafe {
                std::slice::from_raw_parts(bytes_data(ptr), bytes_len(ptr))
            })
        });
    let Some(declaration) = declaration else {
        return raise_exception::<u64>(py, BuiltinExc::SystemError, "invalid compiled declaration");
    };
    let Some(code) =
        declaration.create(py, function, module, defaults, keyword_defaults, locations)
    else {
        return none;
    };
    // Publication may release a callable-cache edge. If the finalizer entered
    // this same declaration, use the code it has already installed in the slot.
    let published = slot.acquire_code(py);
    if published != 0 {
        let published = unsafe { Owned::from_owned_bits(py, published) };
        let Ok(prepared) =
            (unsafe { prepare_function_code_bits(py, function, published.bits(), None, None) })
        else {
            return none;
        };
        unsafe { prepared.publish(py, function).release(py) };
        return published.into_bits();
    }
    code.into_bits()
}
