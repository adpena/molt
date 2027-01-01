//! One body's own view of the object module.
//!
//! A body declares callees and data while its Cranelift IR is built. In the
//! shared module that makes every body wait for the one before it. Here each
//! body declares into its own small module, so a worker takes it from final
//! TIR to machine code alone. [`CompiledBody::publish`] then joins the bodies
//! in row order: it declares each name in the object, gives each relocation
//! the object's id and defines the bytes. A definition that several bodies make
//! is one definition only if each of them made the same bytes.
//!
//! A view starts from the program's declarations and never sees another
//! body's, so a body's code does not depend on the thread count or the order.

use super::code_owner::import_object_function;
use super::deferred_codegen::CompiledDefinition;
use super::*;
use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::ir::Signature;
use cranelift_module::{
    DataId, FuncId, FuncOrDataId, Init, ModuleDeclarations, ModuleError, ModuleReloc,
    ModuleRelocTarget, ModuleResult,
};
use molt_ir::content_digest::CompilationCacheKey;

/// The declarations of a program before any body joins it, with their ids.
pub(super) fn program_declarations(program: &ModuleDeclarations) -> ModuleDeclarations {
    let mut copy = ModuleDeclarations::default();
    for (id, declared) in program.get_functions() {
        let made = match &declared.name {
            Some(name) => copy
                .declare_function(name, declared.linkage, &declared.signature)
                .map(|(id, _)| id),
            None => copy.declare_anonymous_function(&declared.signature),
        };
        assert_eq!(made.expect("a declared function"), id);
    }
    for (id, declared) in program.get_data_objects() {
        let made = match &declared.name {
            Some(name) => copy
                .declare_data(name, declared.linkage, declared.writable, declared.tls)
                .map(|(id, _)| id),
            None => copy.declare_anonymous_data(declared.writable, declared.tls),
        };
        assert_eq!(made.expect("a declared data object"), id);
    }
    copy
}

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
    pub(super) fn program_function(&mut self, id: FuncId) -> Result<FuncId, Box<ModuleError>> {
        let declared = self.program.get_function_decl(id);
        let name = declared
            .name
            .as_deref()
            .expect("a program function has a symbol");
        self.declare_function(name, declared.linkage, &declared.signature)
            .map_err(Box::new)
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
        if let Some(first) = slot {
            let name = self
                .declarations
                .get_data_decl(data_id)
                .linkage_name(data_id)
                .into_owned();
            let equal = data_content(first) == data_content(data);
            return Err(if equal {
                ModuleError::DuplicateDefinition(name)
            } else {
                ModuleError::IncompatibleDeclaration(name)
            });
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

/// Why the object does not take a body.
#[derive(Debug)]
pub enum JoinError {
    Module(Box<ModuleError>),
    /// Two bodies define this name with different bytes.
    Differs(String),
}

impl From<ModuleError> for JoinError {
    fn from(error: ModuleError) -> Self {
        Self::Module(Box::new(error))
    }
}

impl std::fmt::Display for JoinError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Module(error) => write!(formatter, "{error}"),
            Self::Differs(name) => write!(formatter, "two bodies define `{name}` differently"),
        }
    }
}

/// The content of each definition that another body can make again, in the ids
/// of the object.
#[derive(Default)]
pub(super) struct SharedDefinitions {
    data: BTreeMap<DataId, [u8; 32]>,
    functions: BTreeMap<FuncId, [u8; 32]>,
}

fn data_content(data: &DataDescription) -> [u8; 32] {
    let DataDescription {
        init,
        function_decls,
        data_decls,
        function_relocs,
        data_relocs,
        custom_section,
        align,
        used,
    } = data;
    let mut key = CompilationCacheKey::new(b"molt-object-data-v1");
    let shape = match init {
        Init::Uninitialized => (0, 0),
        Init::Zeros { size } => (1, *size),
        Init::Bytes { contents } => {
            key.field(b"bytes", contents);
            (2, contents.len())
        }
    };
    let rest = (
        (shape, function_decls, data_decls, function_relocs),
        (data_relocs, custom_section, align, used),
    );
    key.field(b"rest", format!("{rest:?}").as_bytes());
    key.finish_bytes()
}

fn function_content(function: &CompiledDefinition) -> [u8; 32] {
    let mut key = CompilationCacheKey::new(b"molt-object-function-v1");
    key.field(b"alignment", &function.alignment.to_be_bytes());
    key.field(b"code", &function.code);
    for ModuleReloc {
        offset,
        kind,
        name,
        addend,
    } in &function.relocs
    {
        let reloc = format!("{:?}", (offset, kind, name, addend));
        key.field(b"relocation", reloc.as_bytes());
    }
    key.finish_bytes()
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

    fn bound(&self, mut definition: CompiledDefinition) -> CompiledDefinition {
        for reloc in &mut definition.relocs {
            self.bind(&mut reloc.name);
        }
        definition.func_id = self.function(definition.func_id);
        definition
    }
}

fn define(module: &mut dyn Module, definition: &CompiledDefinition) -> Result<(), JoinError> {
    module.define_function_bytes(
        definition.func_id,
        definition.alignment,
        &definition.code,
        &definition.relocs,
    )?;
    Ok(())
}

impl CompiledDefinition {
    fn bytes(&self) -> usize {
        self.name.len() + self.code.len() + size_of_val(self.relocs.as_slice())
    }
}

impl CompiledBody {
    /// The memory that this body holds until it joins the object.
    pub(super) fn bytes(&self) -> u64 {
        use cranelift_codegen::ir::AbiParam;
        use cranelift_module::{DataDeclaration, FunctionDeclaration};
        // The declarations hold each name twice: in the row and as its key.
        let name = |name: &Option<String>| name.as_ref().map_or(0, |name| 2 * name.len());
        let functions = self.declarations.get_functions().map(|(_, row)| {
            let slots = row.signature.params.len() + row.signature.returns.len();
            size_of::<FunctionDeclaration>() + name(&row.name) + slots * size_of::<AbiParam>()
        });
        let data = self.declarations.get_data_objects();
        let data = data.map(|(_, row)| size_of::<DataDeclaration>() + name(&row.name));
        let contents = self.data.iter().flatten().map(|data| match &data.init {
            Init::Bytes { contents } => contents.len(),
            Init::Uninitialized | Init::Zeros { .. } => 0,
        });
        let helpers = self.helpers.iter().map(CompiledDefinition::bytes);
        let bytes = functions
            .chain(data)
            .chain(contents)
            .chain(helpers)
            .sum::<usize>()
            + size_of_val(self.data.as_slice())
            + self.body.bytes();
        bytes as u64
    }

    /// The logical name of the body.
    pub(super) fn name(&self) -> &str {
        &self.body.name
    }

    /// Join this body to the object. The first body that has a helper or a
    /// site record defines it, and an equal later one is dropped.
    pub(super) fn publish(
        self,
        module: &mut dyn Module,
        shared: &mut SharedDefinitions,
    ) -> Result<(), JoinError> {
        let mut known_helpers = vec![false; self.helpers.len()];
        for (known, helper) in known_helpers.iter_mut().zip(&self.helpers) {
            *known = module.get_name(&helper.name).is_some();
        }
        let functions = self
            .declarations
            .get_functions()
            .map(|(_, declared)| {
                Ok(match &declared.name {
                    Some(name) => {
                        module.declare_function(name, declared.linkage, &declared.signature)
                    }
                    None => module.declare_anonymous_function(&declared.signature),
                }?)
            })
            .collect::<Result<_, JoinError>>()?;
        let data = self
            .declarations
            .get_data_objects()
            .map(|(_, declared)| {
                Ok(match &declared.name {
                    Some(name) => {
                        module.declare_data(name, declared.linkage, declared.writable, declared.tls)
                    }
                    None => module.declare_anonymous_data(declared.writable, declared.tls),
                }?)
            })
            .collect::<Result<_, JoinError>>()?;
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
                Ok(()) => {
                    shared.data.insert(id, data_content(&description));
                }
                Err(ModuleError::DuplicateDefinition(name)) => {
                    if shared.data.get(&id) != Some(&data_content(&description)) {
                        return Err(JoinError::Differs(name));
                    }
                }
                Err(error) => return Err(error.into()),
            }
        }
        for (helper, known) in self.helpers.into_iter().zip(known_helpers) {
            let helper = ids.bound(helper);
            let content = function_content(&helper);
            if !known {
                define(module, &helper)?;
                shared.functions.insert(helper.func_id, content);
            } else if shared.functions.get(&helper.func_id) != Some(&content) {
                return Err(JoinError::Differs(helper.name));
            }
        }
        define(module, &ids.bound(self.body))
    }
}
