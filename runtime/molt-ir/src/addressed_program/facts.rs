//! Program-dependent inputs issued while an addressed body is being admitted.

use crate::class_identity::{check_class_symbols, class_symbol};
use crate::code_slots::{CodeSlotBindings, CodeSlotUse};
use crate::function_table::published::{FunctionCellPublications, resolve_publications};
use crate::function_table::{OutsideSymbols, bind_function_reference, function_ids_by_symbol};
use crate::ir::{CrossFunctionUse, ModuleRegistryIR, ModuleSlotUse, validate_module_registry};
use crate::runtime_callable_abi_generated::CompiledExecutionEntry;
use crate::tir::dominators::SimpleExecutionDominance;
use crate::{FunctionIR, FunctionId, FunctionReferenceRole, OpKind};
use std::mem::size_of;

pub(super) struct FunctionAdmissionFacts {
    pub(super) declaration: FunctionIR,
    pub(super) compiled_entry: Option<CompiledExecutionEntry>,
    pub(super) operation_count: usize,
    pub(super) link: super::FunctionLinkFacts,
    pub(super) callables: super::FunctionCallableFacts,
    pub(super) uses: ProgramUses,
}

/// Only the facts needed to bind a complete set of symbolic bodies.
/// Addresses, retained export metadata and copied headers belong to the
/// separate case where a body can outlive this program.
#[derive(PartialEq)]
pub(super) struct ProgramUses {
    references: Vec<FunctionReference>,
    calls: Vec<CrossFunctionUse<'static>>,
    code_slots: Vec<CodeSlotUse>,
    module_slots: Vec<ModuleSlotUse>,
    class_symbols: Vec<Box<str>>,
    publications: FunctionCellPublications,
    /// Global loads of builtin function names, bound against the module's
    /// registry row in `ResolvedProgram` assembly.
    builtin_loads: Vec<super::builtin_loads::BuiltinLoad>,
}

#[derive(PartialEq)]
struct FunctionReference {
    index: usize,
    kind: OpKind,
    role: FunctionReferenceRole,
    symbol: Option<Box<str>>,
}

#[derive(Clone, Debug)]
pub(super) struct FunctionBinding {
    pub(super) index: usize,
    pub(super) target: FunctionId,
    pub(super) publication: Option<crate::call_binding::PythonSignature>,
}

impl FunctionAdmissionFacts {
    pub(super) fn of(function: &FunctionIR, dominance: Option<&SimpleExecutionDominance>) -> Self {
        Self {
            declaration: function.declaration(),
            compiled_entry: CompiledExecutionEntry::from_logical(&function.name),
            operation_count: function.ops.len(),
            link: super::FunctionLinkFacts::of(function, |_| {
                unreachable!("addressed function body carries a program-local callee")
            }),
            callables: super::FunctionCallableFacts::of(function),
            uses: ProgramUses::of(function, dominance),
        }
    }
}

impl ProgramUses {
    pub(super) fn of(function: &FunctionIR, dominance: Option<&SimpleExecutionDominance>) -> Self {
        Self::with(
            function,
            FunctionCellPublications::of(function, dominance),
            super::builtin_loads::BuiltinLoad::of(function, dominance),
        )
    }

    /// Everything here but the two proofs is a copy of single operations.
    pub(super) fn with(
        function: &FunctionIR,
        publications: FunctionCellPublications,
        builtin_loads: Vec<super::builtin_loads::BuiltinLoad>,
    ) -> Self {
        let mut facts = Self {
            references: Vec::new(),
            calls: Vec::new(),
            code_slots: Vec::new(),
            module_slots: Vec::new(),
            class_symbols: Vec::new(),
            publications,
            builtin_loads,
        };
        for (index, op) in function.ops.iter().enumerate() {
            let role = op.function_reference_role();
            if role != FunctionReferenceRole::None {
                facts.references.push(FunctionReference {
                    index,
                    kind: op.kind,
                    role,
                    symbol: op.s_value.as_deref().map(Box::from),
                });
            }
            if let Some(call) = CrossFunctionUse::of(index, op) {
                facts.calls.push(call.into_owned());
            }
            facts.code_slots.extend(CodeSlotUse::of(index, op));
            facts.module_slots.extend(ModuleSlotUse::of(index, op));
            facts.class_symbols.extend(class_symbol(op).map(Box::from));
        }
        facts
    }

    pub(super) fn publications(&self) -> &FunctionCellPublications {
        &self.publications
    }

    pub(super) fn builtin_loads(&self) -> &[super::builtin_loads::BuiltinLoad] {
        &self.builtin_loads
    }

    pub(super) fn code_slots(&self) -> &[CodeSlotUse] {
        &self.code_slots
    }
}

impl FunctionAdmissionFacts {
    pub(super) fn retained_bytes(&self) -> usize {
        fn strings_size(items: &Vec<String>) -> usize {
            items.capacity() * size_of::<String>()
                + items.iter().map(String::capacity).sum::<usize>()
        }
        let header = &self.declaration;
        size_of::<Self>()
            + header.name.capacity()
            + header.module.as_ref().map_or(0, String::capacity)
            + header.source_file.as_ref().map_or(0, String::capacity)
            + strings_size(&header.params)
            + header.param_types.as_ref().map_or(0, strings_size)
            + header.parameter_custody.capacity() * size_of::<crate::ParameterCustody>()
            + self.link.retained_bytes()
            + self.callables.retained_bytes()
            + self.uses.allocated_bytes()
    }
}

impl ProgramUses {
    fn allocated_bytes(&self) -> usize {
        self.references.capacity() * size_of::<FunctionReference>()
            + self
                .references
                .iter()
                .map(|site| site.symbol.as_ref().map_or(0, |s| s.len()))
                .sum::<usize>()
            + self.calls.capacity() * size_of::<CrossFunctionUse<'static>>()
            + self
                .calls
                .iter()
                .map(CrossFunctionUse::retained_bytes)
                .sum::<usize>()
            + self.code_slots.capacity() * size_of::<CodeSlotUse>()
            + self
                .code_slots
                .iter()
                .map(CodeSlotUse::retained_bytes)
                .sum::<usize>()
            + self.module_slots.capacity() * size_of::<ModuleSlotUse>()
            + self
                .module_slots
                .iter()
                .map(ModuleSlotUse::retained_bytes)
                .sum::<usize>()
            + self.class_symbols.capacity() * size_of::<Box<str>>()
            + self
                .class_symbols
                .iter()
                .map(|name| name.len())
                .sum::<usize>()
            + self.publications.retained_bytes()
            + self.builtin_loads.capacity() * size_of::<super::builtin_loads::BuiltinLoad>()
    }
}

pub(super) fn resolve(
    facts: &[&ProgramUses],
    declarations: &[FunctionIR],
    registry: Option<&ModuleRegistryIR>,
    code_slots: &CodeSlotBindings,
) -> Result<Vec<super::BodyBindings>, String> {
    let symbols = function_ids_by_symbol(declarations);
    if symbols.len() != declarations.len() {
        let (index, row) = declarations
            .iter()
            .enumerate()
            .find(|(index, row)| {
                symbols.get(row.name.as_str()).map(|id| id.index()) != Some(*index)
            })
            .expect("duplicate declaration");
        debug_assert_ne!(symbols[row.name.as_str()].index(), index);
        return Err(format!(
            "compiled function symbol `{}` has multiple owners",
            row.name
        ));
    }
    let mut bindings = Vec::with_capacity(facts.len());
    for (row, declaration) in facts.iter().zip(declarations) {
        let mut bound = Vec::new();
        for reference in &row.references {
            if let Some(target) = bind_function_reference(
                &declaration.name,
                reference.index,
                reference.kind,
                reference.role,
                reference.symbol.as_deref(),
                &symbols,
                OutsideSymbols::Reject,
            )
            .map_err(|error| error.to_string())?
            {
                bound.push(FunctionBinding {
                    index: reference.index,
                    target,
                    publication: None,
                });
            }
        }
        bindings.push(super::BodyBindings {
            callees: bound,
            builtin_loads: Vec::new(),
        });
    }
    check_class_symbols(
        facts
            .iter()
            .flat_map(|row| row.class_symbols.iter().map(Box::as_ref)),
    )
    .map_err(|error| error.to_string())?;
    let publications = facts
        .iter()
        .map(|row| &row.publications)
        .collect::<Vec<_>>();
    for (bound, reads) in bindings
        .iter_mut()
        .zip(resolve_publications(&publications, |symbol| {
            symbols.get(symbol).copied()
        }))
    {
        let bound = &mut bound.callees;
        for read in reads {
            // Explicit symbolic cell references were resolved first. The
            // publication join fills only reads still missing a target.
            if let Err(position) = bound.binary_search_by_key(&read.index, |entry| entry.index) {
                bound.insert(
                    position,
                    FunctionBinding {
                        index: read.index,
                        target: read.callee,
                        publication: Some(read.signature.clone()),
                    },
                );
            }
        }
    }
    let validate_calls = |validate: fn(
        &CrossFunctionUse<'static>,
        &[FunctionIR],
        &FunctionIR,
        Option<FunctionId>,
    ) -> Result<(), String>|
     -> Result<(), String> {
        for ((row, caller), bindings) in facts.iter().zip(declarations).zip(&bindings) {
            let mut bound = bindings.callees.iter().peekable();
            for site in &row.calls {
                while bound.peek().is_some_and(|entry| entry.index < site.index()) {
                    bound.next();
                }
                let callee = bound
                    .peek()
                    .filter(|entry| entry.index == site.index())
                    .map(|entry| entry.target);
                validate(site, declarations, caller, callee)?;
            }
        }
        Ok(())
    };
    validate_calls(CrossFunctionUse::validate_context)?;
    validate_calls(CrossFunctionUse::validate_abi)?;
    validate_calls(CrossFunctionUse::validate_custody)?;
    for (row, declaration) in facts.iter().zip(declarations) {
        for requirement in &row.code_slots {
            code_slots
                .validate_use(&declaration.name, requirement)
                .map_err(|error| error.to_string())?;
        }
    }
    validate_module_registry(registry).map_err(|error| error.to_string())?;
    for ((row, declaration), resolution) in facts.iter().zip(declarations).zip(&mut bindings) {
        resolution.builtin_loads = super::builtin_loads::BuiltinLoad::bind(
            &row.builtin_loads,
            declaration.module.as_deref(),
            registry,
        );
        for requirement in &row.module_slots {
            requirement
                .validate(registry, &declaration.name)
                .map_err(|error| error.to_string())?;
        }
    }
    Ok(bindings)
}
