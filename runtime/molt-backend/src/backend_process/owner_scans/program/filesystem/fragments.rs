//! One held revision feeds the native compiler directly. Only out-of-process
//! clients need a closure schedule, provider locations or serialized facts.
use super::*;

use molt_discovery::namespace_graph::NamespacePremise;
use molt_discovery::pinned_class::PinnedClass;
use molt_discovery::{NodeId, SourceKey};
use molt_python_identity::PythonIdentity;
use std::cell::OnceCell;

impl Input {
    /// A computed initializer store invalidates forwarding just like a deferred
    /// writer. None is a write to an unknown key, distinct from no writes.
    /// Native fragments borrow each spelling. Only the protocol owns strings.
    fn binding_writers<'a, T: From<&'a str> + Ord>(&'a self) -> Option<Vec<T>> {
        let namespace = &self.namespace;
        let mut names: Vec<_> = namespace
            .own_writes
            .as_ref()?
            .iter()
            .map(|name| T::from(name.as_ref()))
            .collect();
        if !namespace.initializer_writes.is_empty() {
            for write in &namespace.initializer_writes {
                names.extend(
                    write
                        .names
                        .as_ref()?
                        .iter()
                        .map(|name| T::from(name.as_ref())),
                );
            }
            names.sort_unstable();
            names.dedup();
        }
        Some(names)
    }
}

impl DiscoveredSources {
    /// A proven own delete can bypass the namespace mapping only while both
    /// the builtin and the set of possible keys hold for this revision.
    fn deletes(&self, source: &Input, globals_proven: bool) -> (Vec<SourceKey>, u32) {
        let namespace = &source.namespace;
        let mut first = namespace.own_namespace_line;
        let mut keys = Vec::new();
        for row in &namespace.own_namespace_deletes {
            if globals_proven && !self.voided_premises.contains(&row.names.premises) {
                keys.push(row.statement);
            } else if row.line != 0 && (first == 0 || first > row.line) {
                first = row.line;
            }
        }
        (keys, first)
    }
    /// Project only for a caller that still consumes names and wire source
    /// keys. Native lowering can read the held typed plan directly.
    pub(in super::super) fn lowering_projection(&self) -> Option<wire::ProgramLoweringPlan> {
        let plan = self.lowering.as_deref()?;
        let names = self
            .sources
            .iter()
            .map(|(name, source)| (source.input.id, name.as_str()))
            .chain(
                self.texts
                    .inputs
                    .values()
                    .map(|text| (text.id, text.name())),
            )
            .chain(
                self.refused
                    .iter()
                    .map(|(name, provider)| (provider.id, name.as_str())),
            )
            .chain(
                self.namespaces
                    .iter()
                    .map(|(name, (id, _))| (*id, name.as_str())),
            )
            .chain(
                self.native_artifacts
                    .iter()
                    .map(|(name, (id, _))| (*id, name.as_str())),
            )
            .collect::<BTreeMap<_, _>>();
        let mappings = builtin_bindings::MappingSites::new(&self.mapping_writes, &names);
        // A writer can be outside the set selected for lowering.
        let admitted = inputs(&self.sources, &self.texts.inputs)
            .map(Input::builtin_inputs)
            .collect::<Vec<_>>();
        let name = |id| names[&id];
        let mut read = BTreeMap::<ModuleId, BTreeSet<_>>::new();
        let demand = self.program.demand();
        for &(provider, key) in &demand.read_callables {
            read.entry(provider).or_default().insert(key);
        }
        let mut closure_names = Vec::new();
        let mut closures = Vec::new();
        let mut closure_of = BTreeMap::new();
        let schedule = plan.schedule();
        let mut slots = BTreeMap::new();
        let mut intern = |id: ModuleId| {
            *slots.entry(id).or_insert_with(|| {
                let slot = u32::try_from(closure_names.len()).expect("wire module capacity");
                closure_names.push(name(id).to_owned());
                slot
            })
        };
        for stage in schedule.stages() {
            let (members, width) = match stage {
                LoweringStage::Independent(members) => (members, 1),
                LoweringStage::Cycle(members) => (members, members.len()),
            };
            for component in members.chunks(width) {
                let slot = u32::try_from(closures.len()).expect("wire closure capacity");
                closure_of.extend(component.iter().map(|&id| (id, slot)));
                let modules = schedule
                    .closure(component[0])
                    .expect("scheduled component")
                    .iter()
                    .copied()
                    .map(&mut intern)
                    .collect();
                closures.push(wire::ProgramLoweringClosure { modules });
            }
        }
        // A support initializer may have no code job of its own.
        for &id in self.support_roots.values().flatten() {
            intern(id);
        }
        let mut requested = vec![false; slots.len()];
        for &id in plan
            .dependencies
            .values()
            .chain(self.support_roots.values())
            .flatten()
        {
            requested[slots[&id] as usize] = true;
        }
        let requests = requested
            .into_iter()
            .enumerate()
            .filter_map(|(i, used)| used.then_some(i as u32))
            .collect();
        let reachability = self.reachability(&slots, &closure_of, &closures);
        let mut modules: Vec<_> = plan
            .dependencies
            .iter()
            .map(|(&id, providers)| {
                let module = name(id);
                let admitted_source = &self.sources[module];
                let source = &admitted_source.input;
                let mut keys = read.remove(&id).unwrap_or_default();
                if let Some(found) = demand.modules.get(&id) {
                    keys.extend(reached_bodies(found, source).map(|owner| owner.source));
                }
                // Keep the scheduler's byte-equivalent estimate at the only
                // point that owns both the raw capture and direct providers.
                let cost = admitted_source.capture.size().max(1) + 512 * providers.len() as u64;
                let (builtins, builtin_refusals) = builtin_bindings::lowering_fields(
                    id,
                    &source.builtin_inputs(),
                    &admitted,
                    &mappings,
                );
                // An own-namespace table row reaches no mapping only while
                // `globals` is the builtin here and its key set holds.
                let globals_proven = builtins
                    .intersects(molt_python_identity::PythonIdentity::BUILTIN_GLOBALS.mask());
                let (own_namespace_deletes, own_namespace_line) =
                    self.deletes(source, globals_proven);
                wire::ProgramLoweringModule {
                    name: module.into(),
                    binding_writers: source.binding_writers(),
                    own_namespace_line,
                    own_namespace_deletes: own_namespace_deletes
                        .into_iter()
                        .map(source_key)
                        .collect(),
                    source: admitted_source.body_source(),
                    can_publish: source.products.declarations.needs_body_publication
                        || admitted_source.view.support_roots.is_empty(),
                    demanded_callables: keys.into_iter().map(source_key).collect(),
                    declarations: source.products.declarations.clone(),
                    cost,
                    closure: closure_of[&id],
                    builtins: builtins.0.to_vec(),
                    builtin_refusals,
                }
            })
            .collect();
        modules.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        let stages = schedule
            .stages()
            .iter()
            .map(|stage| {
                let (members, cycle) = match stage {
                    LoweringStage::Cycle(members) => (members, true),
                    LoweringStage::Independent(members) => (members, false),
                };
                wire::ProgramLoweringStage {
                    modules: members
                        .iter()
                        .map(|&module| name(module).to_owned())
                        .collect(),
                    cycle,
                }
            })
            .collect();
        Some(wire::ProgramLoweringPlan {
            modules,
            stages,
            closure_names,
            closures,
            reachability,
            requests,
            dependency_edges: plan
                .dependencies
                .values()
                .map(|edges| edges.len() as u64)
                .sum(),
        })
    }

    /// The scheduler already computed every component's transitive premise
    /// closure, including non-job leaves. Read only the seeded components,
    /// once each even when several roles or roots share an import cycle.
    fn reachability(
        &self,
        slots: &BTreeMap<ModuleId, u32>,
        closure_of: &BTreeMap<ModuleId, u32>,
        closures: &[wire::ProgramLoweringClosure],
    ) -> Vec<wire::ProgramReachability> {
        use wire::ProgramRootRole;
        let mut roots = vec![0u8; slots.len()];
        let mut seeds = vec![0u8; closures.len()];
        let mut seed = |id, role: ProgramRootRole| {
            let mask = 1u8 << role as u8;
            roots[slots[&id] as usize] |= mask;
            if let Some(&component) = closure_of.get(&id) {
                seeds[component as usize] |= mask;
            }
        };
        let mut roles = vec![ProgramRootRole::Entry];
        for name in &self.entry_names {
            seed(self.sources[name].input.id, ProgramRootRole::Entry);
        }
        for (&role, members) in &self.support_roots {
            let role = ProgramRootRole::from(role);
            roles.push(role);
            for &id in members {
                seed(id, role);
            }
        }
        let mut reached = vec![0u8; slots.len()];
        for (closure, mask) in closures.iter().zip(seeds) {
            if mask != 0 {
                for &slot in &closure.modules {
                    reached[slot as usize] |= mask;
                }
            }
        }
        roles
            .into_iter()
            .map(|role| {
                let mask = 1 << role as u8;
                let mut row = wire::ProgramReachability {
                    role,
                    roots: Vec::new(),
                    reached: Vec::new(),
                };
                for (slot, (&root, &seen)) in roots.iter().zip(&reached).enumerate() {
                    if root & mask != 0 {
                        row.roots.push(slot as u32);
                    } else if seen & mask != 0 {
                        row.reached.push(slot as u32);
                    }
                }
                row
            })
            .collect()
    }
}

/// Held by a single compile, never by the cross-program fragment cache.
pub(in crate::backend_process::owner_scans) struct Fragments(Arc<DiscoveredSources>);

/// Entry binding also reads the program's writer and escape analysis.
/// Its authority expires with this immutable graph, even if the entry's
/// own file has not changed. A weak reference keeps no graph data alive.
pub(in crate::backend_process::owner_scans) struct EntryRevision(
    std::sync::Weak<DiscoveredSources>,
);

impl PartialEq for EntryRevision {
    fn eq(&self, other: &Self) -> bool {
        self.0.ptr_eq(&other.0)
    }
}

/// The source and its premises belong to the same admitted revision.
pub(in crate::backend_process::owner_scans) struct FragmentInput<'a> {
    pub name: &'a str,
    pub source: &'a ProgramSource,
    pub premise: &'a NamespacePremise,
    pub initializer_bindings: &'a [String],
    pub binding_writers: Option<Vec<&'a str>>,
    pub deletes: Vec<SourceKey>,
    pub pinned_classes: &'a [(NodeId, PinnedClass)],
    admitted: &'a AdmittedSource,
}

impl FragmentInput<'_> {
    pub fn key(&self) -> &str {
        &self.admitted.input.key
    }
    pub fn filename(&self) -> &str {
        self.admitted
            .capture
            .path()
            .to_str()
            .expect("admitted UTF-8 path")
    }
    pub fn identity(&self) -> wire::SyntaxFactsSource {
        self.admitted.body_source()
    }
}

impl OwnerSession {
    pub(in crate::backend_process::owner_scans) fn fragments(
        &mut self,
        request: &wire::ProgramRevisionRequest,
        target: TargetMinor,
    ) -> Result<Admission<Fragments>, String> {
        let input = request
            .filesystem
            .as_ref()
            .ok_or("missing filesystem inputs")?;
        self.prepare_filesystem(request, input, target, |sources, roots, lookups| {
            // The compiler skips wire construction, never its admission checks.
            let plan = sources.lowering.as_ref().ok_or("missing lowering plan")?;
            if sources.entry_names.len() != 1 {
                return Err("a compiler program requires one entry".into());
            }
            for source in sources.sources.values() {
                if plan.dependencies.contains_key(&source.input.id) {
                    roots.relative(source.capture.path())?;
                    hex_digest(&source.input.key)?;
                }
            }
            for (_, portions) in sources.namespaces.values() {
                for path in portions {
                    roots.relative(path)?;
                }
            }
            for refused in sources.refused.values() {
                roots.relative(refused.capture.path())?;
            }
            if lookups
                .into_paths()
                .any(|(path, _, _)| path.to_str().is_none())
            {
                return Err("non-UTF-8 provider path".into());
            }
            Ok(Fragments(Arc::clone(sources)))
        })
    }
}

impl Fragments {
    pub fn entry(&self) -> &str {
        &self.0.entry_names[0]
    }
    pub fn spawn(&self) -> bool {
        self.0
            .support_roots
            .get(&SupportRole::Spawn)
            .is_some_and(|roots| !roots.is_empty())
    }
    pub fn entry_revision(&self) -> EntryRevision {
        EntryRevision(Arc::downgrade(&self.0))
    }
    pub fn contains(&self, name: &str) -> bool {
        self.0
            .sources
            .get(name)
            .is_some_and(|source| self.plan().dependencies.contains_key(&source.input.id))
    }
    fn plan(&self) -> &LoweringPlan {
        self.0.lowering.as_ref().expect("admitted plan")
    }
    pub fn len(&self) -> usize {
        self.plan().dependencies.len()
    }
    pub fn refused(
        &self,
    ) -> impl ExactSizeIterator<Item = Result<wire::ProgramRefusedSource, String>> {
        self.0
            .refused
            .iter()
            .map(|(name, provider)| refused_row(name, &provider.capture, &provider.diagnostic))
    }

    pub fn modules(&self) -> impl Iterator<Item = FragmentInput<'_>> {
        // Only a proven own delete needs builtin analysis. Its writer may
        // live in a compiled text or outside the selected source bodies.
        let graph = self.0.as_ref();
        let admitted = OnceCell::new();
        graph
            .sources
            .values()
            .filter(|module| self.plan().dependencies.contains_key(&module.input.id))
            .map(move |module| {
                let source = &module.input;
                let globals_proven = !source.namespace.own_namespace_deletes.is_empty() && {
                    let program = admitted.get_or_init(|| {
                        inputs(&graph.sources, &graph.texts.inputs)
                            .map(Input::builtin_inputs)
                            .collect::<Vec<_>>()
                    });
                    builtin_bindings::module_builtins(&source.builtin_inputs(), program).any(
                        |(_, identity, binding)| {
                            identity == PythonIdentity::BUILTIN_GLOBALS && binding.is_ok()
                        },
                    )
                };
                FragmentInput {
                    name: source.name(),
                    source: &source.source,
                    premise: &source.premise,
                    initializer_bindings: &source.products.declarations.initializer_bindings,
                    binding_writers: source.binding_writers(),
                    deletes: graph.deletes(source, globals_proven).0,
                    pinned_classes: &module.pinned_classes,
                    admitted: module,
                }
            })
    }
}
