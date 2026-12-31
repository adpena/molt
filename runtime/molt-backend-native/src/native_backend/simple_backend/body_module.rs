//! One body's own view of the object module.
//!
//! A body declares callees and data while its Cranelift IR is built. In the
//! shared module that makes every body wait for the one before it. Here each
//! body declares into its own small module, so a worker takes it from final
//! TIR to machine code alone. [`CompiledBody::publish`] then joins the bodies
//! in row order: it declares each name in the object, gives each relocation
//! the object's id and defines the bytes.
//!
//! A view starts from the program's declarations and never sees another
//! body's, so a body's code does not depend on the thread count or the order.

use super::code_owner::import_object_function;
use super::deferred_codegen::CompiledDefinition;
use super::*;
use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::ir::Signature;
use cranelift_module::{
    DataId, FuncId, FuncOrDataId, ModuleDeclarations, ModuleError, ModuleReloc, ModuleRelocTarget,
    ModuleResult,
};

pub(super) struct BodyModule<'a> {
    isa: &'a dyn isa::TargetIsa,
    program: &'a ModuleDeclarations,
    declarations: ModuleDeclarations,
    /// The definition of each data object, by `DataId`; `None` is an import.
    data: Vec<Option<DataDescription>>,
    /// The program helpers this body calls. Other bodies build the same ones.
    helpers: Vec<CompiledDefinition>,
}

impl<'a> BodyModule<'a> {
    pub(super) fn new(isa: &'a dyn isa::TargetIsa, program: &'a ModuleDeclarations) -> Self {
        Self {
            isa,
            program,
            declarations: ModuleDeclarations::default(),
            data: Vec::new(),
            helpers: Vec::new(),
        }
    }

    /// This view's id of a function that the program declares.
    pub(super) fn program_function(&mut self, id: FuncId) -> ModuleResult<FuncId> {
        let declared = self.program.get_function_decl(id);
        let name = declared
            .name
            .as_deref()
            .expect("a program function has a symbol");
        self.declare_function(name, declared.linkage, &declared.signature)
    }

    pub(super) fn finish(self, body: CompiledDefinition) -> CompiledBody {
        CompiledBody {
            declarations: self.declarations,
            data: self.data,
            helpers: self.helpers,
            body,
        }
    }
}

impl Module for BodyModule<'_> {
    fn isa(&self) -> &dyn isa::TargetIsa {
        self.isa
    }

    fn declarations(&self) -> &ModuleDeclarations {
        &self.declarations
    }

    /// The first request takes the program's linkage, which decides whether a
    /// reference is local to the object. The second one checks this signature.
    fn declare_function(
        &mut self,
        name: &str,
        linkage: Linkage,
        signature: &Signature,
    ) -> ModuleResult<FuncId> {
        if self.declarations.get_name(name).is_none()
            && let Some(FuncOrDataId::Func(id)) = self.program.get_name(name)
        {
            let declared = self.program.get_function_decl(id);
            self.declarations
                .declare_function(name, declared.linkage, &declared.signature)?;
        }
        let (id, _) = self
            .declarations
            .declare_function(name, linkage, signature)?;
        Ok(id)
    }

    fn declare_anonymous_function(&mut self, signature: &Signature) -> ModuleResult<FuncId> {
        self.declarations.declare_anonymous_function(signature)
    }

    fn declare_data(
        &mut self,
        name: &str,
        linkage: Linkage,
        writable: bool,
        tls: bool,
    ) -> ModuleResult<DataId> {
        if self.declarations.get_name(name).is_none()
            && let Some(FuncOrDataId::Data(id)) = self.program.get_name(name)
        {
            let declared = self.program.get_data_decl(id);
            self.declarations.declare_data(
                name,
                declared.linkage,
                declared.writable,
                declared.tls,
            )?;
            self.data.push(None);
        }
        let (id, _) = self
            .declarations
            .declare_data(name, linkage, writable, tls)?;
        if id.as_u32() as usize == self.data.len() {
            self.data.push(None);
        }
        Ok(id)
    }

    fn declare_anonymous_data(&mut self, writable: bool, tls: bool) -> ModuleResult<DataId> {
        let id = self.declarations.declare_anonymous_data(writable, tls)?;
        self.data.push(None);
        Ok(id)
    }

    fn declare_func_in_func(&mut self, func: FuncId, in_func: &mut Function) -> FuncRef {
        import_object_function(&self.declarations, func, in_func)
    }

    fn define_function_with_control_plane(
        &mut self,
        func: FuncId,
        context: &mut Context,
        control: &mut ControlPlane,
    ) -> ModuleResult<()> {
        context.compile(self.isa, control)?;
        let name = self
            .declarations
            .get_function_decl(func)
            .linkage_name(func)
            .into_owned();
        self.helpers
            .push(CompiledDefinition::of_context(func, name, context));
        Ok(())
    }

    fn define_function_bytes(
        &mut self,
        func_id: FuncId,
        alignment: u64,
        bytes: &[u8],
        relocs: &[ModuleReloc],
    ) -> ModuleResult<()> {
        self.helpers.push(CompiledDefinition {
            func_id,
            name: self
                .declarations
                .get_function_decl(func_id)
                .linkage_name(func_id)
                .into_owned(),
            alignment,
            code: bytes.to_vec(),
            relocs: relocs.to_vec(),
        });
        Ok(())
    }

    fn define_data(&mut self, data_id: DataId, data: &DataDescription) -> ModuleResult<()> {
        let slot = &mut self.data[data_id.as_u32() as usize];
        if slot.is_some() {
            return Err(ModuleError::DuplicateDefinition(
                self.declarations
                    .get_data_decl(data_id)
                    .linkage_name(data_id)
                    .into_owned(),
            ));
        }
        *slot = Some(data.clone());
        Ok(())
    }
}

/// The machine code of one body, in the ids of its own view.
pub(super) struct CompiledBody {
    declarations: ModuleDeclarations,
    data: Vec<Option<DataDescription>>,
    helpers: Vec<CompiledDefinition>,
    body: CompiledDefinition,
}

/// The object's id of each declaration of one view.
struct ObjectIds {
    functions: Vec<FuncId>,
    data: Vec<DataId>,
}

impl ObjectIds {
    fn function(&self, id: FuncId) -> FuncId {
        self.functions[id.as_u32() as usize]
    }

    fn bind(&self, target: &mut ModuleRelocTarget) {
        *target = match *target {
            ModuleRelocTarget::User { namespace: 0, .. } => {
                self.function(FuncId::from_name(target)).into()
            }
            ModuleRelocTarget::User { .. } => {
                self.data[DataId::from_name(target).as_u32() as usize].into()
            }
            ModuleRelocTarget::FunctionOffset(id, offset) => {
                ModuleRelocTarget::FunctionOffset(self.function(id), offset)
            }
            ModuleRelocTarget::LibCall(_) | ModuleRelocTarget::KnownSymbol(_) => return,
        };
    }

    fn define(
        &self,
        module: &mut dyn Module,
        mut definition: CompiledDefinition,
    ) -> ModuleResult<()> {
        for reloc in &mut definition.relocs {
            self.bind(&mut reloc.name);
        }
        module.define_function_bytes(
            self.function(definition.func_id),
            definition.alignment,
            &definition.code,
            &definition.relocs,
        )
    }
}

impl CompiledBody {
    /// The logical name of the body.
    pub(super) fn name(&self) -> &str {
        &self.body.name
    }

    /// Join this body to the object. The first body that has a helper or a
    /// site record defines it, and an equal later one is dropped.
    pub(super) fn publish(self, module: &mut dyn Module) -> ModuleResult<()> {
        let mut known_helpers = vec![false; self.helpers.len()];
        for (known, helper) in known_helpers.iter_mut().zip(&self.helpers) {
            *known = module.get_name(&helper.name).is_some();
        }
        let functions = self
            .declarations
            .get_functions()
            .map(|(_, declared)| match &declared.name {
                Some(name) => module.declare_function(name, declared.linkage, &declared.signature),
                None => module.declare_anonymous_function(&declared.signature),
            })
            .collect::<ModuleResult<_>>()?;
        let data = self
            .declarations
            .get_data_objects()
            .map(|(_, declared)| match &declared.name {
                Some(name) => {
                    module.declare_data(name, declared.linkage, declared.writable, declared.tls)
                }
                None => module.declare_anonymous_data(declared.writable, declared.tls),
            })
            .collect::<ModuleResult<_>>()?;
        let ids = ObjectIds { functions, data };
        for (&id, description) in ids.data.iter().zip(self.data) {
            let Some(mut description) = description else {
                continue;
            };
            for target in description
                .function_decls
                .values_mut()
                .chain(description.data_decls.values_mut())
            {
                ids.bind(target);
            }
            match module.define_data(id, &description) {
                Ok(()) | Err(ModuleError::DuplicateDefinition(_)) => {}
                Err(error) => return Err(error),
            }
        }
        for (helper, known) in self.helpers.into_iter().zip(known_helpers) {
            if !known {
                ids.define(module, helper)?;
            }
        }
        ids.define(module, self.body)
    }
}
