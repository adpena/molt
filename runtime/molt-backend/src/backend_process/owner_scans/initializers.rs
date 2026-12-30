//! Complete source initializers for the ordinary module-body publisher.

use super::{OwnerSession, source_bodies::refusal_kind, wire};
use crate::backend_process::syntax_facts::{is_sha256, text_key, write_record_bytes};
use molt_backend::source_bodies::{
    FixedImportRow, ImportDependencies, ImportHook, ModuleCallableDeclarations, ModuleEntry,
    ModuleImportPolicy, ModuleInitializerInput, SourceOperationFacts, lower_module_initializer,
    reserve_code_symbols,
};
use molt_discovery::TargetMinor;
use molt_discovery::tree::Tree;
use molt_ir::addressed_program::{AddressedProgram, FunctionDigest};
use molt_ir::content_digest::bytes_to_lower_hex;
use molt_ir::ir::validate_function_transport_execution;
use molt_ir::tir::dominators::{SimpleExecutionDominance, SimpleProgramPoint};
use molt_ir::tir::simple_def_use::{SimpleDefinitionFacts, SimpleDefinitionSite};
use molt_ir::{FunctionIR, OpIR, OpKind};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

/// The proven own-namespace deletes of a context, as statement keys.
pub(super) fn own_namespace_deletes(
    module: &wire::ProgramInitializerContext,
) -> Result<Vec<molt_discovery::SourceKey>, String> {
    module
        .own_namespace_deletes
        .iter()
        .map(|key| {
            molt_discovery::SourceKind::from_name(&key.kind)
                .filter(|kind| *kind == molt_discovery::SourceKind::Expr)
                .map(|kind| molt_discovery::SourceKey {
                    line: key.line,
                    col: key.col,
                    end_line: key.end_line,
                    end_col: key.end_col,
                    kind,
                })
                .ok_or_else(|| format!("invalid own-namespace delete in {}", module.module))
        })
        .collect()
}

pub(super) fn lowering_input<'a>(
    module: &'a wire::ProgramInitializerContext,
    code_symbols: &'a std::collections::BTreeMap<molt_backend::source_bodies::CodeSite, &'a str>,
    imports: ModuleImportPolicy<'a>,
    target_sys_platform: Option<&'a str>,
    own_namespace_deletes: &'a [molt_discovery::SourceKey],
    pinned_classes: &'a [(
        molt_discovery::NodeId,
        molt_discovery::pinned_class::PinnedClass,
    )],
) -> ModuleInitializerInput<'a> {
    let entry = match module.mode {
        wire::ProgramInitializerMode::Imported => ModuleEntry::Imported,
        wire::ProgramInitializerMode::Main => ModuleEntry::Main,
        wire::ProgramInitializerMode::MainUnlessSpawning => ModuleEntry::MainUnlessSpawning,
    };

    ModuleInitializerInput {
        target_sys_platform,
        module: &module.module,
        symbol: &module.symbol,
        filename: &module.filename,
        entry,
        code_symbols,
        imports,
        global_layout: &module.global_layout,
        frame_locals_may_be_written: module.frame_locals == wire::ProgramFrameLocals::MayWrite,
        own_namespace_deletes,
        pinned_classes,
    }
}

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
    deletes: BTreeSet<&'a str>,
    open_write: Option<wire::OpenNamespaceWrite>,
    declarations: &'a ModuleCallableDeclarations,
}

#[derive(Clone, Copy)]
enum NamespaceWrite {
    Store,
    Delete,
    ImportAll,
}

/// Classify the operation by its generated effect, then prove the receiver.
/// An arbitrary item write need not affect the current module at all.
fn namespace_write(
    op: &OpIR,
    namespace: &str,
    producer: impl Fn(&str) -> bool,
) -> Option<NamespaceWrite> {
    use molt_ir::runtime_calls::RuntimeCall;
    use molt_ir::tir::op_kinds_generated::{
        ModuleSlotAccessRole, OperandOwnership, RuntimeArgumentRule, kind_to_opcode_table,
        opcode_module_slot_access_role_table, opcode_operand_ownership_table,
        opcode_runtime_argument_rule_table,
    };
    if op.kind == OpKind::ModuleImportStar {
        return Some(NamespaceWrite::ImportAll);
    }
    let opcode = RuntimeCall::from_op(op.kind)
        .map(RuntimeCall::effect_opcode)
        .or_else(|| kind_to_opcode_table(op.kind))?;
    let receiver = op.args.as_deref().and_then(|args| args.first());
    match opcode_module_slot_access_role_table(opcode) {
        ModuleSlotAccessRole::WildcardModuleDict => Some(NamespaceWrite::Delete),
        ModuleSlotAccessRole::KeyedAttr => (receiver.is_some_and(|name| name == namespace)
            && opcode_operand_ownership_table(opcode, 2) == OperandOwnership::ContainerAbsorb)
            .then_some(NamespaceWrite::Store),
        ModuleSlotAccessRole::None => {
            let effect = match opcode_runtime_argument_rule_table(opcode) {
                RuntimeArgumentRule::WriteItem => NamespaceWrite::Store,
                RuntimeArgumentRule::DeleteItem => NamespaceWrite::Delete,
                RuntimeArgumentRule::None
                | RuntimeArgumentRule::DelAttr
                | RuntimeArgumentRule::GetAttr
                | RuntimeArgumentRule::ReadItem
                | RuntimeArgumentRule::SetAttr
                | RuntimeArgumentRule::Unary => return None,
            };
            receiver
                .is_some_and(|name| producer(name))
                .then_some(effect)
        }
    }
}

pub(super) struct InitializerContext<'a> {
    namespace: &'a str,
    dominance: &'a SimpleExecutionDominance,
    declarations: &'a ModuleCallableDeclarations,
    tree: &'a molt_discovery::Tree,
}

/// This destination consumes the initializer's original body, so these
/// coordinates never name a different CFG or post-assembly body.
fn initializer_assembly<'a>(
    function: &'a FunctionIR,
    context: InitializerContext<'a>,
) -> Result<(SourceOperationFacts, InitializerAssembly<'a>), String> {
    let InitializerContext { namespace, .. } = context;
    let ops = &function.ops;
    let module_object_index = ops
        .iter()
        .position(|op| op.kind == OpKind::ModuleNew && op.out.as_deref() == Some(namespace))
        .ok_or("initializer lost its owning module object")?;
    let mut assembly = InitializerAssembly {
        module_object_index,
        stores: Vec::new(),
        deletes: BTreeSet::new(),
        open_write: None,
        declarations: context.declarations,
    };
    let mut facts = SourceOperationFacts::default();
    visit_writes(
        function,
        context,
        |index, op| facts.observe(index, op),
        |effect| match effect {
            Effect::Store(store) => assembly.stores.push(store),
            Effect::Delete(name, ..) => {
                assembly.deletes.insert(name);
            }
            Effect::Open(reason) => assembly.open_write = Some(reason),
        },
    )?;
    Ok((facts, assembly))
}

enum Effect<'a> {
    Store(InitializerStore<'a>),
    Delete(&'a str, usize, bool),
    Open(wire::OpenNamespaceWrite),
}

fn visit_writes<'a>(
    function: &'a FunctionIR,
    context: InitializerContext<'a>,
    mut observe: impl FnMut(usize, &'a OpIR),
    mut write: impl FnMut(Effect<'a>),
) -> Result<(), String> {
    let InitializerContext {
        namespace,
        dominance,
        tree,
        ..
    } = context;
    let ops = &function.ops;
    let normal_returns: Vec<_> = ops
        .iter()
        .enumerate()
        .filter(|(index, op)| {
            op.kind == OpKind::RetVoid && !op.unwind && dominance.operation_is_reachable(*index)
        })
        .map(|(index, _)| index)
        .collect();
    let definitions = SimpleDefinitionFacts::compute(&function.params, ops);
    for (index, op) in ops.iter().enumerate() {
        observe(index, op);
        let producer = |name: &str| {
            let site = definitions.unique_definition(name)?;
            let SimpleDefinitionSite::Operation(at) = site else {
                return None;
            };
            dominance
                .definition_available(site, SimpleProgramPoint::Before(index))
                .then(|| &ops[at])
        };
        let literal = |key: &str| {
            producer(key)
                .filter(|op| op.kind == OpKind::ConstStr)?
                .s_value
                .as_deref()
        };
        let Some(kind) = namespace_write(op, namespace, |receiver| {
            use molt_ir::runtime_fn_generated::RuntimeFn;
            producer(receiver).is_some_and(|source| {
                source.kind == OpKind::Call
                    && source.s_value.as_deref().and_then(RuntimeFn::from_symbol)
                        == Some(RuntimeFn::GlobalsBuiltin)
            })
        }) else {
            continue;
        };
        let unconditional = |name: &str| {
            // A handler may swallow a failed write. Require the
            // successful continuation on every normal exit.
            let completed = if ops
                .get(index + 1)
                .is_some_and(|next| next.kind == OpKind::CheckException)
            {
                index + 1
            } else {
                index
            };
            // A nested writer can run after this initializer returns.
            !tree.may_write_global_from_child(name)
                && !normal_returns.is_empty()
                && dominance.operation_runs_at_most_once(index)
                && normal_returns.iter().all(|&ret| {
                    dominance.definition_available(
                        SimpleDefinitionSite::Operation(completed),
                        SimpleProgramPoint::Before(ret),
                    )
                })
        };
        match (kind, op.args.as_deref()) {
            (NamespaceWrite::ImportAll, Some([_, target])) if target == namespace => {
                write(Effect::Open(wire::OpenNamespaceWrite::ImportAll));
            }
            (NamespaceWrite::Delete, Some([_, key])) => {
                // The tolerant delete of globals().pop uses the current
                // frame's globals, represented by a None receiver.
                if let Some(name) = literal(key) {
                    write(Effect::Delete(name, index, unconditional(name)));
                } else {
                    write(Effect::Open(wire::OpenNamespaceWrite::ComputedDelete));
                }
            }
            (NamespaceWrite::Store, Some([_, key, value])) => {
                let Some(name) = literal(key) else {
                    write(Effect::Open(wire::OpenNamespaceWrite::ComputedStore));
                    continue;
                };
                write(Effect::Store(InitializerStore {
                    index,
                    name,
                    value,
                    source_line: op.source_line,
                    unconditional: unconditional(name),
                    producer: producer(value),
                }));
            }
            (NamespaceWrite::ImportAll, _) => {
                return Err("initializer lost its star-import destination".into());
            }
            (NamespaceWrite::Delete, _) => {
                return Err("initializer lost its deletion operands".into());
            }
            (NamespaceWrite::Store, _) => return Err("initializer lost its store operands".into()),
        }
    }
    Ok(())
}

mod entry;
#[cfg(test)]
pub(super) use entry::Decision;
pub(super) use entry::{EntryBindings, entry_bindings};

#[derive(Clone)]
pub(super) struct ImportInputs {
    pub(super) hook: ImportHook,
    pub(super) fixed: Arc<[wire::ProgramFixedImport]>,
}

impl ImportInputs {
    pub(super) fn matches(&self, hook: ImportHook, fixed: &[wire::ProgramFixedImport]) -> bool {
        self.hook == hook && self.fixed.as_ref() == fixed
    }
}

#[derive(Clone)]
pub(super) enum InitializerOutcome {
    Published(Arc<PublishedInitializer>),
    Refused(
        Arc<wire::ProgramInitializerReceipt>,
        ImportInputs,
        wire::ProgramModuleRefusal,
    ),
}

pub(super) struct PublishedInitializer {
    imports: ImportDependencies,
    program: AddressedProgram,
    pub(super) authority: wire::ProgramInitializerReceipt,
    bodies: Vec<wire::ProgramInitializerBody>,
}

/// Link admission consumes the operation's digests independently of
/// the parsed generation that issued them.
pub(super) struct HeldInitializer {
    pub(super) program: AddressedProgram,
    pub(super) publication: Arc<PublishedInitializer>,
}

impl PublishedInitializer {
    fn issue(self: &Arc<Self>) -> Result<HeldInitializer, String> {
        Ok(HeldInitializer {
            program: self.program.share_compiler_fragment()?,
            publication: Arc::clone(self),
        })
    }

    fn admits(
        &self,
        authority: &wire::ProgramInitializerReceipt,
        imports: ModuleImportPolicy<'_>,
    ) -> bool {
        self.authority == *authority && self.imports.check(imports).is_ok()
    }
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
    initializer: Option<InitializerContext<'_>>,
    header: Option<&FunctionIR>,
) -> Result<wire::ProgramInitializerBody, String> {
    let count = function.ops.len();
    let encoded = if let Some(context) = initializer {
        let (facts, assembly) = initializer_assembly(function, context)?;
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
        let mut names = BTreeSet::new();
        let mut results = Vec::with_capacity(request.modules.len());
        let mut candidates = Vec::new();
        let fixed_rows = fixed_imports(&request.fixed_imports)?;
        let fixed: Arc<[_]> = request.fixed_imports.clone().into();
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
            let source = selected.source;
            if let Some(digest) = materialize
                && let Some(held) = self.held_initializers.get(&module.module)
                && held.publication.admits(&authority, imports)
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
                    refusal: None,
                });
                continue;
            }
            if request.hold_for_link {
                let prior = selected
                    .products
                    .initializer
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                match prior {
                    Some(InitializerOutcome::Published(prior))
                        if prior.admits(&authority, imports) =>
                    {
                        candidates.push(prior.issue()?);
                        results.push(wire::ProgramInitializerResult {
                            publication: authority,
                            bodies: prior.bodies.clone(),
                            source_parsed,
                            refusal: None,
                        });
                        continue;
                    }
                    Some(InitializerOutcome::Refused(previous, policy, refusal))
                        if *previous == authority && policy.matches(imports.hook, &fixed) =>
                    {
                        results.push(wire::ProgramInitializerResult {
                            publication: authority,
                            bodies: Vec::new(),
                            source_parsed,
                            refusal: Some(refusal),
                        });
                        continue;
                    }
                    _ => {}
                }
            }
            let frame_locals_may_be_written =
                module.frame_locals == wire::ProgramFrameLocals::MayWrite;
            // The lowering's typed result is the only eligibility test: a
            // refused module reports all sites and keeps its
            // transitional lowering.
            let lowered = match reserve_code_symbols(&source, &module.function_prefix) {
                None => Err(super::source_bodies::module_refusal(
                    &source,
                    wire::BodyRefusalKind::SymbolReservation,
                )),
                Some(symbols) => {
                    let code_symbols = symbols
                        .iter()
                        .map(|(site, symbol)| (*site, symbol.as_str()))
                        .collect();
                    let deletes = own_namespace_deletes(module)?;
                    let lowering = lowering_input(
                        module,
                        &code_symbols,
                        imports,
                        platform,
                        &deletes,
                        &selected.pinned_classes,
                    );
                    lower_module_initializer(&source, lowering).map_err(|refusal| {
                        wire::ProgramModuleRefusal {
                            reason: refusal_kind(refusal.reason),
                            line: refusal.line,
                            sites: super::source_bodies::lowering_sites(&source, &refusal),
                        }
                    })
                }
            };
            // The declaration set alone cannot establish a final public binding
            // after decorators, deletion or rebinding. Keep the binding owner.
            let lowered = lowered.and_then(|initializer| {
                if module.requires_app_bindings && initializer.has_callable_declarations() {
                    Err(super::source_bodies::module_refusal(
                        &source,
                        wire::BodyRefusalKind::AppCallableBindings,
                    ))
                } else {
                    Ok(initializer)
                }
            });
            let mut initializer = match lowered {
                Ok(initializer) => initializer,
                Err(refusal) => {
                    // The transitional lowering creates its own class. The
                    // program would then hold two classes with one name.
                    if let Some((_, class)) = selected.pinned_classes.first() {
                        let tree = source.tree();
                        let construct = tree
                            .walk(Tree::ROOT)
                            .into_iter()
                            .filter(|&id| tree.node(id).is_stmt())
                            .map(|id| tree.source_key(id))
                            .rfind(|key| key.line == refusal.line)
                            .map_or("the module body".to_owned(), |key| {
                                format!("{:?}", key.kind)
                            });
                        return Err(format!(
                            "module {}, line {}: {construct} is refused ({:?}). The runtime \
                             supplies {:?} to this module, so it has no other lowering",
                            module.module, refusal.line, refusal.reason, class.class
                        ));
                    }
                    if request.hold_for_link {
                        *selected
                            .products
                            .initializer
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) =
                            Some(InitializerOutcome::Refused(
                                Arc::new(authority.clone()),
                                ImportInputs {
                                    hook: imports.hook,
                                    fixed: Arc::clone(&fixed),
                                },
                                refusal.clone(),
                            ));
                    }
                    results.push(wire::ProgramInitializerResult {
                        publication: authority,
                        bodies: Vec::new(),
                        source_parsed,
                        refusal: Some(refusal),
                    });
                    continue;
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
                    Some(InitializerContext {
                        namespace: &namespace,
                        dominance: dominance.ok_or("initializer lost its local execution frame")?,
                        declarations: &declarations,
                        tree: source.tree(),
                    })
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
                let publication = Arc::new(PublishedInitializer {
                    imports: dependencies,
                    program,
                    authority: authority.clone(),
                    bodies: bodies.clone(),
                });
                candidates.push(publication.issue()?);
                *selected
                    .products
                    .initializer
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    Some(InitializerOutcome::Published(publication));
            }
            results.push(wire::ProgramInitializerResult {
                publication: authority,
                bodies,
                source_parsed,
                refusal: None,
            });
        }
        if request.hold_for_link {
            self.replace_initializers(&names, candidates)?;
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
            context: wire::ProgramInitializerContext {
                module: module.to_owned(),
                symbol: format!("pyinit.{module}"),
                function_prefix: format!("py.{module}."),
                filename: format!("{module}.py"),
                mode: wire::ProgramInitializerMode::Imported,
                requires_app_bindings: false,
                global_layout: vec!["value".to_owned()],
                import_hook: wire::ProgramImportHook::ObserveFrame,
                frame_locals: wire::ProgramFrameLocals::MayWrite,
                own_namespace_deletes: Vec::new(),
            },
        }
    }

    #[test]
    fn target_guards_select_only_proven_initializer_arms() {
        use molt_discovery::closed_world::program::ProgramSource;
        let text = concat!(
            "from _intrinsics import require_intrinsic as require\n",
            "target = require('molt_sys_platform')()\n",
            "if target == 'win32':\n    import native_windows\nelse:\n    import portable\n",
            "target = input()\n",
            "if target == 'win32':\n    import dynamic\n",
            "flag = False\nglobals()['flag'] = True\nif flag:\n    import mapped\n",
        );
        let source = ProgramSource::parse(text, TargetMinor::Py315).unwrap();
        let row = initializer("consumer", text);
        let imports = ModuleImportPolicy {
            fixed_rows: &BTreeMap::new(),
            hook: ImportHook::ObserveFrame,
        };
        let symbols = BTreeMap::new();
        for platform in [Some("darwin"), Some("win32"), None] {
            let input = lowering_input(&row.context, &symbols, imports, platform, &[], &[]);
            let lowered = lower_module_initializer(&source, input).unwrap();
            let (document, _) = lowered
                .into_document(imports, &row.context.global_layout, true)
                .unwrap();
            let has = |name: &str| {
                document.ir.functions[0]
                    .ops
                    .iter()
                    .any(|op| op.s_value.as_deref() == Some(name))
            };
            assert_eq!(
                has("native_windows"),
                platform != Some("darwin"),
                "{platform:?}"
            );
            assert_eq!(has("portable"), platform != Some("win32"), "{platform:?}");
            assert!(has("dynamic"));
            assert!(has("mapped"));
        }
    }

    #[test]
    fn published_effects_distinguish_deleted_repeated_and_stable_names() {
        use molt_discovery::closed_world::program::ProgramSource;
        let text = concat!(
            "from provider import *\n",
            "stable = 1\n",
            "other = {}\n",
            "other['stable'] = 2\n",
            "shared = 1\n",
            "class C:\n",
            "    global shared\n",
            "    shared = 2\n",
            "gone = 2\n",
            "del gone\n",
            "while True:\n",
            "    value = next_value()\n",
            "    if value:\n",
            "        break\n",
        );
        let source = ProgramSource::parse(text, TargetMinor::Py315).unwrap();
        let row = initializer("consumer", text);
        let imports = ModuleImportPolicy {
            fixed_rows: &BTreeMap::new(),
            hook: ImportHook::ObserveFrame,
        };
        let reserved = reserve_code_symbols(&source, &row.context.function_prefix).unwrap();
        let symbols = reserved
            .iter()
            .map(|(site, symbol)| (*site, symbol.as_str()))
            .collect();
        let lowered = lower_module_initializer(
            &source,
            lowering_input(&row.context, &symbols, imports, None, &[], &[]),
        )
        .unwrap();
        let namespace = lowered.namespace.clone();
        let declarations = lowered.callable_declarations.clone();
        let (document, _) = lowered
            .into_document(imports, &row.context.global_layout, true)
            .unwrap();
        let function = &document.ir.functions[0];
        let execution = validate_function_transport_execution(function)
            .unwrap()
            .unwrap();
        let (_, effects) = initializer_assembly(
            function,
            InitializerContext {
                namespace: &namespace,
                dominance: &execution,
                declarations: &declarations,
                tree: source.tree(),
            },
        )
        .unwrap();
        assert!(effects.open_write.is_some());
        assert_eq!(effects.deletes, BTreeSet::from(["gone"]));
        let store = |name: &str| effects.stores.iter().find(|row| row.name == name).unwrap();
        assert!(store("stable").unconditional);
        assert_eq!(
            effects.stores.iter().filter(|s| s.name == "stable").count(),
            1
        );
        let shared: Vec<_> = effects
            .stores
            .iter()
            .filter(|s| s.name == "shared")
            .collect();
        assert_eq!(shared.len(), 2);
        assert!(shared.iter().all(|s| !s.unconditional));
        assert!(!store("value").unconditional);
    }

    #[test]
    fn held_callable_tracks_frame_writers_and_import_decisions() {
        let mut owners = OwnerSession::default();
        let mut row = initializer(
            "provider",
            "def advance(value):\n    import objects\n    return value + 1\n",
        );
        row.context.import_hook = wire::ProgramImportHook::Canonical;
        row.context.frame_locals = wire::ProgramFrameLocals::Stable;
        let mut request = wire::ProgramInitializers {
            fixed_imports: Vec::new(),
            store: std::env::temp_dir().to_str().unwrap().to_owned(),
            modules: vec![row],
            hold_for_link: true,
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

        // The previous link took this declaration. A second link still
        // needs the same declaration even though its sibling remains held.
        let _linked = owners.take_initializers([stable_digest]).unwrap();
        assert!(!owners.holds_initializer(&stable_digest));
        assert_eq!(callable(&mut owners, &request).0, stable_digest);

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

        // A WASM host cannot export the code symbol after a public rebind.
        // A cached script without the export obligation cannot prove that.
        request.modules[0] = initializer(
            "provider",
            "def advance(value): return value + 1\nadvance = 0\n",
        );
        request.modules[0].context.mode = wire::ProgramInitializerMode::Main;
        let _ = callable(&mut owners, &request);
        request.modules[0].context.requires_app_bindings = true;
        let result = owners
            .publish_initializers(TargetMinor::Py315, None, Some(&request))
            .unwrap();
        assert!(result[0].bodies.is_empty());
        assert_eq!(
            result[0].refusal.as_ref().unwrap().reason,
            wire::BodyRefusalKind::AppCallableBindings
        );
    }

    #[test]
    fn a_rejected_initializer_batch_leaves_the_published_revision_available() {
        let mut owners = OwnerSession::default();
        let mut request = wire::ProgramRevisionRequest {
            filesystem: None,
            callables: None,
            operation: 1,
            revision: 1,
            previous: None,
            target_minor: 15,
            target_sys_platform: None,
            application_entries: None,
            initializers: Some(wire::ProgramInitializers {
                fixed_imports: Vec::new(),
                store: std::env::temp_dir().to_str().unwrap().to_owned(),
                modules: vec![initializer("provider", "value = 7\n")],
                hold_for_link: true,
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
        let [row] = withdrawal.initializers.as_slice() else {
            panic!("one provider")
        };
        assert!(row.bodies.is_empty());
        let refusal = row.refusal.as_ref().unwrap();
        assert_eq!(refusal.reason, wire::BodyRefusalKind::GlobalLayout);
        assert_eq!(refusal.line, 0);
        let (root, blocked) = refusal.sites.split_first().unwrap();
        assert_eq!(root.provenance, wire::RefusalOrigin::Root);
        assert_eq!(root.reason, refusal.reason);
        assert_eq!(
            root.site.kind,
            molt_discovery::SourceKind::Module.to_string()
        );
        assert!(root.origin.is_none());
        assert_eq!(blocked.len(), 1);
        assert_eq!(blocked[0].unopened_nodes, Some(3)); // assignment, target and constant
        assert!(
            blocked
                .iter()
                .all(|site| site.provenance == wire::RefusalOrigin::NotExamined
                    && site.origin.as_ref() == Some(&root.site)
                    && site.reason == root.reason
                    && site.site.line == 1)
        );
        assert!(!owners.holds_initializer(&replaced_digest));
    }
}
