//! Entry binding candidates for the Rust path. A candidate names a body in
//! this verified fragment. Whole-image sealing must still bind that identity.
use super::{
    Effect, InitializerContext, OpKind, validate_function_transport_execution, visit_writes,
};
use molt_backend::source_bodies::{EntryOrigin, ModuleInitializer};
use molt_ir::ParameterCustody;
use molt_ir::compiled_declaration::CodeExecutionKind;
use molt_ir::function_table::FunctionId;
use serde::Serialize;
use std::collections::BTreeMap;

pub(crate) type EntryBindings = BTreeMap<String, Binding>;

#[derive(Debug, Serialize)]
pub(crate) struct Binding {
    pub decision: Decision,
    pub superseded: Vec<FunctionId>,
    pub excluded_body: Option<FunctionId>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Decision {
    Candidate(FunctionId),
    PrivateName,
    DecoratedBindingRequiresModuleDispatch,
    ClosureCallableRequiresModuleDispatch,
    StatefulCallableRequiresModuleDispatch,
    DynamicModuleBindingRequiresModuleDispatch,
    ImportedBindingRequiresModuleDispatch,
    DynamicCallableAliasRequiresModuleDispatch,
    DeletedBinding,
    DynamicReboundBinding,
}

#[derive(Default)]
struct Writes {
    definitions: Vec<FunctionId>,
    last: Option<(usize, Decision)>,
    ordered: bool,
    definite: bool,
}

impl Writes {
    // A final store need not be unique. Earlier stores must be proven earlier,
    // including on back edges. Do not interpret vector order as control flow.
    fn record(
        &mut self,
        index: usize,
        decision: Decision,
        definite: bool,
        flow: &super::SimpleExecutionDominance,
    ) {
        self.ordered = self.last.as_ref().is_none_or(|(prior, _)| {
            self.ordered
                && flow.operation_runs_at_most_once(*prior)
                && flow.operation_dominates(*prior, index)
        });
        self.definite = definite;
        self.last = Some((index, decision));
    }
}

pub(in crate::backend_process::owner_scans) fn entry_bindings(
    initializer: &ModuleInitializer,
    tree: &molt_discovery::Tree,
    row: &super::super::program::FragmentInput<'_>,
) -> Result<EntryBindings, String> {
    use Decision::*;
    let origins = initializer
        .entry_origins
        .as_ref()
        .ok_or("missing entry origins")?;
    if origins.is_empty() {
        return Ok(BTreeMap::new());
    }
    let function = initializer.body();
    let flow = validate_function_transport_execution(function)?.ok_or("missing entry execution")?;
    let context = InitializerContext {
        namespace: &initializer.namespace,
        dominance: &flow,
        declarations: &initializer.callable_declarations,
        tree,
    };
    // A live namespace mapping may be obtained by a dynamic call, so its
    // writes need not have a recognizable receiver in the operations below.
    let premise = row.premise;
    let writers = row
        .binding_writers
        .as_deref()
        .zip(premise.foreign_writes.names());
    let mut open = writers.is_none()
        || premise.namespace_reflected
        || premise.code_rebinding
        || premise.frame_locals_writer.is_some();
    let mut writes = BTreeMap::<&str, Writes>::new();
    visit_writes(
        function,
        context,
        |_, _| {},
        |effect| match effect {
            Effect::Open(_) => open = true,
            Effect::Delete(name, index, definite) => {
                if let Some(history) = writes.get_mut(name) {
                    history.record(index, DeletedBinding, definite, &flow);
                }
            }
            Effect::Store(store) => {
                let origin = origins.get(store.value);
                let alias = store
                    .producer
                    .is_some_and(|op| op.kind == OpKind::ModuleGetGlobal);
                if origin.is_none() && !alias && !writes.contains_key(store.name) {
                    return;
                }
                let history = writes.entry(store.name).or_default();
                let decision = match origin {
                    Some(EntryOrigin::Definition {
                        body,
                        decorated,
                        execution,
                        captures,
                    }) => {
                        history.definitions.push(*body);
                        if store.name.starts_with('_') {
                            PrivateName
                        } else if *decorated {
                            DecoratedBindingRequiresModuleDispatch
                        } else if *execution != CodeExecutionKind::Direct {
                            StatefulCallableRequiresModuleDispatch
                        } else if *captures {
                            ClosureCallableRequiresModuleDispatch
                        } else {
                            Candidate(*body)
                        }
                    }
                    Some(EntryOrigin::Import) => ImportedBindingRequiresModuleDispatch,
                    None if alias => DynamicCallableAliasRequiresModuleDispatch,
                    None => DynamicReboundBinding,
                };
                history.record(store.index, decision, store.unconditional, &flow);
            }
        },
    )?;
    let mut bindings = BTreeMap::new();
    for (name, history) in writes {
        let Some((_, mut decision)) = history.last else {
            continue;
        };
        // Both sets are ordered by spelling. Foreign names already include
        // the escaped stores. An open entry needs no per-name lookup.
        let uncertain = open
            || !history.ordered
            || !history.definite
            || writers.is_some_and(|(own, foreign)| {
                own.binary_search(&name).is_ok()
                    || foreign
                        .binary_search_by(|candidate| candidate.as_ref().cmp(name))
                        .is_ok()
            });
        let mut superseded = history.definitions;
        let excluded_body = if uncertain {
            // No path-independent winner, so no definition is known displaced.
            decision = DynamicModuleBindingRequiresModuleDispatch;
            superseded.clear();
            None
        } else {
            match decision {
                Candidate(id) => {
                    let body = initializer
                        .declared_body(id)
                        .ok_or("entry declaration lost its body")?;
                    require_adoption(body)?;
                    superseded.pop();
                    None
                }
                DeletedBinding
                | ImportedBindingRequiresModuleDispatch
                | DynamicCallableAliasRequiresModuleDispatch
                | DynamicReboundBinding => None,
                _ => superseded.pop(),
            }
        };
        bindings.insert(
            name.to_owned(),
            Binding {
                decision,
                excluded_body,
                superseded,
            },
        );
    }
    Ok(bindings)
}

fn require_adoption(body: &molt_ir::FunctionIR) -> Result<(), String> {
    if body.params.len() != body.parameter_custody.len()
        || body
            .parameter_custody
            .iter()
            .any(|p| *p != ParameterCustody::Transferred)
    {
        return Err(format!("entry {} does not adopt all arguments", body.name));
    }
    Ok(())
}

#[test]
fn an_argument_must_be_adopted_even_if_its_parameter_is_implicit() {
    let mut body = molt_ir::FunctionIR {
        params: vec!["value".to_owned()],
        ..Default::default()
    };
    assert!(require_adoption(&body).is_err());
    body.parameter_custody.push(ParameterCustody::Borrowed);
    assert!(require_adoption(&body).is_err());
    body.parameter_custody[0] = ParameterCustody::Transferred;
    require_adoption(&body).unwrap();
}
