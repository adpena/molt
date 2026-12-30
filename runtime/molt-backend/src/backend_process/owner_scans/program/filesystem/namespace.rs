//! Reached writers are part of the resident solve. New writes invalidate
//! scan answers through the same policy reads as a changed source input.
use std::collections::{BTreeMap, BTreeSet};

use super::super::{CallbackWritable, Input, reached_bodies, source_key};
use super::{
    DiscoveryStage, ModuleId, ModuleName, ProgramLeafKind, SettledProgram, SourceAdmission,
    SupportRole, inputs, wire,
};
use molt_codegen_abi::{CompletionStep, RuntimeRoot};
use molt_discovery::SourceKey;
use molt_discovery::catalog_generated::{
    BUILTINS_MODULE_NAME, CANONICAL_IMPORT_MODULES, DemandPhase,
};
use molt_discovery::closed_world::program::{MappingOwner, MappingWrite, ReceiverFacts};
use molt_discovery::namespace_graph::{
    ForeignWrites, GraphWrites, ImportKey, ImportRedirects, ImportWriter, NamespacePremise,
    PremiseInputs, Writer, canonical_member_writes_of,
};
use molt_discovery::namespace_summary::{StringBound, WriteConstruct, WriteRow, WriteSite};
use molt_discovery::string_set::SetPremises;
use molt_python_identity::PythonMember;

// Source slots can be sparse after edits. Within one source the scan
// owns a dense, immutable row order for the entire discovery revision.
#[derive(Clone, Default)]
enum Reach {
    #[default]
    Dormant,
    Reached,
    WritableEscape(BTreeSet<Option<Box<str>>>),
}

#[derive(Default)]
pub(super) struct ReachedWrites {
    rows: BTreeMap<ModuleId, Box<[Reach]>>,
    pub(super) mappings: BTreeSet<MappingWrite>,
    /// The string-set premises the last `close` voided. A reader of a row
    /// named under one of them reads the name as computed.
    pub(super) voided: BTreeSet<SetPremises>,
}

impl ReachedWrites {
    /// Only a reached import operation or mutation outside its own
    /// implementation, or a reached namespace package, roots the target
    /// import machinery. The spec of a namespace package holds the
    /// machinery's own path class.
    pub(super) fn needs_machinery<'a>(
        &self,
        answer: &SettledProgram,
        mut sources: impl Iterator<Item = &'a Input>,
        implementation: &[ModuleName],
    ) -> bool {
        let imports = |module, name| {
            canonical_member_writes_of(module, name)
                .intersects(PythonMember::BUILTINS_IMPORT.mask())
        };
        answer.reached_providers().any(|(_, _, provider)| {
            matches!(
                provider,
                SourceAdmission::Leaf(_, ProgramLeafKind::Namespace)
            )
        }) || self.mappings.iter().any(|row| {
            matches!(row.target, MappingOwner::Builtins)
                && match row
                    .key
                    .as_ref()
                    .filter(|key| !self.voided.contains(&key.premises))
                {
                    Some(key) => key
                        .names
                        .iter()
                        .any(|name| imports(Some(BUILTINS_MODULE_NAME), Some(name))),
                    None => imports(Some(BUILTINS_MODULE_NAME), None),
                }
        }) || sources.any(|input| {
            if implementation
                .iter()
                .any(|name| name.as_str() == input.name())
            {
                return false;
            }
            answer
                .demand()
                .modules
                .get(&input.id)
                .is_some_and(|module| module.uses_runtime_import_protocol())
                || self.rows.get(&input.id).is_some_and(|seen| {
                    input
                        .namespace
                        .foreign_writes
                        .iter()
                        .zip(seen.iter())
                        .any(|(row, reach)| {
                            !matches!(reach, Reach::Dormant)
                                && match row.construct {
                                    WriteConstruct::ImportHooks | WriteConstruct::ImportBinding => {
                                        true
                                    }
                                    // An escape is a write only where `close`
                                    // writes its shadow: the demand proved the
                                    // escaped operand reaches a member write.
                                    WriteConstruct::ModuleEscape => match reach {
                                        Reach::WritableEscape(keys) => {
                                            row.module.is_some()
                                                && keys.iter().any(|key| {
                                                    imports(row.module.as_deref(), key.as_deref())
                                                })
                                        }
                                        _ => false,
                                    },
                                    WriteConstruct::Attribute
                                    | WriteConstruct::Setattr
                                    | WriteConstruct::Namespace
                                    | WriteConstruct::Forward { .. } => {
                                        row.module.is_some()
                                            && imports(
                                                row.module.as_deref(),
                                                row.name.as_deref().filter(|_| {
                                                    row.name_premises.as_ref().is_none_or(
                                                        |premises| !self.voided.contains(premises),
                                                    )
                                                }),
                                            )
                                    }
                                    _ => false,
                                }
                        })
                })
        })
    }
}

/// A certified import bypasses its handlers, including their type tests.
/// A wider premise can revoke that certificate on the next solve. Only
/// dormant writes may be excluded, so a later proof never erases history.
fn bypassed(input: &Input, operation: Option<molt_discovery::NodeId>) -> bool {
    let approved = input.callback.successful_imports();
    if approved.is_empty() {
        return false;
    }
    let tree = input.source.tree();
    let mut current = operation;
    while let Some(node) = current {
        current = tree.parent(node);
        if matches!(tree.node(node), molt_discovery::Node::ExceptHandler { .. })
            && super::qualified::suites(input)
                .iter()
                .any(|suite| Some(suite.statement) == current && approved.contains(&suite.dispatch))
        {
            return true;
        }
    }
    false
}

/// Evaluate the current source slots before planning any dormant body.
/// The queue has drained, so no initializer still borrows an input. A
/// previous revision shares immutable syntax, never the mutable policy.
pub(super) fn close(
    stage: &mut DiscoveryStage<'_>,
    roots: &BTreeMap<SupportRole, BTreeSet<ModuleId>>,
    reached: &mut ReachedWrites,
    answer: Option<&SettledProgram>,
    profile: Option<&molt_ir::backend_environment::ProfileStream>,
) -> Result<Option<ImportRedirects>, String> {
    let sources = &stage.sources;
    let resolve = |name: &str| sources.get(name).map(|source| source.input.id);
    let mut writes = GraphWrites::<ModuleId>::default();
    if let Some(program) = answer {
        // A wider policy may lose the binding edge that exposed the
        // mapping. Replay the reached sites across the same source slots.
        reached
            .mappings
            .extend(program.demand().mapping_writes.iter().cloned());
        // A replayed site can name a module this answer no longer reads.
        // The stage's slots only grow, so they name every module a reached
        // site came from. This call owns the inverse map: one entry per
        // admitted slot, dropped when the call returns.
        let slots: BTreeMap<ModuleId, &str> = inputs(sources, &stage.texts.inputs)
            .map(|input| (input.id, input.name()))
            .collect();
        for mutation in &reached.mappings {
            let writer = *slots
                .get(&mutation.writer)
                .ok_or("missing mapping writer")?;
            let target = match mutation.target {
                MappingOwner::Globals(id) => *slots.get(&id).ok_or("missing mapping owner")?,
                MappingOwner::Builtins => BUILTINS_MODULE_NAME,
            };
            // A key from a finite string set writes one row per name, under
            // the set's premises (HF-1306); an unbounded key writes any name.
            let names: Vec<Option<Box<str>>> = match &mutation.key {
                Some(key) => key.names.iter().cloned().map(Some).collect(),
                None => vec![None],
            };
            let name_premises = mutation
                .key
                .as_ref()
                .map(|key| key.premises.clone())
                .filter(|premises| !premises.is_unconditional());
            for name in names {
                let row = WriteRow {
                    module: Some(target.into()),
                    name,
                    line: mutation.site.line,
                    operation: None,
                    stores_boolean: false,
                    site: Some(WriteSite::Mapping(mutation.site)),
                    construct: WriteConstruct::Namespace,
                    source_owner: None,
                    key_bound: None,
                    key_source: None,
                    initialized: Vec::new(),
                    borrowed_if: Vec::new(),
                    name_premises: name_premises.clone(),
                };
                writes.add((writer, &mutation.writer), &row, resolve);
            }
        }
        for input in inputs(sources, &stage.texts.inputs) {
            let rows = &input.namespace.foreign_writes;
            if rows.is_empty() {
                continue;
            }
            let module = program.demand().modules.get(&input.id);
            let owners: BTreeSet<_> = module
                .into_iter()
                .flat_map(|module| reached_bodies(module, input))
                .map(|owner| owner.source)
                .collect();
            let seen = reached
                .rows
                .entry(input.id)
                .or_insert_with(|| vec![Reach::Dormant; rows.len()].into_boxed_slice());
            for (row, reach) in rows.iter().zip(seen.iter_mut()) {
                if module.is_some() && row.source_owner.is_none_or(|owner| owners.contains(&owner))
                {
                    if matches!(reach, Reach::Dormant) && bypassed(input, row.operation) {
                        continue;
                    }
                    // Only an agreed observation of this exact positional
                    // operand can discharge a lexical mapping forward.
                    if matches!(reach, Reach::Dormant)
                        && let WriteConstruct::Forward { position: 0 } = row.construct
                        && let Some(WriteSite::Mapping(call)) = row.site
                        && program
                            .demand()
                            .observed_mappings
                            .contains(&(input.id, call))
                    {
                        continue;
                    }
                    if matches!(reach, Reach::Dormant) {
                        *reach = Reach::Reached;
                    }
                    if matches!(
                        row.construct,
                        WriteConstruct::ModuleEscape | WriteConstruct::OwnModuleEscape
                    ) {
                        for &(call, position) in &row.borrowed_if {
                            if let Some(names) = program
                                .demand()
                                .member_write_operands
                                .get(&(input.id, call, position))
                            {
                                match reach {
                                    Reach::WritableEscape(keys) => {
                                        keys.extend(names.iter().cloned())
                                    }
                                    _ => *reach = Reach::WritableEscape(names.clone()),
                                }
                            }
                        }
                    }
                }
                // A wider scan may lose the path that exposed this writer.
                // Replay against the current slots so late providers see
                // earlier writes, including import hooks and redirects.
                if matches!(reach, Reach::Dormant) {
                    continue;
                }
                writes.add((input.name(), &input.id), row, resolve);
                if let Reach::WritableEscape(names) = reach {
                    for name in names.iter() {
                        let shadow = WriteRow {
                            module: if matches!(row.construct, WriteConstruct::OwnModuleEscape) {
                                Some(input.name().into())
                            } else {
                                row.module.clone()
                            },
                            name: name.clone(),
                            construct: WriteConstruct::Setattr,
                            borrowed_if: Vec::new(),
                            name_premises: None,
                            ..row.clone()
                        };
                        writes.add((input.name(), &input.id), &shadow, resolve);
                    }
                }
            }
        }
    }
    if let Some(program) = answer {
        for root in RuntimeRoot::COMPLETED {
            let Some(writer) = sources
                .get(root.name())
                .map(|source| &source.input)
                .filter(|input| program.demand().modules.contains_key(&input.id))
            else {
                continue;
            };
            for step in root.completion() {
                let CompletionStep::Store { name, into } = *step else {
                    continue;
                };
                let row = WriteRow {
                    module: Some(into.name().into()),
                    name: Some(name.as_str().into()),
                    line: 1,
                    operation: None,
                    stores_boolean: false,
                    site: None,
                    construct: WriteConstruct::Attribute,
                    source_owner: None,
                    key_bound: None,
                    key_source: None,
                    initialized: Vec::new(),
                    borrowed_if: Vec::new(),
                    name_premises: None,
                };
                writes.add((writer.name(), &writer.id), &row, resolve);
            }
        }
    }
    let native_artifacts = &stage.native_artifacts;
    let canonical_roots = stage.sdk_sources.source_root();
    // A canonical module is canonical only from the SDK's own source.
    let noncanonical: BTreeSet<Box<str>> = CANONICAL_IMPORT_MODULES
        .iter()
        .filter(|name| {
            sources.get(**name).is_some_and(|source| {
                !canonical_roots
                    .iter()
                    .any(|root| source.capture.path().starts_with(root))
            })
        })
        .map(|name| (*name).into())
        .collect();
    // The stage keys modules by spelling (the filesystem stage's identity
    // debt); the package hierarchy reads the typed name. An entry file's
    // execution name need not be a module name; it has no parent.
    let top =
        |name: &str| ModuleName::new(name).and_then(|name| ModuleName::new(name.first_component()));
    let native_packages: BTreeSet<ModuleName> = native_artifacts
        .keys()
        .filter_map(|name| top(name))
        .collect();
    let native_code = !native_artifacts.is_empty();
    // Set-named rows hold only while the joined graph keeps their premises.
    reached.voided = writes.settle(native_code, resolve);
    let mut children: BTreeMap<ModuleName, BTreeSet<Box<str>>> = BTreeMap::new();
    for name in sources
        .keys()
        .map(String::as_str)
        .chain(
            stage
                .namespaces
                .keys()
                .chain(native_artifacts.keys())
                .chain(stage.refused.keys())
                .map(String::as_str),
        )
        .filter_map(ModuleName::new)
    {
        if let Some(parent) = name.parent() {
            children
                .entry(parent)
                .or_default()
                .insert(name.last_component().into());
        }
    }
    // A definition whose value escapes or is exposed to code the solver
    // cannot follow may run under any activation.
    let mut opaque: BTreeMap<ModuleId, BTreeSet<SourceKey>> = BTreeMap::new();
    // Code the solver cannot follow may hold an exposed class and store on
    // it through any receiver.
    let mut replaced: BTreeMap<ModuleId, BTreeSet<SourceKey>> = BTreeMap::new();
    let stores_hook = writes.stores_creation_hook(native_code);
    if let Some(program) = answer {
        for (&id, facts) in &program.demand().receivers {
            opaque.entry(id).or_default().extend(&facts.exposed_classes);
            let row = replaced.entry(id).or_default();
            row.extend(&facts.replaced_hooks);
            if stores_hook {
                row.extend(&facts.exposed_classes);
            }
        }
        for demand in &program.demand().open_demands {
            if matches!(demand.phase, DemandPhase::Escape | DemandPhase::Expose)
                && program
                    .source(demand.module)
                    .is_some_and(|source| source.source().has_owner(demand.source))
            {
                opaque
                    .entry(demand.module)
                    .or_default()
                    .insert(demand.source);
            }
        }
    }
    let none = BTreeSet::new();
    let mut readers = Vec::new();
    let mut changed = false;
    let mut redirects = writes.redirects().clone();
    let held = stage
        .sources
        .values_mut()
        .map(|source| &mut source.input)
        .chain(stage.texts.inputs.values_mut());
    for input in held {
        let name = input.name().to_owned();
        let name = &name;
        let input = std::sync::Arc::get_mut(input)
            .ok_or("initializer still holds a filesystem policy during settlement")?;
        let id = input.id;
        let mut premise = writes.premise(
            &id,
            PremiseInputs {
                children: if input.package {
                    ModuleName::new(name)
                        .and_then(|name| children.get(&name))
                        .unwrap_or(&none)
                } else {
                    &none
                },
                noncanonical_imports: &noncanonical,
                // A native package's own sources run under its C code.
                opaque_activation_sources: (!top(name)
                    .is_some_and(|top| native_packages.contains(&top)))
                .then(|| opaque.remove(&id).unwrap_or_default().into_iter().collect()),
                replaced_hooks: replaced.remove(&id).into_iter().flatten().collect(),
                native_code,
            },
        );
        // Explicit roots are entry points for callers outside the static
        // import graph. A caller can execute the body in a fresh namespace
        // and observe that mapping. Its dependencies remain ordinary imports.
        premise.namespace_reflected |= roots
            .get(&SupportRole::Explicit)
            .is_some_and(|external| external.contains(&id));
        if !input.callback.successful_imports().is_empty() {
            readers.push(name.clone());
        }
        if input.premise.admit(premise) {
            let held = input.callback.successful_imports().to_vec();
            changed = true;
            input.callback = CallbackWritable::from_spelled_premise(
                &input.source.table().names,
                input.premise.foreign_writes.names(),
                None,
                input.namespace.own_writes.as_deref(),
            )
            .with_initializer_writes(
                &input.source.table().names,
                &input.namespace.initializer_writes,
            )
            .with_frame_locals_writer(input.premise.frame_locals_writer.is_some())
            .with_replaced_hooks(&input.premise.replaced_hooks);
            input.callback.set_successful_imports(held);
        }
        let namespace = &input.namespace;
        if namespace.own_writes.is_none() {
            redirects.spec_writers.insert(
                (
                    Some(name.as_str().into()),
                    ImportWriter {
                        site: format!("{name}:{}", namespace.own_namespace_line.max(1)),
                        construct: "write to an unknown global".into(),
                    },
                ),
                molt_discovery::namespace_graph::SpecEffect::Unknown,
            );
        }
    }
    if native_code {
        let native = ImportWriter::native_extension();
        redirects.global_writers.insert(native.clone());
        redirects
            .guarded
            .insert((ImportKey::Unbounded, native.clone(), Vec::new()));
        redirects.import_hook_writers.insert(native);
    }
    changed |= super::qualified::update(stage, readers, &redirects, false, profile)?;
    Ok((!changed).then_some(redirects))
}

fn wire_names(names: &[Box<str>]) -> Vec<String> {
    names.iter().map(|name| name.to_string()).collect()
}

pub(super) fn wire_premise(
    premise: &NamespacePremise,
    receivers: Option<&ReceiverFacts>,
) -> wire::ProgramNamespacePremise {
    let writer = |writer: &Option<Writer>| writer.as_ref().map(ToString::to_string);
    let (foreign_writer, escape_writes) = match &premise.foreign_writes {
        ForeignWrites::Open(site) => (site.as_ref().map(ToString::to_string), Vec::new()),
        ForeignWrites::Named { escaped, .. } => (
            None,
            escaped
                .iter()
                .map(|(name, site)| wire::ProgramNamedWriter {
                    name: name.to_string(),
                    writer: site.to_string(),
                })
                .collect(),
        ),
    };
    wire::ProgramNamespacePremise {
        foreign_writes: premise.foreign_writes.names().map(wire_names),
        foreign_writer,
        escape_writes,
        member_writes: premise.member_writes.0.to_vec(),
        entry_member_writes: premise.entry_member_writes.0.to_vec(),
        noncanonical_imports: premise.noncanonical_imports.clone(),
        opaque_activation_sources: premise
            .opaque_activation_sources
            .as_ref()
            .map(|keys| keys.iter().map(|&key| source_key(key)).collect()),
        namespace_reflected: premise.namespace_reflected,
        code_rebinding: premise.code_rebinding,
        instance_class_writer: writer(&premise.instance_class_writer),
        frame_locals_writer: writer(&premise.frame_locals_writer),
        cell_writer: writer(&premise.cell_writer),
        exact_receivers: receivers
            .into_iter()
            .flat_map(|facts| &facts.exact_receivers)
            .map(|&(function, owner)| wire::ProgramExactReceiver {
                function: source_key(function),
                owner: source_key(owner),
            })
            .collect(),
        resolved_initializers: receivers
            .into_iter()
            .flat_map(|facts| &facts.resolved_initializers)
            .map(|row| wire::ProgramResolvedInitializer {
                initializer: source_key(row.initializer),
                owner: source_key(row.owner),
                sites: row.sites.iter().copied().map(source_key).collect(),
            })
            .collect(),
        initializer_refusals: receivers
            .into_iter()
            .flat_map(|facts| &facts.initializer_refusals)
            .map(|(owner, reason)| wire::ProgramInitializerRefusal {
                owner: source_key(*owner),
                reason: reason.to_string(),
            })
            .collect(),
    }
}

pub(super) fn wire_redirects(redirects: &ImportRedirects) -> wire::ProgramImportRedirects {
    let writer = |writer: &ImportWriter| wire::ProgramImportWriter {
        site: writer.site.clone(),
        construct: writer.construct.clone(),
    };
    let writers = |writers: &BTreeSet<ImportWriter>| writers.iter().map(writer).collect();
    let bound = |bound: &StringBound| wire::StringBound {
        prefix: bound.prefix.to_string(),
        suffix: bound.suffix.to_string(),
        minimum: bound.minimum,
    };
    wire::ProgramImportRedirects {
        global_writers: writers(&redirects.global_writers),
        key_writers: redirects
            .key_writers
            .iter()
            .map(|(key, w)| wire::ProgramKeyWriter {
                key: key.to_string(),
                writer: writer(w),
            })
            .collect(),
        bound_writers: redirects
            .bound_writers
            .iter()
            .map(|(b, w)| wire::ProgramBoundWriter {
                bound: bound(b),
                writer: writer(w),
            })
            .collect(),
        guarded: redirects
            .guarded
            .iter()
            .map(|(key, w, initialized)| {
                let (name, bounded) = match key {
                    ImportKey::Unbounded => (None, None),
                    ImportKey::Name(name) => (Some(name.to_string()), None),
                    ImportKey::Bound(b) => (None, Some(bound(b))),
                };
                wire::ProgramGuardedImport {
                    name,
                    bound: bounded,
                    writer: writer(w),
                    initialized: wire_names(initialized),
                }
            })
            .collect(),
        spec_writers: redirects
            .spec_writers
            .keys()
            .map(|(module, w)| wire::ProgramSpecWriter {
                module: module.as_deref().map(str::to_owned),
                writer: writer(w),
            })
            .collect(),
        spec_member_stores: writers(&redirects.spec_member_stores),
        escaped: redirects
            .escaped
            .as_ref()
            .map(|names| names.iter().map(|name| name.to_string()).collect()),
        import_hook_writers: writers(&redirects.import_hook_writers),
    }
}
