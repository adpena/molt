//! Materialize a source callable's static facts only when its code slot is empty.

use super::{
    FunctionLexicalMetadata, FunctionMetadata,
    declaration_wire_generated::{Declaration, Names},
    function_metadata_target, function_set_globals_from_module_name, initialize_function_metadata,
    set_function_declaration_attributes,
};
use crate::object::backing::{tracked_vec_box_from_raw, tracked_vec_box_with_capacity};
use crate::object::layout::{
    CO_FUTURE_ANNOTATIONS, CO_HAS_DOCSTRING, CO_METHOD, CO_NESTED, CodeScopeKind,
    code_declaration_is_published, code_doc_bits, code_name_bits, code_publish_policy,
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
        let initialized = (|| {
            for text in self.iter() {
                words.push(own_ptr(py, alloc_string(py, text))?.into_bits());
            }
            Some(())
        })();
        let words = PinnedSequenceSnapshot::from_owned_values(py, words);
        initialized?;
        own_ptr(py, alloc_tuple(py, &words))
    }
}

impl Declaration<'_> {
    fn parameter_layout(&self) -> Option<(usize, usize)> {
        let positional = self.positional as usize;
        let keyword_only = self.keyword_only as usize;
        let extent = positional
            .checked_add(keyword_only)?
            .checked_add(usize::from(self.vararg) + usize::from(self.varkw))?;
        (self.posonly <= self.positional && extent <= self.varnames.len)
            .then_some((positional, keyword_only))
    }

    fn allocate_code<'a, 'py>(
        &self,
        py: &'a PyToken<'py>,
        name: u64,
        varnames: u64,
        locations: u64,
        scope: CodeScopeKind,
    ) -> Option<Owned<'a, 'py>> {
        let filename = own_ptr(py, alloc_string(py, self.filename))?;
        let names = self.code_names.allocate(py)?;
        own_ptr(
            py,
            alloc_code_obj(
                py,
                scope,
                filename.bits(),
                name,
                i64::from(self.first_line),
                locations,
                varnames,
                names.bits(),
                u64::from(self.positional),
                u64::from(self.posonly),
                u64::from(self.keyword_only),
            ),
        )
    }

    fn protocol_flags(&self) -> u64 {
        let mut flags = if self.future_annotations {
            CO_FUTURE_ANNOTATIONS
        } else {
            0
        };
        if self.method {
            flags |= CO_METHOD;
        }
        if self.has_docstring {
            flags |= CO_HAS_DOCSTRING;
        }
        if self.nested {
            flags |= CO_NESTED;
        }
        flags
    }

    fn create_namespace_code<'a, 'py>(
        &self,
        py: &'a PyToken<'py>,
        locations: u64,
    ) -> Option<Owned<'a, 'py>> {
        use crate::object::layout::code_publish_declaration_metadata;
        let name = own_ptr(py, alloc_string(py, self.name))?;
        let qualname = own_ptr(py, alloc_string(py, self.qualname))?;
        let varnames = self.varnames.allocate(py)?;
        let scope = match (self.module_scope, self.type_parameters) {
            (true, _) => CodeScopeKind::Module,
            (false, true) => CodeScopeKind::TypeParameters,
            (false, false) => CodeScopeKind::ClassBody,
        };
        let code = self.allocate_code(py, name.bits(), varnames.bits(), locations, scope)?;
        let ptr = obj_from_bits(code.bits()).as_ptr().expect("owned code");
        if self.freevars.len != 0 || self.cellvars.len != 0 {
            let freevars = self.freevars.allocate(py)?;
            let cellvars = self.cellvars.allocate(py)?;
            if !unsafe {
                crate::code_publish_lexical_metadata(py, ptr, freevars.bits(), cellvars.bits())
            } {
                return None;
            }
        }
        unsafe {
            code_publish_declaration_metadata(py, ptr, qualname.bits(), MoltObject::none().bits())
                .ok()?;
            code_publish_policy(ptr, self.execution, self.protocol_flags())
                .expect("fresh namespace code");
        }
        Some(code)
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
        let Some((positional, keyword_only)) = self.parameter_layout() else {
            raise_exception::<u64>(
                py,
                BuiltinExc::SystemError,
                "invalid compiled declaration parameter layout",
            );
            return None;
        };
        let name = own_ptr(py, alloc_string(py, self.name))?;
        let qualname = own_ptr(py, alloc_string(py, self.qualname))?;
        let doc = match self.doc {
            Some(text) => Some(own_ptr(py, alloc_string(py, text))?),
            None => None,
        };
        let varnames = self.varnames.allocate(py)?;
        let freevars = self.freevars.allocate(py)?;
        let cellvars = self.cellvars.allocate(py)?;
        let varnames_ptr = obj_from_bits(varnames.bits())
            .as_ptr()
            .expect("owned tuple");
        let (positional, kwonly, vararg, varkw) = unsafe {
            with_immutable_tuple_slice(varnames_ptr, |names| {
                let posonly_end = positional;
                let keyword_end = posonly_end + keyword_only;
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
        let code = self.allocate_code(
            py,
            name.bits(),
            varnames.bits(),
            locations,
            // The body of a text is a function that runs module code.
            if self.module_scope {
                CodeScopeKind::Module
            } else {
                CodeScopeKind::Function
            },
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
                lexical: Some(FunctionLexicalMetadata {
                    freevars: freevars.bits(),
                    cellvars: cellvars.bits(),
                    kind: self.execution,
                    protocol_flags: Some(self.protocol_flags()),
                }),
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

fn reconcile_reentrant_publication<'a, 'py>(
    py: &'a PyToken<'py>,
    slot: &crate::builtins::frames::CompiledCodeSlot,
    function: *mut u8,
    code: Owned<'a, 'py>,
) -> Option<Owned<'a, 'py>> {
    // Metadata installation can release a callable-cache edge. If its
    // finalizer reentered the same declaration, that evaluation may have
    // already published its code. Take an owned edge before touching either
    // function and keep the namespace and defaults of this evaluation.
    let published = slot.acquire_code(py);
    if published == 0 {
        return Some(code);
    }
    let published = unsafe { Owned::from_owned_bits(py, published) };
    let prepared =
        unsafe { prepare_function_code_bits(py, function, published.bits(), None, None) }.ok()?;
    unsafe { prepared.publish(py, function).release(py) };
    (!exception_pending(py)).then_some(published)
}

fn compiled_slot(
    py: &PyToken<'_>,
    id: u64,
) -> Option<&'static crate::builtins::frames::CompiledCodeSlot> {
    let slot = runtime_state(py)
        .code_slots
        .get()
        .and_then(|slots| slots.get(usize::try_from(id).ok()?));
    if slot.is_none() {
        raise_exception::<()>(
            py,
            BuiltinExc::SystemError,
            "compiled declaration has no slot",
        );
    }
    slot
}

fn with_declaration(py: &PyToken<'_>, bits: u64, run: impl FnOnce(Declaration<'_>) -> u64) -> u64 {
    let declaration = obj_from_bits(bits)
        .as_ptr()
        .filter(|&ptr| unsafe { object_type_id(ptr) == TYPE_ID_BYTES })
        .and_then(|ptr| {
            Declaration::read(unsafe {
                std::slice::from_raw_parts(bytes_data(ptr), bytes_len(ptr))
            })
        });
    match declaration {
        Some(declaration) => run(declaration),
        None => raise_exception::<u64>(py, BuiltinExc::SystemError, "invalid compiled declaration"),
    }
}

pub(super) fn namespace_code(
    py: &PyToken<'_>,
    code_id: u64,
    declaration: u64,
    locations: u64,
) -> u64 {
    let none = MoltObject::none().bits();
    let Some(slot) = compiled_slot(py, code_id) else {
        return none;
    };
    let published = slot.acquire_code(py);
    if published != 0 {
        let published = unsafe { Owned::from_owned_bits(py, published) };
        let ptr = obj_from_bits(published.bits())
            .as_ptr()
            .expect("published namespace code");
        if unsafe { crate::object::layout::code_scope_kind(ptr) }.is_inline() {
            return published.into_bits();
        }
    }
    with_declaration(py, declaration, |declaration| {
        if declaration.module_scope {
            // Reentering a module after import failure starts a fresh activation
            // and publishes its code in the ordinary module initializer slot.
            return declaration
                .create_namespace_code(py, locations)
                .map_or(none, Owned::into_bits);
        }
        let Some(code) = declaration.create_namespace_code(py, locations) else {
            return none;
        };
        // Allocating the metadata can run a finalizer which evaluates this
        // declaration recursively. Keep whichever code was first published.
        let published = slot.acquire_code(py);
        if published == 0 {
            code.into_bits()
        } else {
            published
        }
    })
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
    let Some(slot) = compiled_slot(py, code_id) else {
        return none;
    };
    // A code slot can be reused under a different globals mapping, and
    // Python can rebind __name__ between executions of the same definition.
    let globals = crate::builtins::frames::frame_stack_active_globals_bits();
    let live_name;
    let module = if globals == 0 {
        module
    } else {
        let Ok(name) = crate::builtins::frames::globals_module_name(py, globals) else {
            return none;
        };
        // SAFETY: globals_module_name transfers one reference.
        live_name = unsafe { Owned::from_owned_bits(py, name) };
        live_name.bits()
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
    with_declaration(py, declaration, |declaration| {
        let Some(code) =
            declaration.create(py, function, module, defaults, keyword_defaults, locations)
        else {
            return none;
        };
        reconcile_reentrant_publication(py, slot, function, code).map_or(none, Owned::into_bits)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::layout::CodeExecutionKind;

    fn fixture() -> Vec<u8> {
        let hex = include_str!("../../../../../../tests/fixtures/compiled_declaration_wire.hex");
        let (bytes, remainder) = hex.trim().as_bytes().as_chunks::<2>();
        assert!(remainder.is_empty());
        bytes
            .iter()
            .map(|byte| u8::from_str_radix(std::str::from_utf8(byte).unwrap(), 16).unwrap())
            .collect()
    }

    #[test]
    fn code_policy_flags_share_the_existing_compiled_declaration_word() {
        let mut data = fixture();
        // First line and the three parameter counts, then execution kind.
        data[17] |= 0b0011_1100;
        let declaration = Declaration::read(&data).expect("known code-policy flags");
        assert!(declaration.future_annotations);
        assert!(declaration.module_scope);
        assert!(declaration.method);
        assert!(declaration.has_docstring);
        assert!(!declaration.type_parameters && !declaration.nested);
        data[17] |= 0b1100_0000;
        let declaration = Declaration::read(&data).expect("every bit has a meaning");
        assert!(declaration.type_parameters && declaration.nested);
    }

    #[test]
    fn compiled_declaration_wire_decodes_golden_vector_and_refuses_truncation() {
        let bytes = fixture();
        let declaration = Declaration::read(&bytes).expect("golden declaration");
        assert_eq!(declaration.first_line, 17);
        assert_eq!(declaration.posonly, 1);
        assert_eq!(declaration.parameter_layout(), Some((2, 1)));
        assert_eq!(declaration.execution, CodeExecutionKind::Generator);
        assert!(declaration.vararg && declaration.varkw);
        assert_eq!(declaration.name, "λ".as_bytes());
        assert_eq!(declaration.qualname, "outer.<locals>.λ".as_bytes());
        assert_eq!(declaration.filename, b"x.py");
        assert_eq!(declaration.doc, None);
        assert_eq!(
            declaration.varnames.iter().collect::<Vec<_>>(),
            [b"a".as_slice(), b"b", b"k", b"args", b"kwargs", b"local"]
        );
        assert_eq!(
            declaration.code_names.iter().next(),
            Some(b"attribute".as_slice())
        );
        assert_eq!(declaration.freevars.iter().next(), Some(b"free".as_slice()));
        assert_eq!(declaration.cellvars.iter().next(), Some(b"cell".as_slice()));
        for len in 0..bytes.len() {
            assert!(
                Declaration::read(&bytes[..len]).is_none(),
                "prefix of {len} bytes"
            );
        }
        let mut trailing = bytes;
        trailing.push(0);
        assert!(Declaration::read(&trailing).is_none());
    }

    #[test]
    fn compiled_declaration_wire_refuses_mutated_field_kinds() {
        let bytes = fixture();
        for (index, value) in [
            (16, 4),    // unknown execution kind
            (18, 255),  // invalid required string length
            (22, 255),  // invalid WTF-8
            (24, 255),  // invalid qualified name length
            (45, 255),  // invalid filename length
            (53, 254),  // invalid optional string length
            (57, 255),  // invalid variable-name count
            (103, 255), // invalid code-name count
            (120, 255), // invalid free-variable count
            (132, 255), // invalid cell-variable count
        ] {
            let mut altered = bytes.clone();
            altered[index] = value;
            assert!(Declaration::read(&altered).is_none(), "byte {index}");
        }
        for index in [4, 8, 12] {
            let mut altered = bytes.clone();
            altered[index] = 255;
            let declaration = Declaration::read(&altered).unwrap();
            assert_eq!(declaration.parameter_layout(), None);
        }
        let mut surrogate = bytes;
        surrogate.splice(53..57, [3, 0, 0, 0, 0xed, 0xa0, 0x80]);
        assert_eq!(
            Declaration::read(&surrogate).unwrap().doc,
            Some(&[0xed, 0xa0, 0x80][..])
        );
    }

    #[test]
    fn compiled_declaration_keeps_code_published_during_outer_initialization() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let bytes = fixture();
            let declaration = Declaration::read(&bytes).unwrap();
            let none = MoltObject::none().bits();
            let arity = MoltObject::from_int(5).bits();
            let fresh = |default| {
                let function = super::super::molt_function_new_unreachable_attached_body(py, arity);
                let owner = unsafe { Owned::from_owned_bits(py, function) };
                let pointer = obj_from_bits(function).as_ptr().unwrap();
                let code = declaration
                    .create(py, pointer, none, default, none, none)
                    .unwrap();
                (owner, pointer, code)
            };
            let defaults = |value| {
                own_ptr(py, alloc_tuple(py, &[MoltObject::from_int(value).bits()])).unwrap()
            };
            let outer_defaults = defaults(11);
            let inner_defaults = defaults(29);
            let (_outer, outer_ptr, outer_code) = fresh(outer_defaults.bits());
            let (_inner, inner_ptr, inner_code) = fresh(inner_defaults.bits());
            assert_ne!(outer_code.bits(), inner_code.bits());

            // The inner evaluation publishes while the outer evaluation is
            // still between creation of its code and its publication to callers.
            let globals = own_ptr(py, crate::alloc_dict_with_pairs(py, &[])).unwrap();
            let id =
                crate::test_support::publish_test_code_slot(py, inner_code.bits(), globals.bits());
            let slot = &runtime_state(py).code_slots.get().unwrap()[id as usize];
            let code = reconcile_reentrant_publication(py, slot, outer_ptr, outer_code).unwrap();
            assert_eq!(code.bits(), inner_code.bits());
            crate::molt_code_slot_set_attached_body(py, id, code.bits(), globals.bits());
            assert!(!exception_pending(py));
            assert_eq!(unsafe { function_code_bits(outer_ptr) }, unsafe {
                function_code_bits(inner_ptr)
            });
            use crate::object::function_metadata::{FunctionMetadataField, metadata_bits};
            assert_eq!(
                unsafe { metadata_bits(outer_ptr, FunctionMetadataField::Defaults) },
                Some(outer_defaults.bits())
            );
            assert_eq!(
                unsafe { metadata_bits(inner_ptr, FunctionMetadataField::Defaults) },
                Some(inner_defaults.bits())
            );
        });
    }
}
