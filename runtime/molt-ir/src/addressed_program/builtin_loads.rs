//! The builtin-load stamp at SimpleIR admission (`rust_compiler_pipeline.md`,
//! Order step 1).
//!
//! A `module_get_global` reads the executing frame's globals, which are the
//! globals of the function's own module. When that module's registry row says
//! no writer reaches a builtin (`ModuleRegistryRowIR::builtins`), every such
//! load of the builtin's name finds the published builtin. Admission matches
//! the name's spelling once, here. The load then becomes the `builtin_func`
//! that reads the same published binding, so its calls take the runtime
//! candidate path instead of the generic call.
//!
//! A load is a candidate only when its name operand has one definition, a
//! `const_str`, and it names no other module's global slot. Builtin types,
//! exception classes and constants are not `builtin_func` values, so their
//! loads stay generic.

use crate::deterministic_hash::HashMap;
use crate::ir::ModuleRegistryIR;
use crate::python_builtin_callables_generated::PYTHON_BUILTIN_CALLABLES;
use crate::runtime_fn_generated::RuntimeFn;
use crate::{FunctionIR, OpIR, OpKind};
use molt_python_identity::{PythonIdentity, builtin_identity};

/// A global load of a builtin function's name in one body.
#[derive(Clone, Debug)]
pub(super) struct BuiltinLoad {
    pub(super) index: usize,
    identity: PythonIdentity,
    name: &'static str,
    runtime: RuntimeFn,
}

impl BuiltinLoad {
    /// The candidate loads of `function`, in op order.
    pub(super) fn of(function: &FunctionIR) -> Vec<Self> {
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
        // Each variable's literal, when its one definition is a `const_str`.
        let mut literals: HashMap<&str, Option<&str>> = HashMap::default();
        for param in &function.params {
            literals.insert(param, None);
        }
        for op in &function.ops {
            if let Some(out) = op.out.as_deref() {
                let literal = (op.kind == OpKind::ConstStr)
                    .then_some(op.s_value.as_deref())
                    .flatten();
                literals
                    .entry(out)
                    .and_modify(|value| *value = None)
                    .or_insert(literal);
            }
        }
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
                let name = (*literals.get(name.as_str())?)?;
                let (identity, _) = builtin_identity(name)?;
                let spec = PYTHON_BUILTIN_CALLABLES
                    .iter()
                    .find(|spec| spec.python_module == "builtins" && spec.python_name == name)?;
                Some(Self {
                    index,
                    identity,
                    name: spec.python_name,
                    runtime: spec.runtime,
                })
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
            .cloned()
            .collect()
    }

    /// Rewrite the load into the `builtin_func` that reads the same binding.
    pub(super) fn stamp(&self, op: &mut OpIR) {
        let name = op
            .args
            .as_mut()
            .and_then(Vec::pop)
            .expect("admitted builtin load keeps its name operand");
        op.kind = OpKind::BuiltinFunc;
        op.args = Some(vec![name]);
        op.s_value = Some(self.runtime.symbol().to_owned());
        op.value = Some(i64::try_from(self.runtime.params()).expect("runtime arity"));
        op.set_cold(|cold| {
            cold.global_slot = None;
            cold.builtin_name = Some(self.name.to_owned());
        });
    }
}

#[cfg(test)]
mod tests;
