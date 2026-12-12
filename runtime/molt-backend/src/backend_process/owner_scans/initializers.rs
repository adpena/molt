//! Complete source initializers for the ordinary module-body publisher.

use super::{OwnerSession, activation_key, wire};
use crate::backend_process::input::open_ir_file;
use crate::backend_process::syntax_facts::{is_sha256, text_key, write_record_bytes};
use molt_backend::source_bodies::{
    FixedImportRow, ImportDependencies, ImportHook, ModuleCallableDeclarations, ModuleImportPolicy,
    ModuleInitializer, ModuleInitializerInput, ModuleInitializerPlan, ModuleInvocation, NamedEntry,
    SourceCallableExecutables, SourceOperationFacts, TaskLocal, lower_module_initializer,
    plan_module_initializer,
};
use molt_discovery::TargetMinor;
use molt_discovery::closed_world::program::ProgramSource;
use molt_discovery::module_names::InitializerShape;
use molt_ir::addressed_program::{AddressedProgram, FunctionDigest};
use molt_ir::compiled_declaration::CodeExecutionKind;
use molt_ir::content_digest::bytes_to_lower_hex;
use molt_ir::deterministic_hash::HashMap;
use molt_ir::ir::validate_function_transport_execution;
use molt_ir::tir::dominators::SimpleExecutionDominance;
use molt_ir::{FunctionIR, OpIR, OpKind};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

mod symbols;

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
    declarations: &'a ModuleCallableDeclarations,
}

/// This destination consumes the initializer's original body, so these
/// coordinates never name a different CFG or post-assembly body.
fn initializer_assembly<'a>(
    function: &'a FunctionIR,
    namespace: &str,
    dominance: &SimpleExecutionDominance,
    declarations: &'a ModuleCallableDeclarations,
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
        declarations,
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
                .ok_or("initializer store lost its canonical name")?;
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

pub(super) struct HeldInitializer {
    imports: ImportDependencies,
    pub(super) program: AddressedProgram,
    pub(super) authority: wire::ProgramInitializerReceipt,
}

pub(super) fn publish_body(
    store: &Path,
    digest: FunctionDigest,
    bytes: &[u8],
) -> Result<u64, String> {
    let name = digest.to_string();
    let path = store
        .join("module-bodies")
        .join(&name[..2])
        .join(format!("{name}.msgpack"));
    write_record_bytes(&path, bytes)
        .map_err(|error| format!("initializer body publication: {error}"))?;
    Ok(bytes.len() as u64)
}

/// Record the existing assembly projection over each admitted operation array.
pub(super) fn project_body(
    function: &FunctionIR,
    digest: FunctionDigest,
    initializer: Option<(&str, &SimpleExecutionDominance, &ModuleCallableDeclarations)>,
    header: Option<&FunctionIR>,
) -> Result<wire::ProgramInitializerBody, String> {
    let count = function.ops.len();
    let encoded = if let Some((namespace, dominance, declarations)) = initializer {
        let (facts, assembly) = initializer_assembly(function, namespace, dominance, declarations)?;
        rmp_serde::to_vec_named(&(
            (0_i64, count, facts.kinds, facts.string_operands, assembly),
            header,
        ))
    } else {
        let mut facts = SourceOperationFacts::default();
        for (index, operation) in function.ops.iter().enumerate() {
            facts.observe(index, operation);
        }
        rmp_serde::to_vec_named(&((0_i64, count, facts.kinds, facts.string_operands), header))
    }
    .map_err(|error| error.to_string())?;
    Ok(wire::ProgramInitializerBody {
        digest: digest.to_string(),
        assembly: bytes_to_lower_hex(&encoded),
        wire_size: None,
    })
}

pub(super) struct PendingInitializer {
    authority: wire::ProgramInitializerReceipt,
    plan: ModuleInitializerPlan,
}

impl PendingInitializer {
    fn project(&self, source_parsed: bool) -> wire::ProgramInitializerResult {
        let slots = self
            .plan
            .requested_bodies()
            .map(|row| {
                let key = row.source;
                wire::ProgramInitializerCallableSlot {
                    source: wire::SourceKey {
                        line: key.line,
                        col: key.col,
                        end_line: key.end_line,
                        end_col: key.end_col,
                        kind: key.kind.to_owned(),
                    },
                    symbol: row.contract.symbol.clone(),
                    qualname: row.qualname.clone(),
                    class_name: row.class_name.clone(),
                    execution: match row.contract.execution {
                        CodeExecutionKind::Direct => {
                            wire::ProgramInitializerCallableExecution::Sync
                        }
                        CodeExecutionKind::Generator => {
                            wire::ProgramInitializerCallableExecution::Gen
                        }
                        CodeExecutionKind::Coroutine => {
                            wire::ProgramInitializerCallableExecution::Async
                        }
                        CodeExecutionKind::AsyncGenerator => {
                            wire::ProgramInitializerCallableExecution::Asyncgen
                        }
                    },
                    parameters: row.contract.parameters.clone(),
                    locals: row.variables.clone(),
                    cells: row.cells.clone(),
                    free: row.free.clone(),
                    first_line: row.contract.first_line,
                    exposed_frame_locals: row.contract.frame_locals_exposed,
                    refusal: format!("{:?}", row.refusal),
                }
            })
            .collect();
        wire::ProgramInitializerResult {
            publication: self.authority.clone(),
            bodies: Vec::new(),
            source_parsed,
            pending_callables: Some(wire::ProgramInitializerPendingCallables {
                module_import_names: self
                    .plan
                    .module_import_names()
                    .iter()
                    .map(ToString::to_string)
                    .collect(),
                slots,
            }),
        }
    }

    fn complete(
        &self,
        source: &ProgramSource,
        request: &wire::ProgramInitializerCallableSupply,
    ) -> Result<ModuleInitializer, String> {
        let mut line_tables = BTreeMap::new();
        let mut task_locals = BTreeMap::new();
        for row in &request.locations {
            let key = activation_key(&row.source).ok_or("invalid callable location owner")?;
            if line_tables.insert(key, row.table.clone()).is_some() {
                return Err("duplicate callable location owner".into());
            }
            if let Some(slots) = &row.task_locals {
                task_locals.insert(
                    key,
                    slots
                        .iter()
                        .map(|slot| TaskLocal {
                            name: slot.name.clone(),
                            offset: slot.offset,
                            cell: slot.cell,
                        })
                        .collect(),
                );
            }
        }
        let expected = FunctionDigest::parse_concatenated_hex(&request.function_digests)?;
        let mut handle = open_ir_file(&request.lease_path)
            .map_err(|error| format!("cannot open callable body lease: {error}"))?;
        let fragment = AddressedProgram::from_msgpack_reader(&mut handle)?;
        if fragment.digests() != expected {
            return Err("callable body lease does not match the declared digests".into());
        }
        self.plan
            .finish_retained(SourceCallableExecutables {
                source,
                fragment,
                line_tables,
                task_locals,
            })
            .map_err(|error| format!("cannot resolve initializer callable owners: {error:?}"))
    }
}

pub(super) fn fixed_imports(
    rows: &[wire::ProgramFixedImport],
) -> Result<BTreeMap<&str, FixedImportRow>, String> {
    let mut fixed_rows = BTreeMap::new();
    for row in rows {
        let lane = if row.probe_fromlist {
            FixedImportRow::MayExposePath
        } else {
            FixedImportRow::NoPath
        };
        if row.name.is_empty() || fixed_rows.insert(row.name.as_str(), lane).is_some() {
            return Err("invalid fixed import in initializer request".into());
        }
    }
    Ok(fixed_rows)
}

impl super::LoweringSource {
    pub(super) fn import_hook(&self, hook: wire::ProgramImportHook) -> ImportHook {
        match hook {
            wire::ProgramImportHook::Canonical
                if matches!(
                    self.namespace.initializer_builtin_writes,
                    super::InitializerBuiltinWrites::Names(_)
                ) =>
            {
                ImportHook::Canonical
            }
            _ => ImportHook::ObserveFrame,
        }
    }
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
        if request.hold_for_link && !cfg!(feature = "native-backend") {
            return Err("this compiler cannot hold an initializer for linking".into());
        }
        let store = Path::new(&request.store);
        if !store.is_absolute() {
            return Err("initializer store requires an absolute path".into());
        }
        let materialize = if let Some(text) = request.materialize.as_deref() {
            let digests = FunctionDigest::parse_concatenated_hex(text)?;
            let [digest] = digests.as_slice() else {
                return Err("materialization requires one exact body digest".into());
            };
            Some(*digest)
        } else {
            None
        };
        if materialize.is_some() && (request.hold_for_link || request.modules.len() != 1) {
            return Err("materialization requires one initializer source and no link hold".into());
        }
        let request_callables = request.request_callables.unwrap_or(false);
        if request_callables && materialize.is_some() {
            return Err("a callable body request cannot materialize an existing body".into());
        }
        let mut names = BTreeSet::new();
        let mut pending = BTreeSet::new();
        let mut new_plans = Vec::new();
        let mut results = Vec::with_capacity(request.modules.len());
        let mut candidates = Vec::new();
        let fixed_rows = fixed_imports(&request.fixed_imports)?;
        for row in &request.modules {
            let module = &row.context;
            let input = &row.source;
            if !names.insert(module.module.clone())
                || !is_sha256(&input.key)
                || !input.support_roots.is_empty()
                || input
                    .text
                    .as_ref()
                    .is_some_and(|text| text_key(text) != input.key)
            {
                return Err(format!("invalid initializer source for {}", module.module));
            }
            let authority = wire::ProgramInitializerReceipt {
                source_key: input.key.clone(),
                context: module.clone(),
                target_minor: target.minor(),
                target_sys_platform: platform.map(str::to_owned),
            };
            let selected = self.lowering_source(&module.module, input, target)?;
            let source_parsed = selected.parsed;
            let imports = ModuleImportPolicy {
                fixed_rows: &fixed_rows,
                hook: selected.import_hook(module.import_hook),
            };
            let completion = if let Some(supply) = &row.callable_supply {
                if request_callables || materialize.is_some() {
                    return Err("callable supply is only valid in an initializer completion".into());
                }
                let Some(plan) = self.pending_initializers.get(&module.module) else {
                    return Err("callable supply has no retained initializer".into());
                };
                if plan.authority != authority
                    || plan.plan.import_dependencies().check(imports).is_err()
                {
                    return Err(
                        "callable supply does not match the pending initializer revision".into(),
                    );
                }
                Some((plan, supply))
            } else {
                None
            };
            let source = selected.source;
            let shape = source.initializer_shape();
            if shape == InitializerShape::Unsupported {
                if completion.is_some() {
                    return Err("callable supply names a refused initializer".into());
                }
                continue;
            }
            if let Some(digest) = materialize
                && let Some(held) = self.held_initializers.get(&module.module)
                && held.authority == authority
                && held.imports.check(imports).is_ok()
                && held.program.ships(&digest)
            {
                let bytes = held.program.encode_compiler_body(&digest)?;
                results.push(wire::ProgramInitializerResult {
                    publication: authority,
                    bodies: vec![wire::ProgramInitializerBody {
                        digest: digest.to_string(),
                        assembly: String::new(),
                        wire_size: Some(publish_body(store, digest, &bytes)?),
                    }],
                    source_parsed,
                    pending_callables: None,
                });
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
            let frame_locals_may_be_written =
                module.frame_locals == wire::ProgramFrameLocals::MayWrite;
            let mut initializer = if let Some((planned, supply)) = completion {
                planned.complete(&source, supply)?
            } else {
                if let Some(prior) = self.pending_initializers.get(&module.module)
                    && prior.authority == authority
                    && prior.plan.import_dependencies().check(imports).is_ok()
                {
                    if request_callables {
                        pending.insert(module.module.clone());
                        results.push(prior.project(source_parsed));
                        continue;
                    }
                    if materialize.is_none() {
                        // The supplier cannot produce a requested body. Withdraw
                        // this exact plan and let the ordinary source owner act.
                        continue;
                    }
                }
                let Some(symbols) = symbols::reserve(&source, &module.function_prefix) else {
                    continue;
                };
                let code_symbols = symbols
                    .iter()
                    .map(|(site, symbol)| (*site, symbol.as_str()))
                    .collect();
                let lowering = ModuleInitializerInput {
                    module: &module.module,
                    symbol: &module.symbol,
                    filename: &module.filename,
                    invocation,
                    code_symbols: &code_symbols,
                    imports,
                    global_layout: &module.global_layout,
                    frame_locals_may_be_written,
                };
                if request_callables && shape == InitializerShape::Ordered {
                    let Ok(plan) = plan_module_initializer(source.clone(), lowering) else {
                        continue;
                    };
                    if plan.requested_bodies().next().is_some() {
                        pending.insert(module.module.clone());
                        let plan = PendingInitializer { authority, plan };
                        results.push(plan.project(source_parsed));
                        new_plans.push(plan);
                        continue;
                    }
                    plan.finish(None)
                        .map_err(|error| format!("empty initializer plan: {error:?}"))?
                } else {
                    let Ok(initializer) = lower_module_initializer(&source, lowering) else {
                        continue;
                    };
                    initializer
                }
            };
            let namespace = initializer.namespace.clone();
            let declarations = std::mem::take(&mut initializer.callable_declarations);
            let (document, dependencies) = initializer
                .into_document(imports, &module.global_layout, frame_locals_may_be_written)
                .map_err(|error| {
                    format!("initializer publication for {}: {error:?}", module.module)
                })?;
            let project = |function: &FunctionIR,
                           digest: FunctionDigest,
                           dominance: Option<&SimpleExecutionDominance>,
                           header: Option<&FunctionIR>| {
                let initializer = if function.name == module.symbol {
                    Some((
                        namespace.as_str(),
                        dominance.ok_or("initializer lost its local execution frame")?,
                        &declarations,
                    ))
                } else {
                    None
                };
                project_body(function, digest, initializer, header)
            };
            let (program, bodies) = if request.hold_for_link {
                let (program, bodies) = AddressedProgram::from_compiler_document_projected(
                    document,
                    |function, header, digest, dominance| {
                        project(function, digest, dominance, Some(header))
                    },
                )?;
                (Some(program), bodies)
            } else {
                let mut bodies = Vec::with_capacity(document.ir.functions.len());
                for function in &document.ir.functions {
                    let dominance = validate_function_transport_execution(function)?;
                    let bytes =
                        rmp_serde::to_vec_named(function).map_err(|error| error.to_string())?;
                    let digest = FunctionDigest::of_body(&bytes);
                    let body = if let Some(required) = materialize {
                        if required != digest {
                            continue;
                        }
                        wire::ProgramInitializerBody {
                            digest: digest.to_string(),
                            assembly: String::new(),
                            wire_size: None,
                        }
                    } else {
                        project(function, digest, dominance.as_ref(), None)?
                    };
                    bodies.push(wire::ProgramInitializerBody {
                        wire_size: Some(publish_body(store, digest, &bytes)?),
                        ..body
                    });
                }
                if materialize.is_some() && bodies.is_empty() {
                    return Err("requested body no longer belongs to the exact module".into());
                }
                (None, bodies)
            };
            if let Some(program) = program {
                candidates.push(HeldInitializer {
                    imports: dependencies,
                    program,
                    authority: authority.clone(),
                });
            }
            results.push(wire::ProgramInitializerResult {
                publication: authority,
                bodies,
                source_parsed,
                pending_callables: None,
            });
        }
        names.retain(|name| !pending.contains(name));
        if request.hold_for_link {
            self.replace_initializers(&names, candidates)?;
        }
        if materialize.is_none() {
            self.pending_initializers
                .retain(|name, _| !names.contains(name));
            self.pending_initializers.extend(
                new_plans
                    .into_iter()
                    .map(|plan| (plan.authority.context.module.clone(), plan)),
            );
        }
        Ok(results)
    }
}

#[cfg(all(test, feature = "native-backend"))]
mod tests {
    use super::*;

    fn initializer(module: &str, source: &str) -> wire::ProgramInitializer {
        wire::ProgramInitializer {
            source: wire::SyntaxFactsSource {
                key: text_key(source),
                path: None,
                text: Some(source.to_owned()),
                package: None,
                support_roots: Vec::new(),
            },
            callable_supply: None,
            context: wire::ProgramInitializerContext {
                module: module.to_owned(),
                symbol: format!("pyinit.{module}"),
                function_prefix: format!("py.{module}."),
                filename: format!("{module}.py"),
                mode: wire::ProgramInitializerMode::Imported,
                package_directory: None,
                global_layout: vec!["value".to_owned()],
                import_hook: wire::ProgramImportHook::ObserveFrame,
                frame_locals: wire::ProgramFrameLocals::MayWrite,
            },
        }
    }

    #[test]
    fn held_callable_tracks_frame_writers_and_import_decisions() {
        let mut owners = OwnerSession::default();
        let mut row = initializer(
            "provider",
            "def advance(value):\n    import objects\n    return value + 1\n",
        );
        assert_eq!(
            molt_discovery::closed_world::program::ProgramSource::parse(
                row.source.text.as_deref().unwrap(),
                TargetMinor::Py315,
            )
            .unwrap()
            .initializer_shape(),
            InitializerShape::Ordered,
        );
        row.context.import_hook = wire::ProgramImportHook::Canonical;
        row.context.frame_locals = wire::ProgramFrameLocals::Stable;
        let mut request = wire::ProgramInitializers {
            fixed_imports: Vec::new(),
            store: std::env::temp_dir().to_str().unwrap().to_owned(),
            modules: vec![row],
            hold_for_link: true,
            request_callables: None,
            materialize: None,
        };

        let callable = |owners: &mut OwnerSession, request: &wire::ProgramInitializers| {
            let results = owners
                .publish_initializers(TargetMinor::Py315, None, Some(request))
                .unwrap();
            let [initializer] = results.as_slice() else {
                panic!("expected exactly one initializer")
            };
            let [_, callable] = initializer.bodies.as_slice() else {
                panic!("expected one callable in the ordered initializer")
            };
            let digest = FunctionDigest::parse_concatenated_hex(&callable.digest).unwrap()[0];
            let bytes = owners.held_initializers["provider"]
                .program
                .encode_compiler_body(&digest)
                .unwrap();
            let body: FunctionIR = rmp_serde::from_slice(&bytes).unwrap();
            assert_eq!(body.name, "py.provider.advance");
            (digest, body)
        };

        let (stable_digest, stable) = callable(&mut owners, &request);
        assert!(!stable.frame_locals_exposed);
        assert!(stable.ops.iter().all(|op| op.kind != OpKind::FrameHomeLoad));

        // Only the closed graph's writer premise changed, not this file or
        // the function's signature. The held stable body cannot be linked.
        request.modules[0].context.frame_locals = wire::ProgramFrameLocals::MayWrite;
        let (writable_digest, writable) = callable(&mut owners, &request);
        assert_ne!(stable_digest, writable_digest);
        assert!(writable.frame_locals_exposed);
        assert!(
            writable
                .ops
                .iter()
                .any(|op| op.kind == OpKind::FrameHomeLoad)
        );
        assert!(!owners.holds_initializer(&stable_digest));

        request.modules[0].context.frame_locals = wire::ProgramFrameLocals::Stable;
        let (restored_digest, _) = callable(&mut owners, &request);
        assert_eq!(restored_digest, stable_digest);
        assert!(!owners.holds_initializer(&writable_digest));

        request.fixed_imports.push(wire::ProgramFixedImport {
            name: "objects".into(),
            probe_fromlist: false,
        });
        let (fixed_digest, fixed) = callable(&mut owners, &request);
        assert_ne!(fixed_digest, stable_digest);
        assert!(
            fixed
                .ops
                .iter()
                .any(|op| op.kind == OpKind::ModuleImportClosed)
        );
        assert!(!owners.holds_initializer(&stable_digest));
        request.fixed_imports.clear();
        request.materialize = Some(fixed_digest.to_string());
        request.hold_for_link = false;
        assert!(
            owners
                .publish_initializers(TargetMinor::Py315, None, Some(&request))
                .is_err()
        );
        request.materialize = None;
        request.hold_for_link = true;
        assert_eq!(callable(&mut owners, &request).0, stable_digest);
        assert!(!owners.holds_initializer(&fixed_digest));
    }

    #[test]
    fn a_refused_callable_supply_cannot_withdraw_the_pending_source() {
        let mut owners = OwnerSession::default();
        let target = TargetMinor::Py315;
        let row = initializer(
            "provider",
            "import objects\nclass Owner:\n    def choose(self, value):\n        match value:\n            case _:\n                return objects.find(value)\n",
        );
        let mut request = wire::ProgramInitializers {
            fixed_imports: Vec::new(),
            store: std::env::temp_dir().to_str().unwrap().to_owned(),
            modules: vec![row],
            hold_for_link: false,
            request_callables: Some(true),
            materialize: None,
        };
        let first = owners
            .publish_initializers(target, None, Some(&request))
            .unwrap();
        let [first] = first.as_slice() else {
            panic!("expected one planned initializer");
        };
        assert!(first.bodies.is_empty());
        let pending = first.pending_callables.as_ref().unwrap();
        assert_eq!(pending.module_import_names, ["objects"]);
        assert_eq!(pending.slots.len(), 1);
        assert_eq!(pending.slots[0].symbol, "py.provider.Owner_choose");
        assert!(owners.held_initializers.is_empty());

        let prior = request.modules[0].clone();
        request.modules[0].context.filename = "unexpected.py".to_owned();
        request.modules[0].callable_supply = Some(wire::ProgramInitializerCallableSupply {
            lease_path: "/foreign/methods.msgpack".to_owned(),
            function_digests: String::new(),
            locations: Vec::new(),
        });
        request.request_callables = None;
        assert!(matches!(
            owners.publish_initializers(target, None, Some(&request)),
            Err(error) if error.contains("does not match the pending initializer revision")
        ));
        assert_eq!(
            owners.pending_initializers["provider"].authority,
            first.publication,
        );
        assert!(owners.held_initializers.is_empty());

        request.modules[0].context = prior.context.clone();
        request.modules[0]
            .callable_supply
            .as_mut()
            .unwrap()
            .function_digests = "bad digest".into();
        assert!(
            owners
                .publish_initializers(target, None, Some(&request))
                .is_err()
        );
        assert_eq!(
            owners.pending_initializers["provider"].authority,
            first.publication
        );
        assert!(owners.held_initializers.is_empty());

        request.modules[0] = prior.clone();
        request.request_callables = Some(true);
        let retry = owners
            .publish_initializers(target, None, Some(&request))
            .unwrap();
        assert_eq!(retry[0].publication, first.publication);
        assert_eq!(retry[0].pending_callables, first.pending_callables);
        assert!(!retry[0].source_parsed);

        request.modules[0] = prior;
        request.request_callables = None;
        assert!(
            owners
                .publish_initializers(target, None, Some(&request))
                .unwrap()
                .is_empty(),
            "a declined method body must hand the module back without partial publication",
        );
        assert!(owners.pending_initializers.is_empty());
        assert!(owners.held_initializers.is_empty());
    }

    #[test]
    fn a_rejected_initializer_batch_leaves_the_published_revision_available() {
        let mut owners = OwnerSession::default();
        let mut request = wire::ProgramRevisionRequest {
            callables: None,
            operation: 1,
            revision: 1,
            previous: None,
            target_minor: 15,
            target_sys_platform: None,
            changed: Vec::new(),
            withdrawn: Vec::new(),
            entries: Vec::new(),
            application_entries: None,
            lowering: None,
            projections: None,
            splices: None,
            initializers: Some(wire::ProgramInitializers {
                fixed_imports: Vec::new(),
                store: std::env::temp_dir().to_str().unwrap().to_owned(),
                modules: vec![initializer("provider", "value = 7\n")],
                hold_for_link: true,
                request_callables: None,
                materialize: None,
            }),
        };
        let prior = owners.settle_program(&request).unwrap();
        let previous_digest =
            FunctionDigest::parse_concatenated_hex(&prior.initializers[0].bodies[0].digest)
                .unwrap()[0];

        let mut invalid = initializer("invalid", "value = 9\n");
        invalid.source.key.clear();
        request.revision = 2;
        request.previous = Some(1);
        request.initializers.as_mut().unwrap().modules =
            vec![initializer("provider", "value = 8\n"), invalid];
        assert!(matches!(
            owners.settle_program(&request),
            Err(error) if error == "invalid initializer source for invalid"
        ));
        assert!(owners.holds_initializer(&previous_digest));

        request.initializers.as_mut().unwrap().modules.pop();
        let replacement = owners.settle_program(&request).unwrap();
        let replaced_digest =
            FunctionDigest::parse_concatenated_hex(&replacement.initializers[0].bodies[0].digest)
                .unwrap()[0];
        assert_ne!(previous_digest, replaced_digest);
        assert!(!owners.holds_initializer(&previous_digest));
        assert!(owners.holds_initializer(&replaced_digest));

        request.revision = 3;
        request.previous = Some(2);
        // Reject a contradictory layout even when the source is unchanged.
        let provider = &mut request.initializers.as_mut().unwrap().modules[0];
        provider.context.global_layout.push("value".into());
        let withdrawal = owners.settle_program(&request).unwrap();
        assert!(withdrawal.initializers.is_empty());
        assert!(!owners.holds_initializer(&replaced_digest));
    }
}
