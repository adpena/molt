//! The builtin-load stamp at SimpleIR admission (`rust_compiler_pipeline.md`,
//! Order step 1).
//!
//! A `module_get_global` reads the executing frame's globals, which are the
//! globals of the function's own module. When that module's registry row says
//! no writer reaches a builtin (`ModuleRegistryRowIR::builtins`), every such
//! load of the builtin's name finds the published builtin. Admission matches
//! the name's spelling once, here. The load keeps its behavior and supplies
//! the identity of its result to positional call binding.
//!
//! A load is a candidate only when its name operand has one definition, a
//! `const_str`, and it names no other module's global slot. A builtin binds
//! when it has a function entry or a bound class signature
//! (`builtin_binds`); other builtin types, exception classes and constants
//! supply no callable proof.

use crate::content_digest::CompilationCacheKey;
use crate::deterministic_hash::HashMap;
use crate::ir::ModuleRegistryIR;
use crate::python_builtin_callables_generated::builtin_binds;
use crate::tir::cfg::CFG;
use crate::tir::dominators::{SimpleExecutionDominance, SimpleProgramPoint};
use crate::tir::simple_def_use::{SimpleDefinitionSite, visit_simple_ir_defined_names};
use crate::{FunctionIR, OpIR, OpKind};
use molt_python_identity::{PythonIdentity, builtin_identity};

/// A global load of a builtin function's name in one body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct BuiltinLoad {
    pub(super) index: usize,
    pub(super) identity: PythonIdentity,
}

impl BuiltinLoad {
    /// The candidate loads of `function`, in op order.
    pub(super) fn of(
        function: &FunctionIR,
        dominance: Option<&SimpleExecutionDominance>,
    ) -> Vec<Self> {
        let Some(module) = function.module.as_deref() else {
            return Vec::new();
        };
        if !function
            .ops
            .iter()
            .any(|op| op.kind == OpKind::ModuleGetGlobal)
        {
            return Vec::new();
        }
        let mut definitions: HashMap<&str, Option<usize>> = HashMap::default();
        for param in &function.params {
            definitions.insert(param, None);
        }
        for (index, op) in function.ops.iter().enumerate() {
            visit_simple_ir_defined_names(op, |name| {
                definitions
                    .entry(name)
                    .and_modify(|value| *value = None)
                    .or_insert(Some(index));
            });
        }
        let mut local_dominance = None;
        function
            .ops
            .iter()
            .enumerate()
            .filter_map(|(index, op)| {
                if op.kind != OpKind::ModuleGetGlobal
                    || op
                        .cold()
                        .global_slot
                        .as_ref()
                        .is_some_and(|slot| slot.module != module)
                {
                    return None;
                }
                let [_, name] = op.args.as_deref()? else {
                    return None;
                };
                let definition = (*definitions.get(name.as_str())?)?;
                let literal = &function.ops[definition];
                if literal.kind != OpKind::ConstStr {
                    return None;
                }
                let name = literal.s_value.as_deref()?;
                let (identity, _) = builtin_identity(name)?;
                builtin_binds(identity).then_some(())?;
                let execution = if let Some(dominance) = dominance {
                    dominance
                } else {
                    local_dominance.get_or_insert_with(|| {
                        CFG::build(&function.ops).execution_points(&function.ops)
                    })
                };
                if !execution.definition_available(
                    SimpleDefinitionSite::Operation(definition),
                    SimpleProgramPoint::Before(index),
                ) {
                    return None;
                }
                Some(Self { index, identity })
            })
            .collect()
    }

    /// The loads of `module`'s body whose builtin no writer reaches.
    pub(super) fn bind(
        loads: &[Self],
        module: Option<&str>,
        registry: Option<&ModuleRegistryIR>,
    ) -> Vec<Self> {
        let Some(mask) = module.zip(registry).and_then(|(module, registry)| {
            Some(registry.row(registry.module_id(module)?).builtins())
        }) else {
            return Vec::new();
        };
        loads
            .iter()
            .filter(|load| mask.intersects(load.identity.mask()))
            .copied()
            .collect()
    }

    /// Attach the identity to the admitted operation without changing the load.
    pub(super) fn stamp(self, op: &mut OpIR) {
        assert_eq!(op.kind, OpKind::ModuleGetGlobal);
        op.cold_mut().builtin_load = Some(self.identity);
    }
}

/// Compiler-only key material for the resolved builtin loads of one body.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BuiltinLoadProof(Option<[u8; 32]>);

impl BuiltinLoadProof {
    pub(super) fn resolved(loads: &[BuiltinLoad]) -> Self {
        Self::of(loads.iter().map(|load| (load.index, load.identity)))
    }

    pub(crate) fn from_ops(ops: &[OpIR]) -> Self {
        Self::of(
            ops.iter()
                .enumerate()
                .filter_map(|(index, op)| Some((index, op.cold().builtin_load?))),
        )
    }

    fn of(rows: impl Iterator<Item = (usize, PythonIdentity)>) -> Self {
        let mut rows = rows.peekable();
        let digest = rows.peek().is_some().then(|| {
            let mut key = CompilationCacheKey::new(b"molt-resolved-builtin-loads-v1");
            for (index, identity) in rows {
                key.field(b"operation", &(index as u64).to_be_bytes());
                key.field(b"identity", &(identity as u16).to_be_bytes());
            }
            key.finish_bytes()
        });
        Self(digest)
    }

    pub fn add_to_key(self, key: &mut CompilationCacheKey) {
        if let Some(digest) = self.0 {
            key.precomputed_digest_field(b"resolved-builtin-loads", &digest);
        }
    }
}

#[cfg(test)]
mod tests;
