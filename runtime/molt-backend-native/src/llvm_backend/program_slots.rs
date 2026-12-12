//! LLVM projection of the application's immutable dense slot bindings.

#[cfg(feature = "llvm")]
use super::LlvmBackend;
#[cfg(feature = "llvm")]
use inkwell::{context::Context, module::Linkage, types::IntType, values::GlobalValue};
#[cfg(feature = "llvm")]
use molt_codegen_abi::{ModuleReadyWord, NamespaceValueWord};
#[cfg(feature = "llvm")]
use molt_ir::code_slots::{
    CodeSlotBindings, ProgramSlotKind, program_slot_symbol, static_cell_block_symbol,
};

#[cfg(feature = "llvm")]
pub(super) fn module_ready_word_type(context: &Context) -> IntType<'_> {
    context
        .custom_width_int_type(ModuleReadyWord::BITS)
        .expect("LLVM supports the generated module ready word")
}

#[cfg(feature = "llvm")]
pub(super) fn namespace_value_word_type(context: &Context) -> IntType<'_> {
    context
        .custom_width_int_type(NamespaceValueWord::BITS)
        .expect("LLVM supports the generated namespace word")
}

#[cfg(feature = "llvm")]
impl<'ctx> LlvmBackend<'ctx> {
    pub(crate) fn program_slot_binding(
        &self,
        kind: ProgramSlotKind,
        owner: &str,
    ) -> GlobalValue<'ctx> {
        let symbol = program_slot_symbol(kind, owner);
        let global = self.module.get_global(&symbol).unwrap_or_else(|| {
            self.module
                .add_global(self.context.i64_type(), None, &symbol)
        });
        global.set_linkage(Linkage::External);
        global.set_constant(true);
        global.set_alignment(8);
        global
    }

    /// `poll`'s frame-size word (`molt_codegen_abi::closure_slot::
    /// stateful_frame_size_symbol`): imported by a task constructor, defined
    /// by [`Self::define_stateful_frame_size`] in the poll's object.
    pub(crate) fn stateful_frame_size(&self, poll: &str) -> GlobalValue<'ctx> {
        let symbol = molt_ir::code_slots::stateful_frame_size_symbol(poll);
        self.module.get_global(&symbol).unwrap_or_else(|| {
            let global = self
                .module
                .add_global(self.context.i64_type(), None, &symbol);
            global.set_linkage(Linkage::External);
            global.set_constant(true);
            global.set_alignment(8);
            global
        })
    }

    pub(crate) fn define_stateful_frame_size(&self, poll: &str, frame_size: i64) {
        let global = self.stateful_frame_size(poll);
        global.set_initializer(
            &self
                .context
                .i64_type()
                .const_int(u64::try_from(frame_size).expect("frame size"), false),
        );
    }

    /// A cell-eligible module's static cell block (call_anatomy.md 4.5a), as
    /// a function object imports it: the program object defines it.
    pub(crate) fn static_cell_block(&self, module: &str) -> GlobalValue<'ctx> {
        let symbol = static_cell_block_symbol(module);
        self.module.get_global(&symbol).unwrap_or_else(|| {
            let global =
                self.module
                    .add_global(namespace_value_word_type(self.context), None, &symbol);
            global.set_linkage(Linkage::External);
            global.set_constant(false);
            global.set_alignment(NamespaceValueWord::ALIGNMENT as u32);
            global
        })
    }

    /// The program's ready block (bedrock §13 D2), declared as a word; the
    /// object that emits the registry defines it and replaces this
    /// declaration (`module_registry.rs`).
    pub(crate) fn module_ready_block(&self) -> GlobalValue<'ctx> {
        self.module
            .get_global(molt_ir::MODULE_READY_SYMBOL)
            .unwrap_or_else(|| {
                let global = self.module.add_global(
                    module_ready_word_type(self.context),
                    None,
                    molt_ir::MODULE_READY_SYMBOL,
                );
                global.set_linkage(Linkage::External);
                global.set_constant(false);
                global.set_alignment(ModuleReadyWord::ALIGNMENT as u32);
                global
            })
    }

    /// Define every static cell block once, in the program object: one
    /// writable word per layout name, each initially unbound.
    fn emit_static_cell_blocks(&self, modules: &molt_ir::ModuleRegistryIR) {
        let word_type = namespace_value_word_type(self.context);
        let unbound = word_type.const_int(NamespaceValueWord::UNBOUND.bits(), false);
        for (module, count) in modules.static_cell_blocks() {
            let symbol = static_cell_block_symbol(&modules.row(module).name);
            let ty = word_type.array_type(count);
            let words = vec![unbound; count as usize];
            let block = self.module.add_global(ty, None, "__molt_static_cells_new");
            block.set_linkage(Linkage::External);
            block.set_constant(false);
            block.set_alignment(NamespaceValueWord::ALIGNMENT as u32);
            block.set_initializer(&word_type.const_array(&words));
            if let Some(declared) = self.module.get_global(&symbol) {
                // A function of this object imported the block as a word.
                declared
                    .as_pointer_value()
                    .replace_all_uses_with(block.as_pointer_value());
                unsafe { declared.delete() };
            }
            block.as_pointer_value().set_name(&symbol);
        }
    }

    pub(crate) fn emit_program_slot_bindings(
        &self,
        code_slots: Option<&CodeSlotBindings>,
        modules: Option<&molt_ir::ModuleRegistryIR>,
    ) {
        let registry = modules;
        let codes = code_slots
            .into_iter()
            .flat_map(|bindings| bindings.iter())
            .map(|(owner, slot)| (ProgramSlotKind::Code, owner, slot));
        let modules = modules
            .into_iter()
            .flat_map(|registry| registry.rows_with_ids())
            .map(|(id, row)| (ProgramSlotKind::Module, row.name.as_str(), id.slot_word()));
        for (kind, owner, slot) in codes.chain(modules) {
            let global = self.program_slot_binding(kind, owner);
            global.set_initializer(&self.context.i64_type().const_int(slot, false));
        }
        if let Some(registry) = registry {
            self.emit_static_cell_blocks(registry);
        }
    }
}
