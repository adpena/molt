//! Certify import-only suites at their resolved source slots. An ordinary
//! import is still executed. Only its impossible handler is omitted.
use super::{DiscoveryStage, ImportRedirects, Input, SourceAdmission, builtin_bindings};
use molt_discovery::catalog_generated::{compiler_intrinsic_callable, intrinsic_callable_identity};
use molt_discovery::closed_world::{
    cfg::ImportSuite, scan::is_compiler_intrinsics_module, scope::ScopeId, transfer::ImportedValue,
};
use molt_discovery::namespace_summary::own_namespace_delete;
use molt_discovery::{Node, NodeId, Tree};
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_python_identity::{PythonIdentity, PythonMember, builtin_identity};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

#[derive(Debug, Clone, Copy)]
enum Refusal<'a> {
    Dependency(&'a str, &'a str),
    Handler,
    ImportProtocol,
    Provider,
    Export,
    Initializer,
    Writer,
}

fn stable(input: &Input, identity: PythonIdentity) -> bool {
    builtin_bindings::module_builtins(&input.builtin_inputs(), &[])
        .any(|(_, id, answer)| id == identity && answer.is_ok())
}

fn handler(input: &Input, node: NodeId) -> bool {
    match input.source.tree().node(node) {
        Node::Tuple { elts, .. } => !elts.is_empty() && elts.iter().all(|&v| handler(input, v)),
        Node::Name { id, .. } => builtin_identity(id).is_some_and(|(kind, _)| {
            matches!(
                kind,
                PythonIdentity::BUILTIN_IMPORTERROR | PythonIdentity::BUILTIN_MODULENOTFOUNDERROR
            ) && stable(input, kind)
        }),
        _ => false,
    }
}

// A leaf has no public import transaction, dynamic call, or reentrant
// operation. Its only imported bindings are compiler-owned acquisitions.
// A provider with an unproved dependency keeps the handler.
fn exports(input: &Input) -> Result<BTreeMap<&str, Option<PythonIdentity>>, Refusal<'_>> {
    if input.package
        || input.premise.code_rebinding
        || input.namespace.own_namespace_line != 0
        || input
            .premise
            .foreign_writes
            .as_ref()
            .is_none_or(|names| !names.is_empty())
    {
        return Err(Refusal::Writer);
    }
    let tree = input.source.tree();
    let Node::Module { body } = tree.node(Tree::ROOT) else {
        return Err(Refusal::Initializer);
    };
    let literal = |id| matches!(tree.node(id), Node::Constant { .. });
    let mut names = BTreeMap::new();
    let mut resolvers = BTreeSet::new();
    for &stmt in body {
        match tree.node(stmt) {
            Node::Expr { value } if literal(*value) => {}
            Node::ImportFrom {
                level: 0,
                is_lazy: false,
                module: Some(module),
                names: aliases,
            } if is_compiler_intrinsics_module(module) => {
                for &a in aliases {
                    let Node::Alias { name, .. } = tree.node(a) else {
                        return Err(Refusal::Initializer);
                    };
                    let binding = tree.import_binding(a);
                    if !compiler_intrinsic_callable(name)
                        .is_some_and(|c| c.identity == PythonIdentity::INTRINSICS_REQUIRE)
                        || names.insert(binding, None).is_some()
                    {
                        return Err(Refusal::Initializer);
                    }
                    resolvers.insert(binding);
                }
            }
            Node::ImportFrom {
                module: Some(module),
                ..
            } => {
                return Err(Refusal::Dependency(&input.name, module));
            }
            Node::Import { names, .. } if !names.is_empty() => {
                let Node::Alias { name, .. } = tree.node(names[0]) else {
                    return Err(Refusal::Initializer);
                };
                return Err(Refusal::Dependency(&input.name, name));
            }
            Node::Assign { targets, value, .. } => {
                let entry = match tree.node(*value) {
                    Node::Constant { .. } => None,
                    Node::List { elts, .. } | Node::Tuple { elts, .. }
                        if elts.iter().copied().all(literal) =>
                    {
                        None
                    }
                    Node::Call {
                        func,
                        args,
                        keywords,
                    } if keywords.is_empty()
                        && matches!(tree.node(*func),Node::Name{id,..} if resolvers.contains(id.as_ref()))
                        && matches!(args.as_slice(),[key] if matches!(tree.node(*key),Node::Constant{value} if value.as_str().and_then(RuntimeFn::from_symbol).is_some())) =>
                    {
                        let Node::Constant { value } = tree.node(args[0]) else {
                            return Err(Refusal::Initializer);
                        };
                        value.as_str().and_then(intrinsic_callable_identity)
                    }
                    _ => return Err(Refusal::Initializer),
                };
                for &target in targets {
                    let Node::Name { id, .. } = tree.node(target) else {
                        return Err(Refusal::Initializer);
                    };
                    if names.insert(id.as_ref(), entry).is_some() {
                        return Err(Refusal::Initializer);
                    }
                }
            }
            _ => {
                let delete = own_namespace_delete(tree, stmt).ok_or(Refusal::Initializer)?;
                if !literal(delete.default) || !stable(input, PythonIdentity::BUILTIN_GLOBALS) {
                    return Err(Refusal::Initializer);
                }
                let Node::Constant { value } = tree.node(delete.key) else {
                    return Err(Refusal::Initializer);
                };
                let key = value.as_str().ok_or(Refusal::Initializer)?;
                names.remove(key);
                resolvers.remove(key);
            }
        }
    }
    Ok(names)
}

fn qualify<'a>(
    stage: &'a DiscoveryStage<'_>,
    redirects: &ImportRedirects,
    reader: &Input,
    stmt: NodeId,
) -> Result<(), Refusal<'a>> {
    let tree = reader.source.tree();
    let Node::Try {
        body,
        handlers,
        is_star: false,
        ..
    } = tree.node(stmt)
    else {
        return Err(Refusal::Handler);
    };
    if !handlers.iter().all(
        |&h| matches!(tree.node(h),Node::ExceptHandler{type_:Some(t),..} if handler(reader,*t)),
    ) {
        return Err(Refusal::Handler);
    }
    if !reader.analysis.canonical_imports
        || reader.premise.member_writes.intersects(
            PythonMember::BUILTINS_IMPORT.mask()
                | PythonMember::IMPORT_HOOKS.mask()
                | PythonMember::SYS_MODULES.mask(),
        )
    {
        return Err(Refusal::ImportProtocol);
    }
    let resolve = |module: &str| {
        if module.contains('.')
            || redirects.redirects(module)
            || redirects
                .spec_writers
                .iter()
                // The public import still performs the lock check. A
                // boolean initialization flag cannot run a truth hook or
                // change exports of the non-reentrant leaf proved below.
                .any(|((owner, _), effect)| {
                    owner.as_deref().is_none_or(|n| n == module)
                        && *effect == molt_discovery::namespace_graph::SpecEffect::Unknown
                })
            || reader
                .premise
                .noncanonical_imports
                .iter()
                .any(|n| n == module)
        {
            return Err(Refusal::ImportProtocol);
        }
        let Some(SourceAdmission::Admitted(id)) =
            stage.providers.get(&reader.id).and_then(|p| p.get(module))
        else {
            return Err(Refusal::Provider);
        };
        let provider = &stage.sources.get(module).ok_or(Refusal::Provider)?.input;
        if provider.id != *id || stage.entry_slots.contains(id) || reader.id == *id {
            return Err(Refusal::Provider);
        }
        exports(provider)
    };
    for &n in body {
        match tree.node(n) {
            Node::ImportFrom {
                module: Some(module),
                names,
                level: 0,
                is_lazy: false,
            } => {
                let bound = resolve(module)?;
                if !names.iter().all(|&a|matches!(tree.node(a),Node::Alias{name,..} if bound.contains_key(name.as_ref()))) {return Err(Refusal::Export)}
            }
            Node::Import {
                names,
                is_lazy: false,
            } => {
                for &a in names {
                    let Node::Alias { name, .. } = tree.node(a) else {
                        return Err(Refusal::Provider);
                    };
                    resolve(name)?;
                }
            }
            _ => return Err(Refusal::Initializer),
        }
    }
    Ok(())
}

/// Prove a synchronous import window using the resolved slots. The first
/// transfer of control must be the import itself. Its provider may acquire
/// already published bindings from this initializer, without executing it
/// a second time. An unresolved read, dispatch or branch keeps the callback.
pub(super) fn import_window(
    stage: &DiscoveryStage<'_>,
    reader: &Input,
    alias: molt_discovery::SourceKey,
    provider: &Input,
) -> Option<molt_discovery::closed_world::premise::StarImport> {
    use molt_discovery::closed_world::{
        cfg::{EffectKind, Event, Terminator},
        premise::StarImport,
    };
    if reader.package
        || provider.package
        || reader.id == provider.id
        || !reader.analysis.canonical_imports
        || !provider.analysis.canonical_imports
        || stage.loader_name(reader).is_none()
        || stage.loader_name(provider).is_none()
        || !matches!(stage.providers.get(&reader.id)?.get(provider.name.as_str())?, SourceAdmission::Admitted(id) if *id == provider.id)
        || !matches!(stage.providers.get(&provider.id)?.get(reader.name.as_str())?, SourceAdmission::Admitted(id) if *id == reader.id)
    {
        return None;
    }
    let tree = reader.source.tree();
    let table = reader.source.table();
    let cfg = table.graphs[ScopeId::MODULE.index()].cfg();
    let mut published = BTreeSet::new();
    let mut block = cfg.entry;
    'prefix: loop {
        let current = &cfg.blocks[block.index()];
        for event in &current.events {
            match *event {
                Event::Write { var, .. } => {
                    let name = table.names.get(var.name);
                    if matches!(
                        name,
                        "__getattr__" | "__builtins__" | "__spec__" | "__path__"
                    ) {
                        return None;
                    }
                    published.insert(name);
                }
                Event::Define { node } | Event::Read { node, .. }
                    if matches!(tree.node(node), Node::FunctionDef { .. }) => {}
                Event::Effect {
                    node,
                    kind: EffectKind::Import,
                } if tree
                    .star_import_alias(node)
                    .is_some_and(|id| tree.source_key(id) == alias) =>
                {
                    break 'prefix;
                }
                _ => return None,
            }
        }
        let Terminator::Goto(next) = current.terminator else {
            return None;
        };
        if next.index() <= block.index() {
            return None;
        }
        block = next;
    }

    // A completed provider must have entered this reader first. If it is
    // instead suspended at that back edge, its public prefix is visible.
    let tree = provider.source.tree();
    let Node::Module { body } = tree.node(Tree::ROOT) else {
        return None;
    };
    let mut names = BTreeSet::new();
    let mut exports = Arc::from([]);
    let mut back_edge = false;
    for &stmt in body {
        match tree.node(stmt) {
            Node::Expr { value } if matches!(tree.node(*value), Node::Constant { .. }) => {}
            Node::ImportFrom {
                module: Some(module),
                level: 0,
                is_lazy: false,
                names: aliases,
            } if module.as_ref() == reader.name && !module.contains('.') => {
                for &id in aliases {
                    let Node::Alias { name, .. } = tree.node(id) else {
                        return None;
                    };
                    if !published.contains(name.as_ref())
                        || matches!(tree.import_binding(id), "__all__" | "__spec__" | "__path__")
                        || !names.insert(tree.import_binding(id))
                    {
                        return None;
                    }
                }
                back_edge = true;
            }
            Node::Assign {
                targets,
                value,
                annotation: None,
            } if targets.len() == 1 => {
                let Node::Name { id, .. } = tree.node(targets[0]) else {
                    return None;
                };
                if id.as_ref() != "__all__" || !names.insert(id.as_ref()) {
                    return None;
                }
                exports = molt_discovery::closed_world::scan::SourceAllExports::literal_names(
                    tree, *value,
                )?;
            }
            _ => return None,
        }
    }
    (back_edge
        && !names.contains("__getattr__")
        && !names.contains("__builtins__")
        && exports.iter().all(|key| names.contains(key.as_ref())))
    .then_some(StarImport::Reentrant(exports))
}

/// What one from-import binds: a class whose creation the provider's own
/// scan proves, or the runtime entry the provider acquired by name.
pub(super) fn imported_value(
    stage: &DiscoveryStage<'_>,
    reader: &Input,
    site: &super::ValueImport,
    classes: &[(
        Box<str>,
        molt_discovery::closed_world::transfer::SourceCreation,
    )],
) -> Option<ImportedValue> {
    let provider = &stage.sources.get(&site.provider)?.input;
    let hooks = PythonMember::BUILTINS_IMPORT.mask()
        | PythonMember::IMPORT_HOOKS.mask()
        | PythonMember::SYS_MODULES.mask();
    if !matches!(stage.providers.get(&reader.id)?.get(site.provider.as_str())?, SourceAdmission::Admitted(id) if *id == provider.id)
        || !reader.analysis.canonical_imports
        || reader.premise.member_writes.intersects(hooks)
    {
        return None;
    }
    if let Some((_, class)) = classes.iter().find(|(name, _)| *name == site.member) {
        return Some(ImportedValue::Class(*class));
    }
    let entry = (*exports(provider).ok()?.get(site.member.as_ref())?)?;
    Some(ImportedValue::Entry(entry))
}

pub(super) fn suites(input: &Input) -> &[ImportSuite] {
    &input.source.table().graphs[ScopeId::MODULE.index()]
        .cfg()
        .import_suites
}

/// Seed new readers only after the ordinary provider lookup. Re-check
/// only held arms when reached writers change; a reopened arm stays live.
pub(super) fn update(
    stage: &mut DiscoveryStage<'_>,
    readers: Vec<String>,
    redirects: &ImportRedirects,
    seed: bool,
    profile: Option<&molt_ir::backend_environment::ProfileStream>,
) -> Result<bool, String> {
    let mut changed = false;
    if !seed {
        // Each initializer contributes its star sites once. A reached
        // redirect invalidates the provider's export table, or the return
        // edge into the current reader. Keep even empty rows so the next
        // initializer pass clears stale answers in the callback policy.
        for (reader, sites) in &mut stage.star_readers {
            let before = sites.len();
            sites.retain(|(_, provider)| {
                !redirects.redirects(provider) && !redirects.redirects(reader)
            });
            changed |= sites.len() != before;
        }
        for (reader, sites) in &mut stage.value_readers {
            let before = sites.len();
            sites.retain(|site| {
                !redirects.redirects(&site.provider) && !redirects.redirects(reader)
            });
            changed |= sites.len() != before;
        }
    }
    for name in readers {
        let reader = &stage.sources[&name].input;
        let mut approved = Vec::new();
        for &ImportSuite {
            statement: stmt,
            dispatch: block,
            ..
        } in suites(reader)
        {
            if !seed && !reader.callback.successful_imports().contains(&block) {
                continue;
            }
            let start = profile.map(|_| std::time::Instant::now());
            match qualify(stage, redirects, reader, stmt) {
                Ok(()) => approved.push(block),
                Err(reason) => {
                    if let (Some(stream), Some(start)) = (profile, start) {
                        use super::{CompilerEvent, CompilerStage, Unit, WorkResult};
                        let line = reader.source.tree().line(stmt);
                        let context = match reason {
                            Refusal::Dependency(provider, dependency) => format!(
                                "line {line}: {provider} has uncertified dependency {dependency}"
                            ),
                            _ => format!("line {line}: {reason:?}"),
                        };
                        CompilerEvent::new(
                            CompilerStage::Provider,
                            Unit::Module {
                                module: &name,
                                context: &context,
                            },
                            start.elapsed(),
                            WorkResult::Refused,
                        )
                        .emit(stream);
                    }
                }
            }
        }
        let input = Arc::get_mut(
            &mut stage
                .sources
                .get_mut(&name)
                .expect("initializer reader")
                .input,
        )
        .ok_or("initializer reader still shared during qualification")?;
        changed |= input.callback.set_successful_imports(approved);
    }
    Ok(changed)
}
