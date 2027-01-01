//! Whole-application IR preparation shared by every native code owner.
//!
//! An AOT application object and a JIT program start from the same lowered
//! application and must run the same program, so both prepare it here.

use crate::ir::{FunctionIR, ModuleRegistryIR, SimpleIR};
#[cfg(test)]
use molt_ir::OpKind;
use molt_ir::backend_environment::BackendEnvironment;
use molt_ir::code_slots::CodeSlotBindings;
use molt_ir::function_table::FunctionReferenceError;
use molt_ir::ir_schema::FunctionOpShapeDiagnostic;
use molt_ir::{FunctionSet, addressed_program::AppCallableManifest};

/// Why a native application cannot be prepared.
#[derive(Debug)]
pub enum NativeApplicationError {
    /// A function reference in the whole program does not resolve.
    FunctionReferences(FunctionReferenceError),
    /// An operation or program slot fails admission.
    Admission(FunctionOpShapeDiagnostic),
    /// The file of the final program could not be made.
    FinalProgram(String),
    /// The code generator refused these bodies, in the order of the program.
    #[cfg(feature = "native-backend")]
    Bodies(Vec<crate::BodyFault>),
    /// Each body has code, and the object that holds them could not be made.
    Object(ObjectFault),
}

/// Why the bodies of a program gave no object.
#[derive(Debug)]
pub struct ObjectFault {
    pub step: ObjectStep,
    pub cause: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjectStep {
    /// The module that lowering made is not valid.
    Verify,
    Optimize,
    /// The optimizer made a module that is not valid.
    VerifyOptimized,
    Emit,
}

impl ObjectStep {
    /// The refusal of a program that stopped here.
    pub(crate) fn fault(self, cause: impl std::fmt::Display) -> NativeApplicationError {
        NativeApplicationError::Object(ObjectFault {
            step: self,
            cause: cause.to_string(),
        })
    }
}

impl std::fmt::Display for ObjectFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let step = match self.step {
            ObjectStep::Verify => "the lowered module is not valid",
            ObjectStep::Optimize => "the optimizer failed",
            ObjectStep::VerifyOptimized => "the optimized module is not valid",
            ObjectStep::Emit => "the object was not emitted",
        };
        write!(f, "{step}: {}", self.cause)
    }
}

impl std::fmt::Display for NativeApplicationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::FunctionReferences(error) => {
                write!(f, "native application decode failed: {error}")
            }
            Self::Admission(diagnostic) => write!(f, "{diagnostic}"),
            Self::FinalProgram(error) => write!(f, "final program: {error}"),
            #[cfg(feature = "native-backend")]
            Self::Bodies(faults) => {
                f.write_str("code generation failed:")?;
                faults.iter().try_for_each(|fault| write!(f, "\n{fault}"))
            }
            Self::Object(fault) => write!(f, "{fault}"),
        }
    }
}

impl std::error::Error for NativeApplicationError {}

impl From<FunctionReferenceError> for NativeApplicationError {
    fn from(error: FunctionReferenceError) -> Self {
        Self::FunctionReferences(error)
    }
}

impl From<FunctionOpShapeDiagnostic> for NativeApplicationError {
    fn from(diagnostic: FunctionOpShapeDiagnostic) -> Self {
        Self::Admission(diagnostic)
    }
}

/// The bodies of `functions` that code outside the program starts: the
/// initializers, which only the registry names, and each compiled body that the
/// resolver gives to the runtime or a host.
pub(crate) fn application_roots(
    functions: &[FunctionIR],
    registry: Option<&ModuleRegistryIR>,
    callables: Option<&AppCallableManifest>,
) -> FunctionSet {
    let ids = molt_ir::function_table::function_ids_by_symbol(functions);
    let bodies = callables.into_iter().flat_map(|row| &row.compiled_bodies);
    registry
        .into_iter()
        .flat_map(ModuleRegistryIR::relocation_roots)
        .chain(bodies.map(String::as_str))
        .filter_map(|symbol| ids.get(symbol).copied())
        .collect()
}

/// Admit a native application, then prepare its IR before `SimpleBackend`
/// compiles it. The entry returns to its launch owner. The native launcher
/// reads the pending exception and exit status, then finalizes the runtime.
/// An embedded or JIT invocation returns control to its host.
///
/// Admission validates the program's code slots and module slots against the
/// whole lowered program, before anything is pruned, so a program that names
/// an unbound slot is refused even where the slot sits in a function that
/// dead-function elimination would remove.
///
/// When `stdlib_split` is false this IR is the whole program: reachability
/// from [`application_roots`] decides what codegen sees.
/// A split application keeps its shared-stdlib declarations for the
/// partition, which prunes them itself.
pub fn prepare_native_application_ir(
    environment: &BackendEnvironment,
    ir: &mut SimpleIR,
    module_registry: Option<&ModuleRegistryIR>,
    callables: Option<&AppCallableManifest>,
    code_slots: &CodeSlotBindings,
    stdlib_split: bool,
) -> Result<(), NativeApplicationError> {
    if !stdlib_split {
        ir.resolve_function_references()?;
    }
    code_slots.validate_functions(&ir.functions)?;
    molt_ir::ir::validate_module_slots(module_registry, &ir.functions)?;
    if !stdlib_split {
        let roots = application_roots(&ir.functions, module_registry, callables);
        crate::passes::eliminate_dead_functions_with_roots(environment, ir, &roots);
    } else {
        // A complete program already rejected duplicate owners during
        // resolution. Pruning only removes rows and remaps the survivors.
        // A split can still carry repeated declarations from its partition.
        deduplicate_functions_by_name(&mut ir.functions);
    }
    Ok(())
}

/// Keep the first definition of each function name.
fn deduplicate_functions_by_name(functions: &mut Vec<FunctionIR>) {
    // A later duplicate's callers move to the first definition's row.
    let mut first: std::collections::BTreeMap<String, molt_ir::FunctionId> = Default::default();
    let mut map = Vec::with_capacity(functions.len());
    let mut kept = Vec::with_capacity(functions.len());
    for function in std::mem::take(functions) {
        let next = molt_ir::FunctionId::from_index(kept.len());
        match first.entry(function.name.clone()) {
            std::collections::btree_map::Entry::Occupied(entry) => map.push(Some(*entry.get())),
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(next);
                map.push(Some(next));
                kept.push(function);
            }
        }
    }
    molt_ir::function_table::remap_function_ids(&mut kept, &map);
    *functions = kept;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::OpIR;

    fn function(name: &str, ops: Vec<OpIR>) -> FunctionIR {
        FunctionIR {
            name: name.to_string(),
            ops,
            ..FunctionIR::default()
        }
    }

    fn op(kind: OpKind) -> OpIR {
        OpIR { ..OpIR::new(kind) }
    }

    /// A program whose only unbound code slot sits in a function nothing
    /// reaches. Dead-function elimination would remove it, so an admission
    /// that ran after pruning would accept the program.
    fn program_with_an_unreached_unbound_slot() -> SimpleIR {
        let mut slot = op(OpKind::CodeSlotSet);
        slot.s_value = Some("never_bound".to_string());
        SimpleIR {
            functions: vec![
                function("molt_main", vec![op(OpKind::RetVoid)]),
                function("unreached", vec![slot, op(OpKind::RetVoid)]),
            ],
            profile: None,
        }
    }

    #[test]
    fn complete_program_rejects_duplicate_owners_but_split_keeps_the_first() {
        let mut ir = SimpleIR {
            functions: vec![
                function("shared", vec![op(OpKind::RetVoid)]),
                function("shared", vec![op(OpKind::Nop), op(OpKind::RetVoid)]),
            ],
            profile: None,
        };
        let env = BackendEnvironment::default();
        let slots = CodeSlotBindings::default();
        assert!(matches!(
            prepare_native_application_ir(&env, &mut ir, None, None, &slots, false),
            Err(NativeApplicationError::FunctionReferences(
                FunctionReferenceError::DuplicateOwner { .. }
            ))
        ));
        prepare_native_application_ir(&env, &mut ir, None, None, &slots, true).unwrap();
        assert_eq!(ir.functions.len(), 1);
        assert_eq!(ir.functions[0].ops.len(), 1);
    }

    #[test]
    fn a_body_that_only_a_host_calls_stays() {
        let body = |name| function(name, vec![op(OpKind::RetVoid)]);
        let mut ir = SimpleIR {
            functions: vec![body("first"), body("dead"), body("pyhost.app.f")],
            profile: None,
        };
        let callables = AppCallableManifest {
            compiled_bodies: ["pyhost.app.f".to_owned()].into(),
            ..Default::default()
        };
        let (env, slots) = Default::default();
        prepare_native_application_ir(&env, &mut ir, None, Some(&callables), &slots, false)
            .unwrap();
        let names: Vec<_> = ir.functions.iter().map(|row| row.name.as_str()).collect();
        assert_eq!(names, ["first", "pyhost.app.f"]);
    }

    #[test]
    fn admission_sees_the_program_before_pruning() {
        let mut ir = program_with_an_unreached_unbound_slot();
        let diagnostic = prepare_native_application_ir(
            &Default::default(),
            &mut ir,
            None,
            None,
            &CodeSlotBindings::default(),
            false,
        )
        .expect_err("an unbound code slot is refused");
        let NativeApplicationError::Admission(diagnostic) = diagnostic else {
            panic!("expected an admission refusal, got {diagnostic}");
        };
        assert_eq!(diagnostic.function, "unreached");
        // Nothing was pruned: the refusal left the program as it was.
        assert_eq!(ir.functions.len(), 2);
    }
}
