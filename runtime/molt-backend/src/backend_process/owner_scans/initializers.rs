//! Complete source initializers for the ordinary module-body publisher.

use super::{OwnerSession, wire};
use crate::backend_process::syntax_facts::{
    content_digest, is_sha256, text_key, write_record_bytes,
};
use molt_backend::source_bodies::{
    ImportHook, ModuleImportPolicy, ModuleInitializerInput, ModuleInvocation, NamedEntry,
    SourceOperationFacts, lower_module_initializer,
};
use molt_discovery::TargetMinor;
use molt_discovery::module_names::literal_initializer;
use molt_ir::addressed_program::FunctionDigest;
use molt_ir::deterministic_hash::HashMap;
use molt_ir::ir::validate_function_transport_execution;
use molt_ir::tir::dominators::SimpleExecutionDominance;
use molt_ir::{FunctionIR, OpIR, OpKind};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[derive(Serialize)]
struct InitializerStore<'a> {
    index: usize,
    name: &'a str,
    value: &'a str,
    source_line: Option<i64>,
    unconditional: bool,
    producer: Option<&'a OpIR>,
}

#[derive(Serialize)]
struct InitializerAssembly<'a> {
    module_object_index: usize,
    stores: Vec<InitializerStore<'a>>,
}

/// This destination consumes the initializer's original body, so these
/// coordinates never name a different CFG or post-assembly body.
fn literal_assembly<'a>(
    function: &'a FunctionIR,
    namespace: &str,
    dominance: &SimpleExecutionDominance,
) -> Result<(SourceOperationFacts, InitializerAssembly<'a>), String> {
    let ops = &function.ops;
    let module_object_index = ops
        .iter()
        .position(|op| op.kind == OpKind::ModuleNew && op.out.as_deref() == Some(namespace))
        .ok_or("initializer lost its owning module object")?;
    let normal_returns: Vec<_> = ops
        .iter()
        .enumerate()
        .filter(|(index, op)| {
            op.kind == OpKind::RetVoid && !op.unwind && dominance.operation_is_reachable(*index)
        })
        .map(|(index, _)| index)
        .collect();
    let mut assembly = InitializerAssembly {
        module_object_index,
        stores: Vec::new(),
    };
    let mut facts = SourceOperationFacts::default();
    let mut definitions: HashMap<&str, &OpIR> = HashMap::default();
    for (index, op) in ops.iter().enumerate() {
        facts.observe(index, op);
        if let Some(out) = op.out.as_deref() {
            definitions.insert(out, op);
        }
        if op.kind == OpKind::ModuleSetAttr
            && let Some([receiver, name, value]) = op.args.as_deref()
            && receiver == namespace
        {
            let name = definitions
                .get(name.as_str())
                .filter(|name| name.kind == OpKind::ConstStr)
                .and_then(|name| name.s_value.as_deref())
                .ok_or("literal initializer store lost its canonical name")?;
            let unconditional = !normal_returns.is_empty()
                && normal_returns
                    .iter()
                    .all(|ret| dominance.operation_dominates(index, *ret));
            assembly.stores.push(InitializerStore {
                index,
                name,
                value,
                source_line: op.source_line,
                unconditional,
                producer: definitions.get(value.as_str()).copied(),
            });
        }
    }
    Ok((facts, assembly))
}

impl OwnerSession {
    pub(super) fn publish_initializers(
        &mut self,
        target: TargetMinor,
        platform: Option<&str>,
        request: Option<&wire::ProgramInitializers>,
    ) -> Result<Vec<wire::ProgramInitializerResult>, String> {
        let Some(request) = request else {
            return Ok(Vec::new());
        };
        let store = Path::new(&request.store);
        if !store.is_absolute() {
            return Err("initializer store requires an absolute path".into());
        }
        let mut names = BTreeSet::new();
        let mut results = Vec::with_capacity(request.modules.len());
        let fixed_rows = BTreeMap::new();
        let imports = ModuleImportPolicy {
            fixed_rows: &fixed_rows,
            hook: ImportHook::Canonical,
        };
        for row in &request.modules {
            let module = &row.context;
            let input = &row.source;
            if !names.insert(&module.module)
                || !is_sha256(&input.key)
                || !input.support_roots.is_empty()
                || input
                    .text
                    .as_ref()
                    .is_some_and(|text| text_key(text) != input.key)
            {
                return Err(format!("invalid initializer source for {}", module.module));
            }
            let Some((revision, source_parsed)) = self
                .revisions
                .acquire(target, input)
                .map_err(|error| format!("initializer source for {}: {error:?}", module.module))?
            else {
                return Err(format!("initializer source changed: {}", module.module));
            };
            if !literal_initializer(revision.source.tree()) {
                continue;
            }
            let invocation = match module.mode {
                wire::ProgramInitializerMode::Script => ModuleInvocation::Script,
                mode => ModuleInvocation::Named {
                    spec_name: &module.module,
                    package_directory: module.package_directory.as_deref(),
                    entry: match mode {
                        wire::ProgramInitializerMode::Imported => NamedEntry::Imported,
                        wire::ProgramInitializerMode::Main => NamedEntry::Main,
                        wire::ProgramInitializerMode::MainUnlessSpawning => {
                            NamedEntry::MainUnlessSpawning
                        }
                        wire::ProgramInitializerMode::Script => unreachable!(),
                    },
                },
            };
            let Ok(initializer) = lower_module_initializer(
                &revision.source,
                ModuleInitializerInput {
                    module: &module.module,
                    symbol: &module.symbol,
                    filename: &module.filename,
                    invocation,
                    function_symbols: &BTreeMap::new(),
                    imports,
                    global_layout: &module.global_layout,
                    frame_locals_may_be_written: false,
                },
            ) else {
                continue;
            };
            let namespace = initializer.namespace.clone();
            let document = initializer
                .into_document(imports, &module.global_layout, false)
                .map_err(|error| {
                    format!("initializer publication for {}: {error:?}", module.module)
                })?;
            let [function] = document.ir.functions.as_slice() else {
                return Err("literal initializer unexpectedly publishes callable bodies".into());
            };
            let dominance = validate_function_transport_execution(function)?
                .ok_or("initializer transport lost its local execution frame")?;
            let bytes = rmp_serde::to_vec_named(function).map_err(|error| error.to_string())?;
            let digest = FunctionDigest::of_body(&bytes).to_string();
            let path = store
                .join("module-bodies")
                .join(&digest[..2])
                .join(format!("{digest}.msgpack"));
            write_record_bytes(&path, &bytes).map_err(|error| {
                format!(
                    "initializer body publication for {}: {error}",
                    module.module
                )
            })?;
            let receipt = wire::ProgramInitializerReceipt {
                source_key: input.key.clone(),
                context: module.clone(),
                target_minor: target.minor(),
                target_sys_platform: platform.map(str::to_owned),
                digest,
                size: bytes.len() as u64,
            };
            let (facts, assembly) = literal_assembly(function, &namespace, &dominance)?;
            let facts = (
                0_i64,
                function.ops.len(),
                facts.kinds,
                facts.string_operands,
                assembly,
            );
            let encoded =
                rmp_serde::to_vec_named(&(receipt, facts)).map_err(|error| error.to_string())?;
            let receipt = content_digest(&encoded);
            let path = store
                .join("module-initializers")
                .join(&receipt[..2])
                .join(format!("{receipt}.msgpack"));
            write_record_bytes(&path, &encoded)
                .map_err(|error| format!("initializer receipt for {}: {error}", module.module))?;
            results.push(wire::ProgramInitializerResult {
                module: module.module.clone(),
                source_key: input.key.clone(),
                receipt,
                source_parsed,
            });
        }
        Ok(results)
    }
}
