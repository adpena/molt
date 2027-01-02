//! LLVM emission of the per-build module registry blob (import bedrock,
//! design doc 69 §3) — the byte-for-byte ABI twin of the Cranelift emitter in
//! `native_backend/simple_backend/module_registry.rs`.
//!
//! The blob bytes come fully serialized from the Python layout authority
//! (`molt.cli.module_registry`); this emitter splits them at the relocation
//! offsets into a packed LLVM constant struct whose pointer fields carry the
//! init-function-address relocations.  Every relocation offset is 8-aligned
//! by the layout authority, so the packed struct with global alignment 8 places each
//! pointer exactly at its blob offset.

#[cfg(feature = "llvm")]
use super::{
    LlvmBackend, execution_abi::ExecutionModuleExt, program_slots::module_ready_word_type,
};
#[cfg(feature = "llvm")]
use inkwell::{AddressSpace, module::Linkage, types::BasicTypeEnum, values::BasicValueEnum};
#[cfg(feature = "llvm")]
use molt_codegen_abi::ModuleReadyWord;
#[cfg(feature = "llvm")]
use molt_codegen_abi::module_registry::RegistryWireRow;
#[cfg(feature = "llvm")]
use molt_ir::ModuleRegistryIR;

#[cfg(feature = "llvm")]
pub(crate) use molt_ir::MODULE_REGISTRY_BLOB_SYMBOL;

#[cfg(feature = "llvm")]
impl<'ctx> LlvmBackend<'ctx> {
    pub fn emit_module_registry_blob(&self, registry: &ModuleRegistryIR) {
        registry
            .validate()
            .unwrap_or_else(|err| panic!("module registry blob rejected: {err}"));

        let ctx = self.context;
        let module = &self.module;
        let i8_ty = ctx.i8_type();
        let ptr_ty = ctx.ptr_type(AddressSpace::default());
        let pointer_bytes = (self.pointer_sized_int_type().get_bit_width() / u8::BITS) as usize;
        let slot_bytes = RegistryWireRow::INIT_PTR_BYTES;
        assert!(
            pointer_bytes == std::mem::size_of::<u32>() || pointer_bytes == slot_bytes,
            "module registry slots hold a 4- or 8-byte pointer"
        );

        let mut relocs: Vec<(u64, &str)> = registry
            .relocs
            .iter()
            .map(|(offset, symbol)| (*offset, symbol.as_str()))
            .collect();
        relocs.sort_by_key(|(offset, _)| *offset);
        for pair in relocs.windows(2) {
            assert!(
                pair[0].0 + slot_bytes as u64 <= pair[1].0,
                "module registry relocations overlap: {} and {}",
                pair[0].0,
                pair[1].0
            );
        }

        let blob = &registry.blob;
        let mut field_types: Vec<BasicTypeEnum> = Vec::new();
        let mut field_values: Vec<BasicValueEnum> = Vec::new();
        let mut cursor: usize = 0;
        let push_bytes = |bytes: &[u8],
                          field_types: &mut Vec<BasicTypeEnum<'ctx>>,
                          field_values: &mut Vec<BasicValueEnum<'ctx>>| {
            if bytes.is_empty() {
                return;
            }
            field_types.push(i8_ty.array_type(bytes.len() as u32).into());
            field_values.push(ctx.const_string(bytes, false).into());
        };
        for (offset, symbol) in &relocs {
            let row = crate::registry_initializer_at(registry, *offset, symbol);
            let offset = *offset as usize;
            push_bytes(&blob[cursor..offset], &mut field_types, &mut field_values);
            // The body may live in a sibling batch object or the shared stdlib
            // archive. Here or there, it has the exact ABI of its row.
            let entry = crate::initializer_carriers(row);
            let init_fn =
                crate::llvm_backend::lowering::linked_compiled_function(self, symbol, entry);
            field_types.push(ptr_ty.into());
            field_values.push(init_fn.as_global_value().as_pointer_value().into());
            // Each slot is a little-endian u64 (the runtime reads a word). A
            // 32-bit target's pointer fills its low half; the high half is 0.
            let pad = (slot_bytes - pointer_bytes) as u32;
            if pad > 0 {
                field_types.push(i8_ty.array_type(pad).into());
                field_values.push(i8_ty.array_type(pad).const_zero().into());
            }
            cursor = offset + slot_bytes;
        }
        push_bytes(&blob[cursor..], &mut field_types, &mut field_values);

        // Packed struct: field offsets are exactly the byte offsets above.
        let struct_ty = ctx.struct_type(&field_types, true);
        let initializer = ctx.const_struct(&field_values, true);
        let global = module.add_global(struct_ty, None, MODULE_REGISTRY_BLOB_SYMBOL);
        global.set_linkage(Linkage::External);
        global.set_constant(true);
        global.set_alignment(RegistryWireRow::INIT_PTR_ALIGNMENT as u32);
        global.set_initializer(&initializer);

        // The ready block: writable zeroed words the runtime stores borrowed
        // module pointers into (IC2).
        let words = u32::try_from(ModuleReadyWord::block_words(registry.rows.len()))
            .expect("validated registry rows fit a module ID");
        let ready_ty = module_ready_word_type(ctx).array_type(words);
        let ready = module.add_global(ready_ty, None, "__molt_module_ready_new");
        ready.set_linkage(Linkage::External);
        ready.set_constant(false);
        ready.set_alignment(ModuleReadyWord::ALIGNMENT as u32);
        ready.set_initializer(&ready_ty.const_zero());
        if let Some(declared) = module.get_global(molt_ir::MODULE_READY_SYMBOL) {
            // A closed import in this object declared the block as a word.
            declared
                .as_pointer_value()
                .replace_all_uses_with(ready.as_pointer_value());
            unsafe { declared.delete() };
        }
        ready
            .as_pointer_value()
            .set_name(molt_ir::MODULE_READY_SYMBOL);
    }
}

#[cfg(all(test, feature = "llvm"))]
mod tests {
    use super::*;

    /// A library can define the initializers, and the program object then holds
    /// no body of them.
    #[test]
    fn an_initializer_of_another_object_has_the_type_of_its_row() {
        let rows = [("body", false), ("extension", true)];
        let registry = ModuleRegistryIR {
            blob: vec![0; RegistryWireRow::init_ptr_relocation(rows.len()) as usize],
            relocs: (rows.iter().enumerate())
                .map(|(row, (name, _))| (RegistryWireRow::init_ptr_relocation(row), (*name).into()))
                .collect(),
            rows: (rows.iter())
                .map(|&(name, extension)| molt_ir::ModuleRegistryRowIR {
                    name: name.into(),
                    extension,
                    init_symbol: Some(name.into()),
                    static_cells: None,
                    builtins: [0; 4],
                })
                .collect(),
            ..Default::default()
        };
        let ctx = inkwell::context::Context::create();
        let backend = LlvmBackend::new(Default::default(), &ctx, "linked_initializers");
        backend.emit_module_registry_blob(&registry);
        backend.emit_wasm_isolate_import(&registry);
        let word = ctx.i64_type();
        let declared = |name| backend.module.get_compiled_function(name).unwrap();
        assert_eq!(
            declared("body").get_type(),
            ctx.void_type().fn_type(&[word.into()], false)
        );
        assert_eq!(
            declared("extension").get_type(),
            word.fn_type(&[word.into(); 3], false)
        );
    }
}
