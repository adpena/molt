//! Source candidate closure for a catalog of admitted program modules.
//!
//! Each reached module contributes one initializer scan under its supplied
//! premise. The scan retains the requests and binding facts that later rules
//! need to settle import resolution and callable activation.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::{Arc, OnceLock, Weak};

use crate::closed_world::premise::{PolicyReadLog, PolicyReads};
use crate::closed_world::scan::{Declaration, ModuleContext, ScanUnit, UnitScan, scan_unit};
use crate::closed_world::scope::{CodeNameLayout, ScopeId, ScopeTree};
use crate::closed_world::table::{ModuleTable, module_table_with_scopes, source_scopes};
use crate::closed_world::transfer::{ModuleEvaluation, UnitPolicy, UnitPolicyInputs};
use crate::module_names::{InitializerShape, ModuleFunction, initializer_shape};
use crate::tree::{Node, NodeId, SourceKey, Tree};
use crate::{ParseRefusal, TargetMinor, canonical, lower, parse_module, symtable};

mod call_sites;
mod demand;
mod demand_flow;
mod revision;
mod settled;
pub use demand::{DemandDiscovery, DemandError, DemandOwner, OpenDemand};
pub use revision::{
    FunctionBodyCorrespondence, SourceCorrespondence, match_function_body_edit,
    match_module_statements,
};
pub use settled::{SettledProgram, SettledSource};

mod owners;
pub(crate) use owners::owner_transfer_kind;
pub use owners::{OwnerEvaluationCache, OwnerQuery, OwnerQueryError, OwnerTransferKind};

mod publication;
pub use publication::{
    ImportedCallContext, ImportedFunctionPublication, PublicationObligation, PublishedFunction,
};

/// A module's position in this solve's admitted catalog.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModuleId(pub usize);

/// A single target's admitted source revision. Node and name IDs used by the
/// program query are valid only in this tree and its own tables.
pub struct ProgramSource {
    target: TargetMinor,
    tree: Tree,
    cells: symtable::CodeCells,
    initializer_shape: OnceLock<InitializerShape>,
    scopes: OnceLock<Arc<ScopeTree>>,
    table: OnceLock<ModuleTable>,
    owners: OnceLock<owners::OwnerIndex>,
    call_sites: OnceLock<call_sites::CallSites>,
}

/// Source admission distinguishes the parser and symbol table failures
/// returned by the public syntax facts operation.
#[derive(Debug)]
pub enum ProgramSourceRefusal {
    Parse(ParseRefusal),
    SymbolTable(symtable::SymtableError),
}

/// One lowered source, together with its target's symbol table. Declarations
/// read the original spelling before the source moves into canonical form.
pub struct ProgramSyntax {
    target: TargetMinor,
    tree: Tree,
    symbols: Result<symtable::SymbolTable, symtable::SymtableError>,
    initializer_shape: OnceLock<InitializerShape>,
}

type SupportSlice = (Tree, Option<Vec<ModuleFunction>>);

impl ProgramSyntax {
    pub fn parse(text: &str, target: TargetMinor) -> Result<Self, ParseRefusal> {
        let parsed = parse_module(text, target)?;
        let tree = lower::lower_module(parsed.parsed.syntax(), text, parsed.target);
        let symbols = symtable::build(&tree, target);
        Ok(Self {
            target,
            tree,
            symbols,
            initializer_shape: OnceLock::new(),
        })
    }

    pub fn declarations(&self) -> Option<crate::ModuleNames> {
        self.symbols.as_ref().ok().map(|symbols| {
            let shape = *self
                .initializer_shape
                .get_or_init(|| initializer_shape(&self.tree));
            crate::module_names::from_symbols(&self.tree, symbols, shape)
        })
    }

    /// The canonical support slice and declarations issued by its retained
    /// definitions. The already settled scopes own each definition's kind;
    /// only the symbol-issuer competition changes after selection.
    pub fn into_support_slice(mut self, roots: &[Box<str>]) -> Result<SupportSlice, Vec<Box<str>>> {
        canonical::canonicalize(&mut self.tree);
        crate::support_slice::prune_support_slice(&mut self.tree, roots)?;
        let Node::Module { body } = self.tree.node(Tree::ROOT) else {
            unreachable!("support slice retains the module root")
        };
        let selected = body.iter().copied().collect();
        let functions = self.symbols.as_ref().ok().map(|symbols| {
            crate::module_names::module_functions(&self.tree, symbols, Some(&selected))
        });
        Ok((self.tree, functions))
    }

    pub fn into_program(mut self) -> Result<ProgramSource, Box<(Tree, symtable::SymtableError)>> {
        canonical::canonicalize(&mut self.tree);
        match self.symbols {
            Ok(symbols) => Ok(ProgramSource {
                target: self.target,
                tree: self.tree,
                cells: symbols.into_code_cells(),
                initializer_shape: self.initializer_shape,
                scopes: OnceLock::new(),
                table: OnceLock::new(),
                owners: OnceLock::new(),
                call_sites: OnceLock::new(),
            }),
            Err(error) => Err(Box::new((self.tree, error))),
        }
    }
}

impl ProgramSource {
    pub fn parse(text: &str, target: TargetMinor) -> Result<Self, ProgramSourceRefusal> {
        ProgramSyntax::parse(text, target)
            .map_err(ProgramSourceRefusal::Parse)?
            .into_program()
            .map_err(|refusal| ProgramSourceRefusal::SymbolTable(refusal.1))
    }

    pub fn tree(&self) -> &Tree {
        &self.tree
    }

    pub fn target(&self) -> TargetMinor {
        self.target
    }

    pub fn future_annotations(&self) -> bool {
        self.tree.future_annotations()
    }

    /// Lowering consumes the same lexical admission as the syntax response.
    pub fn initializer_shape(&self) -> InitializerShape {
        *self
            .initializer_shape
            .get_or_init(|| initializer_shape(&self.tree))
    }

    /// Ordered names and implicit class cells of the source code object.
    pub fn code_name_layout(&self, owner: NodeId) -> Option<CodeNameLayout<'_>> {
        let scopes = self.scopes();
        let scope = scopes.scope_of(owner)?;
        let class_cells = if matches!(self.tree.node(owner), crate::Node::ClassDef { .. }) {
            *self.cells.classes.get(&owner)?
        } else {
            symtable::ClassCells::default()
        };
        let freevars = self
            .cells
            .function_freevars
            .get(&owner)
            .map_or(&[][..], Vec::as_slice);
        scopes.code_name_layout(&self.tree, scope, self.target, class_cells, freevars)
    }

    /// The source-owned kind and argument binding shape used by discovery.
    pub fn callable_declaration(&self, owner: NodeId) -> Option<&Declaration> {
        self.table().callable_declaration(&self.tree, owner)
    }

    /// A support slice owns its pruned tree; a complete source stays resident.
    pub fn into_tree(self) -> Tree {
        self.tree
    }

    pub fn table(&self) -> &ModuleTable {
        self.table
            .get_or_init(|| module_table_with_scopes(&self.tree, Arc::clone(self.scopes())))
    }

    fn scopes(&self) -> &Arc<ScopeTree> {
        self.scopes
            .get_or_init(|| Arc::new(source_scopes(&self.tree, self.target)))
    }

    fn owner_index(&self) -> &owners::OwnerIndex {
        self.owners
            .get_or_init(|| owners::OwnerIndex::new(&self.tree, self.scopes()))
    }
}

/// The inputs of one admitted module. Its policy is for the initializer.
pub struct ProgramModule<'source, 'policy> {
    /// Canonical name in the source catalog, including for script entries.
    pub name: &'source str,
    pub source: &'source Arc<ProgramSource>,
    pub context: ModuleContext<'source>,
    pub policy: &'policy UnitPolicy<'policy>,
    pub opaque_activation_sources: Option<&'policy [SourceKey]>,
}

/// Why the solve rejected its input catalog or roots before scanning.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgramInputError {
    EmptyModuleName(ModuleId),
    DuplicateModuleName {
        first: ModuleId,
        second: ModuleId,
    },
    ContextualModulePolicy(ModuleId),
    TargetMismatch {
        module: ModuleId,
        source: TargetMinor,
        policy_minor: u8,
    },
    MixedTargets(ModuleId),
    UnknownRoot(ModuleId),
}

/// Source admission of a projected import candidate. An unlisted candidate
/// still needs source resolution, including when it names a possible member.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceAdmission {
    Admitted(ModuleId),
    RequiresResolver,
}

/// One unit's scan and the catalog outcome of each import candidate.
#[derive(Debug, PartialEq, Eq)]
pub struct UnitDiscovery {
    scan: Arc<UnitScan>,
    admissions: Vec<SourceAdmission>,
}

impl UnitDiscovery {
    pub fn scan(&self) -> &UnitScan {
        &self.scan
    }

    #[cfg(test)]
    pub(super) fn admission_count(&self) -> usize {
        self.admissions.len()
    }

    /// The candidates in scan order. An admitted candidate schedules a
    /// source scan. The original sites retain runtime import obligations.
    pub fn candidates(&self) -> impl Iterator<Item = (&str, SourceAdmission)> + '_ {
        self.scan
            .imports
            .iter()
            .map(String::as_str)
            .zip(self.admissions.iter().copied())
    }
}

/// A captured activation and the exact local definition it invokes.
#[derive(Debug, PartialEq, Eq)]
pub struct ContextualCallDiscovery {
    pub definition: NodeId,
    pub unit: UnitDiscovery,
}

/// A reached module's initializer and the function bodies it can activate.
#[derive(Debug, PartialEq, Eq)]
pub struct ModuleDiscovery {
    pub initializer: UnitDiscovery,
    /// The defining nodes belong to this module's canonical tree.
    pub owners: BTreeMap<NodeId, UnitDiscovery>,
    /// Captured activations keyed by call node in this module's tree.
    pub contextual_calls: BTreeMap<NodeId, ContextualCallDiscovery>,
    /// From-import bindings used as possible callees during initialization.
    pub imported_functions: Vec<ImportedFunctionPublication>,
    /// Bodies reached by a program demand outside their initializer.
    pub demanded: BTreeMap<DemandOwner, UnitDiscovery>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActivationScan {
    Owner(NodeId),
    Contextual { site: NodeId, definition: NodeId },
}

#[derive(Clone, PartialEq, Eq)]
struct LocalScans {
    initializer: Arc<UnitScan>,
    publication: Arc<publication::InitializerPublication>,
    activations: Vec<(ActivationScan, Arc<UnitScan>)>,
}

impl LocalScans {
    fn evaluate(module: &ProgramModule<'_, '_>, reads: Option<&PolicyReadLog>) -> Self {
        let mut evaluation = ModuleEvaluation::observing(
            module.source.tree(),
            module.source.table(),
            module.policy,
            reads,
        );
        let scan = |evaluation: &mut ModuleEvaluation<'_>, unit| {
            scan_unit(
                module.source.tree(),
                module.source.table(),
                evaluation,
                &module.context,
                unit,
                module.opaque_activation_sources,
            )
        };
        let initializer = scan(&mut evaluation, ScanUnit::Module)
            .expect("a canonical module has an initializer scan");
        let publication = publication::normal_exit(module, &evaluation, &initializer);
        let mut activations = Vec::new();
        let mut owners = HashSet::new();
        let mut sites = HashSet::new();
        let ssa = module.source.table().graphs[ScopeId::MODULE.index()].ssa();
        for call in &initializer.local_calls {
            let Some(row) = ssa.initializer_call(call.site) else {
                continue;
            };
            let activation = if row.captures.is_empty() {
                ActivationScan::Owner(call.definition)
            } else {
                ActivationScan::Contextual {
                    site: call.site,
                    definition: call.definition,
                }
            };
            if matches!(activation, ActivationScan::Owner(definition) if owners.contains(&definition))
                || sites.contains(&call.site)
            {
                continue;
            }
            let Some(body) =
                evaluation.with_initializer_activation(call.site, call.definition, |evaluation| {
                    scan(evaluation, ScanUnit::Owner(call.definition))
                })
            else {
                continue;
            };
            match activation {
                ActivationScan::Owner(definition) => owners.insert(definition),
                ActivationScan::Contextual { site, .. } => sites.insert(site),
            };
            activations.push((activation, Arc::new(body)));
        }
        Self {
            initializer: Arc::new(initializer),
            publication: Arc::new(publication),
            activations,
        }
    }
}

struct CachedLocalScans {
    source: Weak<ProgramSource>,
    context_name: Option<Box<str>>,
    is_package: bool,
    inputs: UnitPolicyInputs,
    opaque_activation_sources: Option<Vec<SourceKey>>,
    reads: PolicyReads,
    scans: LocalScans,
}

/// Reuse local evaluations between solves over immutable source tables.
/// Each module keeps only its latest evaluation. Catalog admission and
/// cross-module publication run for every solve under the supplied policies.
#[derive(Default)]
pub struct ProgramScanCache {
    modules: HashMap<Box<str>, CachedLocalScans>,
    demands: demand::DemandScanCache,
    settled: settled::SettledOutputs,
    #[cfg(test)]
    evaluations: usize,
}

impl ProgramScanCache {
    pub fn discover(
        &mut self,
        modules: &[ProgramModule<'_, '_>],
        roots: &[ModuleId],
    ) -> Result<BTreeMap<ModuleId, ModuleDiscovery>, ProgramInputError> {
        let discovered = discover_with(modules, roots, |module| self.evaluate(module))?;
        // Every reached module just used or inserted its entry. Equal sizes
        // prove there is nothing to withdraw on an unchanged request.
        if self.modules.len() > discovered.len() {
            let reached: HashSet<_> = discovered.keys().map(|id| modules[id.0].name).collect();
            self.modules
                .retain(|name, _| reached.contains(name.as_ref()));
        }
        Ok(discovered)
    }

    fn evaluate(&mut self, module: &ProgramModule<'_, '_>) -> LocalScans {
        if let Some(prior) = self.modules.get(module.name)
            && std::ptr::eq(prior.source.as_ptr(), Arc::as_ptr(module.source))
            && prior.context_name.as_deref() == module.context.module_name
            && prior.is_package == module.context.is_package
            && prior.inputs == UnitPolicyInputs::observed(module.policy, &prior.reads)
            && prior.opaque_activation_sources.as_deref() == module.opaque_activation_sources
            && prior.reads.holds_under(module.policy.callback)
        {
            return prior.scans.clone();
        }

        #[cfg(test)]
        {
            self.evaluations += 1;
        }
        let log = PolicyReadLog::default();
        let scans = LocalScans::evaluate(module, Some(&log));
        let reads = log.finish();
        self.modules.insert(
            module.name.into(),
            CachedLocalScans {
                source: Arc::downgrade(module.source),
                context_name: module.context.module_name.map(Into::into),
                is_package: module.context.is_package,
                inputs: UnitPolicyInputs::observed(module.policy, &reads),
                opaque_activation_sources: module
                    .opaque_activation_sources
                    .map(<[SourceKey]>::to_vec),
                reads,
                scans: scans.clone(),
            },
        );
        scans
    }
}

/// Scan the admitted sources reachable from `roots` through C2's initializer
/// import candidates and operand-free, exact local calls. A body with
/// captures is considered under each proved initializer call's bindings.
pub fn discover_program(
    modules: &[ProgramModule<'_, '_>],
    roots: &[ModuleId],
) -> Result<BTreeMap<ModuleId, ModuleDiscovery>, ProgramInputError> {
    discover_with(modules, roots, |module| LocalScans::evaluate(module, None))
}

fn discover_with<'source>(
    modules: &[ProgramModule<'source, '_>],
    roots: &[ModuleId],
    mut evaluate: impl FnMut(&ProgramModule<'source, '_>) -> LocalScans,
) -> Result<BTreeMap<ModuleId, ModuleDiscovery>, ProgramInputError> {
    let catalog = ProgramCatalog::new(modules)?;
    let mut program = ReachedProgram::new(&catalog, roots, None)?;
    program.initialize(modules, &mut evaluate);
    program.project(modules);
    Ok(program.discovered)
}

type CatalogReads = BTreeMap<Box<str>, Option<ModuleId>>;

/// Candidate existence is an input, including when a lookup cannot resolve.
struct CatalogLookup<'catalog, 'source> {
    names: &'catalog HashMap<&'source str, ModuleId>,
    reads: Option<&'catalog mut CatalogReads>,
}

impl CatalogLookup<'_, '_> {
    fn resolve(&mut self, name: &str) -> Option<ModuleId> {
        let answer = self.names.get(name).copied();
        if let Some(reads) = &mut self.reads
            && !reads.contains_key(name)
        {
            reads.insert(name.into(), answer);
        }
        answer
    }
}

/// Source name admission belongs to the rooted operation. The initializer,
/// publication and demand worklist read the same catalog.
struct ReachedProgram<'catalog, 'source> {
    catalog: CatalogLookup<'catalog, 'source>,
    scheduled: Vec<bool>,
    queue: VecDeque<ModuleId>,
    discovered: BTreeMap<ModuleId, ModuleDiscovery>,
    publications: Vec<Option<Arc<publication::InitializerPublication>>>,
}

/// The immutable sources and name admission of one revision. Multiple entry
/// roots can use this catalog with independent reachable demand sets.
pub struct ProgramCatalog<'modules, 'source, 'policy> {
    revision: Arc<()>,
    modules: &'modules [ProgramModule<'source, 'policy>],
    names: HashMap<&'source str, ModuleId>,
}
impl<'modules, 'source, 'policy> ProgramCatalog<'modules, 'source, 'policy> {
    pub fn new(
        modules: &'modules [ProgramModule<'source, 'policy>],
    ) -> Result<Self, ProgramInputError> {
        let mut names = HashMap::with_capacity(modules.len());
        for (index, module) in modules.iter().enumerate() {
            let id = ModuleId(index);
            if module.name.is_empty() {
                return Err(ProgramInputError::EmptyModuleName(id));
            }
            if let Some(first) = names.insert(module.name, id) {
                return Err(ProgramInputError::DuplicateModuleName { first, second: id });
            }
            if !module.policy.activation_arguments.is_empty() {
                return Err(ProgramInputError::ContextualModulePolicy(id));
            }
            if module.source.target.minor() != module.policy.target_minor {
                return Err(ProgramInputError::TargetMismatch {
                    module: id,
                    source: module.source.target,
                    policy_minor: module.policy.target_minor,
                });
            }
            if module.source.target != modules[0].source.target
                || module.policy.target_sys_platform != modules[0].policy.target_sys_platform
            {
                return Err(ProgramInputError::MixedTargets(id));
            }
        }

        Ok(Self {
            modules,
            names,
            revision: Arc::new(()),
        })
    }
}
impl<'catalog, 'source> ReachedProgram<'catalog, 'source> {
    fn new(
        catalog: &'catalog ProgramCatalog<'_, 'source, '_>,
        roots: &[ModuleId],
        reads: Option<&'catalog mut CatalogReads>,
    ) -> Result<Self, ProgramInputError> {
        let modules = catalog.modules;
        let mut scheduled = vec![false; modules.len()];
        let mut queue = VecDeque::new();
        for &root in roots {
            let Some(seen) = scheduled.get_mut(root.0) else {
                return Err(ProgramInputError::UnknownRoot(root));
            };
            if !std::mem::replace(seen, true) {
                queue.push_back(root);
            }
        }

        Ok(Self {
            catalog: CatalogLookup {
                names: &catalog.names,
                reads,
            },
            scheduled,
            queue,
            discovered: BTreeMap::new(),
            publications: vec![None; modules.len()],
        })
    }

    fn admit(&mut self, scan: Arc<UnitScan>) -> UnitDiscovery {
        let admissions = scan
            .imports
            .iter()
            .map(|candidate| {
                let Some(target) = self.catalog.resolve(candidate) else {
                    return SourceAdmission::RequiresResolver;
                };
                if !std::mem::replace(&mut self.scheduled[target.0], true) {
                    self.queue.push_back(target);
                }
                SourceAdmission::Admitted(target)
            })
            .collect();
        UnitDiscovery { scan, admissions }
    }

    fn initialize(
        &mut self,
        modules: &[ProgramModule<'source, '_>],
        evaluate: &mut impl FnMut(&ProgramModule<'source, '_>) -> LocalScans,
    ) {
        while let Some(id) = self.queue.pop_front() {
            let module = &modules[id.0];
            let LocalScans {
                initializer,
                publication,
                activations,
            } = evaluate(module);
            let initializer = self.admit(initializer);
            self.publications[id.0] = Some(publication);
            let mut owners = BTreeMap::new();
            let mut contextual_calls = BTreeMap::new();
            for (activation, scan) in activations {
                let unit = self.admit(scan);
                match activation {
                    ActivationScan::Owner(definition) => {
                        owners.insert(definition, unit);
                    }
                    ActivationScan::Contextual { site, definition } => {
                        contextual_calls.insert(site, ContextualCallDiscovery { definition, unit });
                    }
                }
            }
            self.discovered.insert(
                id,
                ModuleDiscovery {
                    initializer,
                    owners,
                    contextual_calls,
                    imported_functions: Vec::new(),
                    demanded: BTreeMap::new(),
                },
            );
        }
    }
    fn project(&mut self, modules: &[ProgramModule<'_, '_>]) {
        publication::project_calls(
            modules,
            &mut self.catalog,
            &self.publications,
            &mut self.discovered,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TargetMinor;
    use crate::closed_world::premise::CallbackWritable;
    use crate::closed_world::scan::ImportError;
    use crate::closed_world::table::module_table;
    use crate::closed_world::tests::{run_program_fixture_with_callback, tree_of};
    use crate::closed_world::transfer::CodeRebinding;

    const ENTRY: ModuleId = ModuleId(0);

    fn closed_callback() -> CallbackWritable {
        CallbackWritable::from_premise(Some(&[]), None, Some(&[]))
    }

    fn premise_policy(callback: &CallbackWritable) -> UnitPolicy<'_> {
        UnitPolicy {
            callback,
            canonical_imports: true,
            noncanonical_imports: &[],
            callback_member_writes: Default::default(),
            entry_invalid_members: Default::default(),
            normal_none_intrinsics: Default::default(),
            foreign_writes_builtins: false,
            target_minor: 12,
            target_sys_platform: None,
            native_class_preparation: false,
            activation_arguments: &[],
            code_rebinding: CodeRebinding::Closed,
        }
    }

    #[test]
    fn callable_publication_reuses_the_solver_scopes_without_building_flow() {
        let source = ProgramSource::parse(
            "class Model:\n    def method(self):\n        return lambda: self\n",
            TargetMinor::from_minor(15).unwrap(),
        )
        .unwrap();

        let owners = source.callable_owners();
        assert_eq!(
            owners.iter().map(|(key, _)| key.kind).collect::<Vec<_>>(),
            ["FunctionDef", "Lambda"],
        );
        assert!(source.table.get().is_none());
        assert!(owners.iter().all(|(key, _)| source.has_owner(*key)));
        assert!(Arc::ptr_eq(source.scopes(), &source.table().scopes));
    }

    #[test]
    fn code_name_layout_uses_scope_and_evaluation_order() {
        let source = ProgramSource::parse(
            concat!(
                "import os.path as path\n",
                "result = wrapper(path.sep)\n",
                "if flag:\n",
                "    from collections import Counter as CounterAlias\n",
                "class Model:\n",
                "    marker = wrap(Base.value)\n",
                "    def read(self, z):\n",
                "        q = derive(z)\n",
                "        return q.mark\n",
            ),
            TargetMinor::from_minor(15).unwrap(),
        )
        .unwrap();

        let module = source.code_name_layout(Tree::ROOT).unwrap();
        assert!(module.variables.is_empty());
        assert_eq!(
            module.names,
            [
                "os.path",
                "path",
                "wrapper",
                "sep",
                "result",
                "flag",
                "collections",
                "Counter",
                "CounterAlias",
                "Model",
            ]
        );
        let method = source.callable_owners()[0].1.unwrap();
        let method = source.code_name_layout(method).unwrap();
        assert_eq!(method.variables, ["self", "z", "q"]);
        assert_eq!(method.names, ["derive", "mark"]);
        assert!(source.table.get().is_none());
    }

    #[test]
    fn method_code_layout_retains_the_settled_class_capture() {
        for target in TargetMinor::ALL {
            let source = ProgramSource::parse(
                concat!(
                    "class Owner:\n",
                    "    def inherited(self): return super().read()\n",
                    "    def explicit(self): return (__class__, self.__class__)\n",
                    "    def local(self, __class__): return __class__\n",
                ),
                target,
            )
            .unwrap();
            let Node::Module { body } = source.tree.node(Tree::ROOT) else {
                unreachable!()
            };
            let Node::ClassDef { body: methods, .. } = source.tree.node(body[0]) else {
                unreachable!()
            };
            let inherited = source.code_name_layout(methods[0]).unwrap();
            assert_eq!(inherited.freevars, ["__class__"]);
            assert_eq!(inherited.names, ["super", "read"]);
            let explicit = source.code_name_layout(methods[1]).unwrap();
            assert_eq!(explicit.freevars, ["__class__"]);
            assert_eq!(explicit.names, ["__class__"]);
            let local = source.code_name_layout(methods[2]).unwrap();
            assert!(local.freevars.is_empty());
            assert!(local.names.is_empty());
        }
    }

    #[test]
    fn class_code_names_use_the_implicit_cpython_cells_of_the_target() {
        for target in TargetMinor::ALL {
            let source = ProgramSource::parse(
                "class Owner:\n    def method(self):\n        return __class__\n",
                target,
            )
            .unwrap();
            let crate::Node::Module { body } = source.tree.node(Tree::ROOT) else {
                unreachable!();
            };
            let layout = source.code_name_layout(body[0]).unwrap();
            let mut names = vec!["__name__", "__module__", "__qualname__"];
            if target.minor() >= 13 {
                names.push("__firstlineno__");
            }
            names.push("method");
            if target.minor() >= 13 {
                names.push("__static_attributes__");
            }
            if target.minor() >= 14 {
                names.push("__classdictcell__");
            }
            names.push("__classcell__");
            assert_eq!(layout.names, names);
            assert!(layout.class_cells.class);
            assert_eq!(layout.class_cells.namespace, target.minor() >= 14);
            assert!(!layout.class_cells.conditional_annotations);
            assert!(source.table.get().is_none());
        }
    }

    #[test]
    fn program_demand_executes_reexported_string_calls_under_current_roots() {
        let target = TargetMinor::from_minor(12).unwrap();
        let definitions = [
            "from bridge import select\nselect('first')\n",
            "from bridge import select\nselect('second')\n",
            "from provider import select\n",
            "def select(name):\n    return __import__(name)\n",
            "",
            "",
            "from bridge import select\n",
        ];
        let sources = definitions.map(|text| Arc::new(ProgramSource::parse(text, target).unwrap()));
        let callback = closed_callback();
        let policy = premise_policy(&callback);
        let mut cache = ProgramScanCache::default();
        for (entry, roots, expected, new_scans) in [
            (0, vec![ModuleId(0)], Some(ModuleId(4)), 2),
            (0, vec![ModuleId(0)], Some(ModuleId(4)), 0),
            (0, vec![ModuleId(1)], Some(ModuleId(5)), 1),
            (6, vec![ModuleId(0)], None, 0),
            (0, vec![ModuleId(0)], Some(ModuleId(4)), 0),
        ] {
            let modules = [
                ("app", entry),
                ("other", 1),
                ("bridge", 2),
                ("provider", 3),
                ("first", 4),
                ("second", 5),
            ]
            .map(|(name, source)| ProgramModule {
                name,
                source: &sources[source],
                context: ModuleContext {
                    module_name: Some(name),
                    is_package: false,
                },
                policy: &policy,
                opaque_activation_sources: None,
            });
            let before = cache.demands.evaluations;
            let result = cache.discover_demands(&modules, &roots).unwrap();
            assert_eq!(cache.demands.evaluations - before, new_scans);
            assert_eq!(
                result,
                ProgramScanCache::default()
                    .discover_demands(&modules, &roots)
                    .unwrap()
            );
            for leaf in [ModuleId(4), ModuleId(5)] {
                assert_eq!(
                    result.modules.contains_key(&leaf),
                    expected == Some(leaf),
                    "{:?}",
                    result.modules[&ModuleId(3)].demanded
                );
            }
            if let Some(leaf) = expected {
                assert!(
                    result.modules[&roots[0]]
                        .imported_functions
                        .iter()
                        .any(|r| !r.unresolved.is_empty()
                            && r.functions.iter().any(|f| f.module == ModuleId(3)))
                );
                assert!(
                    result.modules[&ModuleId(3)]
                        .demanded
                        .keys()
                        .any(|k| k.arguments
                            == [(
                                0,
                                Box::from(if leaf == ModuleId(4) {
                                    "first"
                                } else {
                                    "second"
                                })
                            )])
                );
            }
        }
    }

    #[test]
    fn one_revision_propagates_an_import_sink_through_its_callers() {
        let texts = [
            ("entry", "from forwarding import run\nrun('first')\n"),
            (
                "sibling",
                "from forwarding import run\nrun(text='second')\n",
            ),
            (
                "forwarding",
                "from provider import load\ndef run(text):\n    return load(text)\n",
            ),
            ("provider", "def load(name):\n    return __import__(name)\n"),
            ("first", ""),
            ("second", ""),
        ];
        let revisions = texts
            .map(|(_, text)| Arc::new(ProgramSource::parse(text, TargetMinor::Py312).unwrap()));
        let callback = closed_callback();
        let policy = premise_policy(&callback);
        let modules = std::array::from_fn::<_, 6, _>(|i| ProgramModule {
            name: texts[i].0,
            source: &revisions[i],
            context: ModuleContext {
                module_name: Some(texts[i].0),
                is_package: false,
            },
            policy: &policy,
            opaque_activation_sources: None,
        });
        let catalog = ProgramCatalog::new(&modules).unwrap();
        let mut cache = ProgramScanCache::default();
        for (root, expected, evaluations) in [(0, 4, 4), (0, 4, 0), (1, 5, 2), (0, 4, 0)] {
            let old = cache.demands.evaluations;
            let solved = cache
                .discover_catalog_demands(&catalog, &[ModuleId(root)])
                .unwrap();
            assert_eq!(cache.demands.evaluations - old, evaluations);
            assert!(solved.modules.contains_key(&ModuleId(expected)));
            assert!(
                !solved
                    .modules
                    .contains_key(&ModuleId(if expected == 4 { 5 } else { 4 }))
            );
            for module in [ModuleId(2), ModuleId(3)] {
                assert!(
                    solved.modules[&module]
                        .demanded
                        .keys()
                        .any(|owner| owner.arguments == [(0, texts[expected].0.into())])
                );
            }
            assert_eq!(
                solved,
                ProgramScanCache::default()
                    .discover_catalog_demands(&catalog, &[ModuleId(root)])
                    .unwrap()
            );
        }
        let mut alternate_scope = premise_policy(&callback);
        alternate_scope.target_sys_platform = Some("win32");
        let mut mixed = modules;
        mixed[1].policy = &alternate_scope;
        assert_eq!(
            ProgramCatalog::new(&mixed).err(),
            Some(ProgramInputError::MixedTargets(ModuleId(1)))
        );
    }

    #[test]
    fn native_actual_to_formal_only_enters_the_callback_of_the_current_entry() {
        let texts = [
            (
                "entry",
                "from wrapper import invoke\ndef choose():\n    import first\ninvoke(choose)\n",
            ),
            (
                "sibling",
                "from wrapper import invoke\ndef choose():\n    import second\ninvoke(choose)\n",
            ),
            ("wrapper", "def invoke(action):\n    action()\n"),
            ("first", ""),
            ("second", ""),
        ];
        let sources = texts
            .map(|(_, text)| Arc::new(ProgramSource::parse(text, TargetMinor::Py312).unwrap()));
        let callback = closed_callback();
        let policy = premise_policy(&callback);
        let modules = std::array::from_fn::<_, 5, _>(|i| ProgramModule {
            name: texts[i].0,
            source: &sources[i],
            context: ModuleContext {
                module_name: Some(texts[i].0),
                is_package: false,
            },
            policy: &policy,
            opaque_activation_sources: None,
        });
        let catalog = ProgramCatalog::new(&modules).unwrap();
        let mut cache = ProgramScanCache::default();
        for (root, leaf, absent) in [(0, 3, 4), (1, 4, 3), (0, 3, 4)] {
            let graph = cache
                .discover_catalog_demands(&catalog, &[ModuleId(root)])
                .unwrap();
            assert!(graph.modules.contains_key(&ModuleId(leaf)));
            assert!(!graph.modules.contains_key(&ModuleId(absent)));
            assert!(
                graph.modules[&ModuleId(root)]
                    .demanded
                    .keys()
                    .any(|body| body.source.line == 2)
            );
            assert_eq!(
                graph,
                ProgramScanCache::default()
                    .discover_catalog_demands(&catalog, &[ModuleId(root)])
                    .unwrap()
            );
        }
    }

    #[test]
    fn settled_binary_outputs_share_only_current_source_and_catalog_observations() {
        let a = Arc::new(ProgramSource::parse("import optional\n", TargetMinor::Py312).unwrap());
        let unchanged = Arc::new(ProgramSource::parse("x = 1\n", TargetMinor::Py312).unwrap());
        let changed = Arc::new(ProgramSource::parse("x = 2\n", TargetMinor::Py312).unwrap());
        let cb = closed_callback();
        let policy = premise_policy(&cb);
        let input = |name: &'static str, source| ProgramModule {
            name,
            source,
            context: ModuleContext {
                module_name: Some(name),
                is_package: false,
            },
            policy: &policy,
            opaque_activation_sources: None,
        };
        let mut session = ProgramScanCache::default();
        let one = [input("a", &a), input("b", &unchanged)];
        let revision = ProgramCatalog::new(&one).unwrap();
        let a1 = session.settle(&revision, &[ModuleId(0)]).unwrap();
        let b1 = session.settle(&revision, &[ModuleId(1)]).unwrap();
        assert!(Arc::ptr_eq(
            &a1,
            &session
                .settle(&revision, &[ModuleId(0), ModuleId(0)])
                .unwrap()
        ));
        assert_eq!(a1.source(ModuleId(0)).unwrap().name(), "a");
        assert!(std::ptr::eq(
            a1.source(ModuleId(0)).unwrap().source(),
            Arc::as_ptr(&a)
        ));
        assert_eq!(
            a1.demand().modules[&ModuleId(0)]
                .initializer
                .candidates()
                .next(),
            Some(("optional", SourceAdmission::RequiresResolver))
        );
        let unrelated = [
            input("a", &a),
            input("b", &unchanged),
            input("unrelated", &unchanged),
        ];
        let revision = ProgramCatalog::new(&unrelated).unwrap();
        assert!(Arc::ptr_eq(
            &a1,
            &session.settle(&revision, &[ModuleId(0)]).unwrap()
        ));
        assert!(Arc::ptr_eq(
            &b1,
            &session.settle(&revision, &[ModuleId(1)]).unwrap()
        ));
        let edit = [input("a", &a), input("b", &changed)];
        let revision = ProgramCatalog::new(&edit).unwrap();
        assert!(Arc::ptr_eq(
            &a1,
            &session.settle(&revision, &[ModuleId(0)]).unwrap()
        ));
        assert!(!Arc::ptr_eq(
            &b1,
            &session.settle(&revision, &[ModuleId(1)]).unwrap()
        ));
        let three = [
            input("a", &a),
            input("b", &changed),
            input("optional", &unchanged),
        ];
        let revision = ProgramCatalog::new(&three).unwrap();
        let a2 = session.settle(&revision, &[ModuleId(0)]).unwrap();
        assert!(!Arc::ptr_eq(&a1, &a2));
        assert_eq!(
            a2.demand().modules[&ModuleId(0)]
                .initializer
                .candidates()
                .next(),
            Some(("optional", SourceAdmission::Admitted(ModuleId(2))))
        );
        let shadow = [
            input("a", &a),
            input("b", &changed),
            input("optional", &changed),
        ];
        let revision = ProgramCatalog::new(&shadow).unwrap();
        let shadowed = session.settle(&revision, &[ModuleId(0)]).unwrap();
        assert!(!Arc::ptr_eq(&a2, &shadowed));
        assert!(std::ptr::eq(
            shadowed.source(ModuleId(2)).unwrap().source(),
            Arc::as_ptr(&changed)
        ));
        assert_eq!(
            shadowed.demand(),
            &ProgramScanCache::default()
                .discover_catalog_demands(&revision, &[ModuleId(0)])
                .unwrap()
        );
        let reordered = [
            input("a", &a),
            input("optional", &changed),
            input("b", &changed),
        ];
        let revision = ProgramCatalog::new(&reordered).unwrap();
        let rebound = session.settle(&revision, &[ModuleId(0)]).unwrap();
        assert!(!Arc::ptr_eq(&shadowed, &rebound));
        assert_eq!(
            rebound.demand().modules[&ModuleId(0)]
                .initializer
                .candidates()
                .next(),
            Some(("optional", SourceAdmission::Admitted(ModuleId(1))))
        );
        let revision = ProgramCatalog::new(&one).unwrap();
        let restored = session.settle(&revision, &[ModuleId(0)]).unwrap();
        assert_eq!(a1.demand(), restored.demand());
        assert_eq!(
            restored.demand(),
            &ProgramScanCache::default()
                .discover_catalog_demands(&revision, &[ModuleId(0)])
                .unwrap()
        );
        assert_eq!(a2.source(ModuleId(2)).unwrap().name(), "optional");
        assert!(restored.source(ModuleId(2)).is_none());
    }

    #[test]
    fn settled_provider_replay_cuts_off_equal_owner_answers_and_withdraws_changed_effects() {
        let target = TargetMinor::Py312;
        let parse = |text| Arc::new(ProgramSource::parse(text, target).unwrap());
        let entry = parse("from bridge import dispatch\ndispatch()\n");
        let bridge = parse("from provider import dispatch\n");
        let effect = parse("");
        let original = parse("def dispatch():\n    if 1:\n        import effect\n    return 1\n");
        let equal = parse("def dispatch():\n    if 1:\n        import effect\n    return 2\n");
        let withdrawn = parse("def dispatch():\n    if 0:\n        import effect\n    return 2\n");
        let callback = closed_callback();
        let policy = premise_policy(&callback);
        let mut cache = ProgramScanCache::default();
        let mut previous: Option<Arc<SettledProgram>> = None;
        for (source, reached_effect, solves) in [
            (&original, true, 1),
            (&equal, true, 1),
            (&withdrawn, false, 2),
            (&original, true, 3),
        ] {
            let modules = [
                ("entry", &entry),
                ("bridge", &bridge),
                ("provider", source),
                ("effect", &effect),
            ]
            .map(|(name, source)| ProgramModule {
                name,
                source,
                context: ModuleContext {
                    module_name: Some(name),
                    is_package: false,
                },
                policy: &policy,
                opaque_activation_sources: None,
            });
            let catalog = ProgramCatalog::new(&modules).unwrap();
            let retained = cache.settle(&catalog, &[ENTRY]).unwrap();
            let fresh = ProgramScanCache::default()
                .discover_catalog_demands(&catalog, &[ENTRY])
                .unwrap();
            assert_eq!(retained.demand(), &fresh);
            assert_eq!(cache.settled.solves, solves);
            assert_eq!(
                retained.demand().modules.contains_key(&ModuleId(3)),
                reached_effect
            );
            assert!(!retained.demand().modules[&ModuleId(2)].demanded.is_empty());
            assert!(std::ptr::eq(
                retained.source(ModuleId(2)).unwrap().source(),
                Arc::as_ptr(source)
            ));
            if Arc::ptr_eq(source, &equal) {
                assert!(std::ptr::eq(
                    retained.demand(),
                    previous.as_ref().unwrap().demand()
                ));
            }
            previous = Some(retained);
        }
    }

    #[test]
    fn resident_publications_withdraw_unreached_owner_calls() {
        let sources = [
            "def run():\n    from bridge import dispatch\n    dispatch()\nrun()\n",
            "def run():\n    from bridge import dispatch\n    dispatch()\nif False:\n    run()\n",
            "from implementation import dispatch\n",
            "def dispatch():\n    pass\n",
        ];
        let target = TargetMinor::from_minor(12).unwrap();
        let revisions = sources.map(|text| Arc::new(ProgramSource::parse(text, target).unwrap()));
        let callback = closed_callback();
        let policy = premise_policy(&callback);
        let mut cache = ProgramScanCache::default();
        for (entry_version, active) in [(0, true), (0, true), (1, false), (0, true)] {
            let modules = [
                ("entry", entry_version),
                ("bridge", 2),
                ("implementation", 3),
            ]
            .map(|(name, version)| ProgramModule {
                name,
                source: &revisions[version],
                context: ModuleContext {
                    module_name: Some(name),
                    is_package: false,
                },
                policy: &policy,
                opaque_activation_sources: None,
            });
            let actual = cache.discover(&modules, &[ENTRY]).unwrap();
            assert_eq!(actual, discover_program(&modules, &[ENTRY]).unwrap());
            if active {
                let [row] = actual[&ENTRY].imported_functions.as_slice() else {
                    panic!("expected one reached lexical owner call");
                };
                assert_eq!(row.functions.len(), 1);
                assert_eq!(row.functions[0].module, ModuleId(2));
            } else {
                assert_eq!(actual.keys().copied().collect::<Vec<_>>(), [ENTRY]);
                assert!(actual[&ENTRY].imported_functions.is_empty());
            }
        }
    }

    #[test]
    fn deferred_batch_uses_each_owners_arguments_and_checks_shape_and_revision() {
        let text = concat!(
            "def pick(*, dialect):\n",
            "    return __import__(dialect)\n",
            "class Group:\n",
            "    import class_dependency\n",
            "def fixed():\n",
            "    import fixed_dependency\n",
        );
        let revision = Arc::new(ProgramSource::parse(text, TargetMinor::Py312).unwrap());
        let owners: Vec<_> = revision
            .table()
            .scopes
            .scopes
            .iter()
            .skip(1)
            .map(|scope| revision.tree.source_key(scope.node))
            .collect();
        let callback = closed_callback();
        let policy = premise_policy(&callback);
        let module = ProgramModule {
            name: "entry",
            source: &revision,
            context: ModuleContext {
                module_name: None,
                is_package: false,
            },
            policy: &policy,
            opaque_activation_sources: None,
        };
        let query = |owner, arguments| OwnerQuery {
            owner,
            arguments,
            opaque_activation_sources: None,
        };
        let spark = [(0, Box::from("spark"))];
        let duck = [(0, Box::from("duckdb"))];
        let results = module
            .scan_owners(&[
                query(owners[0], &spark),
                query(owners[0], &[]),
                query(owners[2], &[]),
                query(owners[0], &duck),
                query(owners[2], &[]),
                query(owners[0], &[]),
            ])
            .unwrap();
        assert_eq!(results[0].imports, ["spark"]);
        assert!(results[1].imports.is_empty());
        assert_eq!(results[2].imports, ["fixed_dependency"]);
        assert_eq!(results[3].imports, ["duckdb"]);
        assert_eq!(results[4].imports, ["fixed_dependency"]);
        assert_eq!(results[1], results[5]);
        let invalid = [(1, Box::from("bad"))];
        assert_eq!(
            module.scan_owners(&[query(owners[0], &invalid)]),
            Err(OwnerQueryError::InvalidArgumentSlot {
                owner: owners[0],
                slot: 1
            })
        );
        assert_eq!(
            module.scan_owners(&[query(owners[1], &spark)]),
            Err(OwnerQueryError::UnsupportedOwner(owners[1]))
        );
        let stale = SourceKey {
            line: 100,
            ..owners[0]
        };
        assert_eq!(
            module.scan_owners(&[query(stale, &[])]),
            Err(OwnerQueryError::UnknownOwner(stale))
        );
        assert!(matches!(
            ProgramSource::parse("def f():\n    nonlocal missing\n", TargetMinor::Py312),
            Err(ProgramSourceRefusal::SymbolTable(_))
        ));
    }

    #[test]
    fn resident_queries_release_withdrawn_revisions_and_refuse_a_mismatched_target() {
        let callback = closed_callback();
        let mut policy = premise_policy(&callback);
        let mut cache = ProgramScanCache::default();
        let revision =
            Arc::new(ProgramSource::parse("import old_provider\n", TargetMinor::Py312).unwrap());
        let observer = Arc::downgrade(&revision);
        let run = |cache: &mut ProgramScanCache,
                   revision: &Arc<ProgramSource>,
                   policy: &UnitPolicy<'_>| {
            let name = String::from("entry");
            let modules = [ProgramModule {
                name: &name,
                source: revision,
                context: ModuleContext {
                    module_name: Some(&name),
                    is_package: false,
                },
                policy,
                opaque_activation_sources: None,
            }];
            cache.discover(&modules, &[ENTRY])
        };
        assert_eq!(
            run(&mut cache, &revision, &policy).unwrap()[&ENTRY]
                .initializer
                .scan()
                .imports,
            ["old_provider"]
        );
        assert_eq!(
            run(&mut cache, &revision, &policy).unwrap()[&ENTRY]
                .initializer
                .scan()
                .imports,
            ["old_provider"]
        );
        assert_eq!(cache.evaluations, 1);
        drop(revision);
        assert!(observer.upgrade().is_none());

        let replacement =
            Arc::new(ProgramSource::parse("import new_provider\n", TargetMinor::Py314).unwrap());
        assert_eq!(
            run(&mut cache, &replacement, &policy).unwrap_err(),
            ProgramInputError::TargetMismatch {
                module: ENTRY,
                source: TargetMinor::Py314,
                policy_minor: 12
            },
        );
        assert_eq!(cache.evaluations, 1);
        policy.target_minor = 14;
        assert_eq!(
            run(&mut cache, &replacement, &policy).unwrap()[&ENTRY]
                .initializer
                .scan()
                .imports,
            ["new_provider"]
        );
        assert!(cache.discover(&[], &[]).unwrap().is_empty());
        assert!(cache.modules.is_empty());
    }

    #[test]
    fn cached_locals_requalify_uninterned_provider_members() {
        use crate::closed_world::cfg::NameId;

        let source = [
            ("entry", "from provider import missing\nmissing()\n"),
            ("provider", "pass\n"),
        ];
        let target = TargetMinor::from_minor(12).unwrap();
        let revisions =
            source.map(|(_, text)| Arc::new(ProgramSource::parse(text, target).unwrap()));
        assert!(
            revisions[1]
                .table()
                .names
                .find(&Box::<str>::from("missing"))
                .is_none()
        );
        let names: Vec<_> = (0..revisions[1].table().names.len())
            .map(|index| NameId::from_index(u32::try_from(index).unwrap()))
            .collect();
        let whole = closed_callback();
        let view = CallbackWritable::from_premise(Some(&[]), Some(&names), Some(&[]));
        assert!(
            names
                .iter()
                .all(|&name| whole.admits(name) == view.admits(name))
        );

        let replacement = Arc::new(ProgramSource::parse(source[1].1, target).unwrap());
        let mut cache = ProgramScanCache::default();
        for (callback, may_write) in [(&whole, false), (&view, true), (&whole, false)] {
            let policies = [premise_policy(&whole), premise_policy(callback)];
            let modules = [0, 1].map(|index| ProgramModule {
                name: source[index].0,
                source: &revisions[index],
                context: ModuleContext {
                    module_name: Some(source[index].0),
                    is_package: false,
                },
                policy: &policies[index],
                opaque_activation_sources: None,
            });
            let cached = cache.discover(&modules, &[ENTRY]).unwrap();
            assert_eq!(cached, discover_program(&modules, &[ENTRY]).unwrap());
            assert_eq!(cache.evaluations, 2);
            let [row] = cached[&ENTRY].imported_functions.as_slice() else {
                panic!("expected one published binding");
            };
            assert!(
                row.unresolved
                    .contains(&PublicationObligation::MemberMayBeAbsentAtExit)
            );
            assert_eq!(
                row.unresolved
                    .contains(&PublicationObligation::NamespaceWrites),
                may_write
            );
        }
        // Same admitted sources, new catalog indices: never cache an
        // admission or a ModuleId with the unit's source-owned facts.
        let policy = premise_policy(&whole);
        for (provider, evaluations) in [(&revisions[1], 2), (&replacement, 3)] {
            let mut modules = [1, 0].map(|index| ProgramModule {
                name: source[index].0,
                source: &revisions[index],
                context: ModuleContext {
                    module_name: Some(source[index].0),
                    is_package: false,
                },
                policy: &policy,
                opaque_activation_sources: None,
            });
            modules[0].source = provider;
            let entry = ModuleId(1);
            let cached = cache.discover(&modules, &[entry]).unwrap();
            assert_eq!(cached, discover_program(&modules, &[entry]).unwrap());
            assert_eq!(cache.evaluations, evaluations);
            assert_eq!(
                cached[&entry].imported_functions[0].provider,
                SourceAdmission::Admitted(ModuleId(0))
            );
        }
    }

    #[test]
    fn selected_intrinsic_normal_result_preserves_handler_and_requalifies_on_profile_change() {
        use crate::catalog_generated::{IdentityMask, PythonIdentity};

        let text = concat!(
            "import neutral\n",
            "from _intrinsics import require_intrinsic\n",
            "probe = require_intrinsic('molt_importlib_zip_archive_path')\n",
            "try:\n",
            "    if probe('example.zip') is not None:\n",
            "        import archive_provider\n",
            "except Exception:\n",
            "    import handled_provider\n",
        );
        let revision = Arc::new(ProgramSource::parse(text, TargetMinor::Py312).unwrap());
        let neutral = Arc::new(ProgramSource::parse("value = 1\n", TargetMinor::Py312).unwrap());
        let callback = closed_callback();
        let mut cache = ProgramScanCache::default();
        for (mask, archive, evaluations) in [
            (IdentityMask::EMPTY, true, 2),
            (
                PythonIdentity::INTRINSIC_IMPORTLIB_ZIP_ARCHIVE_PATH.mask(),
                false,
                3,
            ),
            (IdentityMask::EMPTY, true, 4),
        ] {
            let mut policy = premise_policy(&callback);
            policy.normal_none_intrinsics = mask;
            let modules = [
                ProgramModule {
                    name: "entry",
                    source: &revision,
                    context: ModuleContext {
                        module_name: Some("entry"),
                        is_package: false,
                    },
                    policy: &policy,
                    opaque_activation_sources: None,
                },
                ProgramModule {
                    name: "neutral",
                    source: &neutral,
                    context: ModuleContext {
                        module_name: Some("neutral"),
                        is_package: false,
                    },
                    policy: &policy,
                    opaque_activation_sources: None,
                },
            ];
            let catalog = ProgramCatalog::new(&modules).unwrap();
            let retained = cache.settle(&catalog, &[ENTRY]).unwrap();
            let fresh = ProgramScanCache::default()
                .settle(&catalog, &[ENTRY])
                .unwrap();
            assert_eq!(retained.demand(), fresh.demand());
            assert_eq!(cache.evaluations, evaluations);
            let imports = &retained.demand().modules[&ENTRY].initializer.scan.imports;
            assert_eq!(
                imports.iter().any(|name| name == "archive_provider"),
                archive
            );
            assert!(imports.iter().any(|name| name == "handled_provider"));
        }
    }

    #[test]
    fn cached_scans_reject_changed_consumed_callback_reads() {
        let revision = Arc::new(
            ProgramSource::parse(
                "__spec__\ncallback()\nfrom . import x\n",
                TargetMinor::Py312,
            )
            .unwrap(),
        );
        let table = revision.table();
        let spec = table.names.find("__spec__").unwrap();
        let whole = closed_callback();
        let changed = CallbackWritable::from_premise(Some(&[spec]), None, Some(&[]));
        let mut cache = ProgramScanCache::default();
        for (callback, evaluations, runtime) in [
            (&whole, 1, false),
            (&whole, 1, false),
            (&changed, 2, true),
            (&changed, 2, true),
        ] {
            let policy = premise_policy(callback);
            let modules = [ProgramModule {
                name: "p.m",
                source: &revision,
                context: ModuleContext {
                    module_name: Some("p.m"),
                    is_package: false,
                },
                policy: &policy,
                opaque_activation_sources: None,
            }];
            let cached = cache.discover(&modules, &[ENTRY]).unwrap();
            assert_eq!(cached, discover_program(&modules, &[ENTRY]).unwrap());
            assert_eq!(cache.evaluations, evaluations);
            let [site] = cached[&ENTRY].initializer.scan().sites.as_slice() else {
                panic!("expected one relative import");
            };
            assert_eq!(site.plan.requires_runtime_execution, runtime);
        }
    }

    #[test]
    fn cached_exports_distinguish_foreign_and_own_writes() {
        use crate::closed_world::scan::{ExportUncertainty, SourceAllExports};

        let source =
            "def change():\n    global __all__\n    __all__ = ['other']\n__all__ = ['entry']\n";
        let revision = Arc::new(ProgramSource::parse(source, TargetMinor::Py312).unwrap());
        let table = revision.table();
        let export = table.names.find("__all__").unwrap();
        let own = CallbackWritable::from_premise(Some(&[]), None, Some(&[export]));
        let foreign = CallbackWritable::from_premise(Some(&[export]), None, Some(&[export]));
        assert_eq!(own.admits(export), foreign.admits(export));
        let known = SourceAllExports::Known([Box::<str>::from("entry")].into());
        let unknown = SourceAllExports::Unknown(ExportUncertainty::ForeignWrite);

        let mut cache = ProgramScanCache::default();
        for (callback, expected, evaluations) in [
            (&own, &known, 1),
            (&own, &known, 1),
            (&foreign, &unknown, 2),
            (&foreign, &unknown, 2),
            (&own, &known, 3),
        ] {
            let policy = premise_policy(callback);
            let modules = [ProgramModule {
                name: "provider",
                source: &revision,
                context: ModuleContext {
                    module_name: Some("provider"),
                    is_package: false,
                },
                policy: &policy,
                opaque_activation_sources: None,
            }];
            let cached = cache.discover(&modules, &[ENTRY]).unwrap();
            assert_eq!(cached, discover_program(&modules, &[ENTRY]).unwrap());
            assert_eq!(&cached[&ENTRY].initializer.scan().all_exports, expected);
            assert_eq!(cache.evaluations, evaluations);
        }
    }

    #[test]
    fn captured_import_uses_the_binding_at_call_time() {
        let source = "target = 'early'\ndef activate():\n    __import__(target)\ntarget = 'actual'\nactivate()\ntarget = 'late'\n";
        let reached = run_program_fixture_with_callback(
            &[
                ("entry", source),
                ("early", ""),
                ("actual", ""),
                ("late", ""),
            ],
            &[ENTRY],
            &[],
            &CallbackWritable::ALL,
        )
        .unwrap();
        assert_eq!(
            reached.keys().copied().collect::<Vec<_>>(),
            [ENTRY, ModuleId(2)]
        );
        let module = &reached[&ENTRY];
        let [call] = module.initializer.scan().local_calls.as_slice() else {
            panic!("expected one exact local call");
        };
        assert!(module.owners.is_empty());
        let activation = &module.contextual_calls[&call.site];
        assert_eq!(activation.definition, call.definition);
        assert_eq!(
            activation.unit.candidates().collect::<Vec<_>>(),
            [("actual", SourceAdmission::Admitted(ModuleId(2)))]
        );
        let [site] = activation.unit.scan().sites.as_slice() else {
            panic!("expected one import site");
        };
        assert_eq!(site.request.as_ref().unwrap().name, "actual");
        assert!(activation.unit.scan().partitions.is_empty());
    }

    #[test]
    fn open_capture_or_reentrant_importer_keeps_a_runtime_site() {
        for (source, callback) in [
            (
                "target = acquire()\ndef activate():\n    __import__(target)\nactivate()\n",
                closed_callback(),
            ),
            (
                "target = 'candidate'\ndef activate():\n    callback()\n    __import__(target)\nactivate()\n",
                CallbackWritable::ALL,
            ),
        ] {
            let reached = run_program_fixture_with_callback(
                &[("entry", source), ("candidate", "")],
                &[ENTRY],
                &[],
                &callback,
            )
            .unwrap();
            assert_eq!(reached.keys().copied().collect::<Vec<_>>(), [ENTRY]);
            let module = &reached[&ENTRY];
            let [call] = module.initializer.scan().local_calls.as_slice() else {
                panic!("expected one exact initializer edge");
            };
            let [site] = module.contextual_calls[&call.site]
                .unit
                .scan()
                .sites
                .as_slice()
            else {
                panic!("expected the unresolved import site");
            };
            assert!(site.request.is_none());
            assert!(site.plan.requires_runtime && site.plan.requires_runtime_execution);
        }
    }

    #[test]
    fn relative_import_retains_runtime_package_resolution() {
        let source = "target = 'captured'\ndef activate():\n    from . import sibling\n    return target\nactivate()\n";
        let reached = run_program_fixture_with_callback(
            &[("package.entry", source), ("package.sibling", "")],
            &[ENTRY],
            &[],
            &closed_callback(),
        )
        .unwrap();
        assert_eq!(reached.keys().copied().collect::<Vec<_>>(), [ENTRY]);
        let activation = reached[&ENTRY].contextual_calls.values().next().unwrap();
        let [site] = activation.unit.scan().sites.as_slice() else {
            panic!("expected the relative statement site");
        };
        assert_eq!(site.request.as_ref().unwrap().level, 1);
        assert_eq!(site.plan.errors, [ImportError::UnknownPackage]);
        assert!(site.plan.requires_runtime);
    }

    #[test]
    fn initializer_never_specializes_across_unmodeled_callbacks() {
        for source in [
            // A truth conversion can rebind the initializer callee.
            "def activate():\n    import stale\nif flag:\n    activate()\n",
            // The discarded Boolean operation may dispatch `flag.__bool__`.
            "def activate():\n    import stale\nnot flag\nactivate()\n",
            // Dropping the named binding can run the displaced object's finalizer.
            "victim = acquire()\ndef activate():\n    import stale\ndel victim\nactivate()\n",
            // A callback may install a shadowed value before the def's store.
            "import callback\ndef activate():\n    import stale\nactivate()\n",
            // The clobber on the exceptional edge may change the callee.
            // Both normal truth outcomes break. A raising truth callback
            // reaches the handler directly from the branch.
            "while True:\n    def activate():\n        import stale\n    try:\n        if flag:\n            break\n        else:\n            break\n        break\n    except:\n        activate()\n        break\n",
            "def activate():\n    import stale\ntry:\n    callback()\nexcept:\n    activate()\n",
        ] {
            let reached = run_program_fixture_with_callback(
                &[("entry", source), ("stale", "")],
                &[ENTRY],
                &[],
                &CallbackWritable::ALL,
            )
            .unwrap();
            let module = &reached[&ENTRY];
            assert!(module.initializer.scan().local_calls.is_empty(), "{source}");
            assert!(module.owners.is_empty(), "{source}");
            assert!(module.contextual_calls.is_empty(), "{source}");
            assert!(!reached.contains_key(&ModuleId(1)), "{source}");
        }

        for source in [
            "target = 'stale'\ndef activate():\n    if flag:\n        __import__(target)\nactivate()\n",
            "target = 'stale'\ndef activate():\n    victim = acquire()\n    del victim\n    __import__(target)\nactivate()\n",
        ] {
            let reached = run_program_fixture_with_callback(
                &[("entry", source), ("stale", "")],
                &[ENTRY],
                &[],
                &CallbackWritable::ALL,
            )
            .unwrap();
            let module = &reached[&ENTRY];
            assert_eq!(module.initializer.scan().local_calls.len(), 1, "{source}");
            assert!(module.contextual_calls.is_empty(), "{source}");
            assert!(!reached.contains_key(&ModuleId(1)), "{source}");
        }
    }

    #[test]
    fn contextual_scans_isolate_the_same_owner_and_its_eager_class() {
        let source = concat!(
            "choice = option is None\n",
            "def activate():\n",
            "    class Reader:\n",
            "        __import__(target)\n",
            "if choice:\n",
            "    target = 'left'\n",
            "    activate()\n",
            "else:\n",
            "    target = 'right'\n",
            "    activate()\n",
        );
        let callback = closed_callback();
        let tree = tree_of(source, 12);
        let table = module_table(&tree, TargetMinor::from_minor(12).unwrap());
        let context = ModuleContext {
            module_name: Some("entry"),
            is_package: false,
        };
        let policy = UnitPolicy {
            callback: &callback,
            canonical_imports: true,
            noncanonical_imports: &[],
            callback_member_writes: Default::default(),
            entry_invalid_members: Default::default(),
            normal_none_intrinsics: Default::default(),
            foreign_writes_builtins: false,
            target_minor: 12,
            target_sys_platform: None,
            native_class_preparation: false,
            activation_arguments: &[],
            code_rebinding: CodeRebinding::Closed,
        };
        let mut evaluation = ModuleEvaluation::new(&tree, &table, &policy);
        let scan = |evaluation: &mut ModuleEvaluation<'_>, unit| {
            scan_unit(&tree, &table, evaluation, &context, unit, None)
        };
        let initial = scan(&mut evaluation, ScanUnit::Module).unwrap();
        let [left, right] = initial.local_calls.as_slice() else {
            panic!("expected both mutually exclusive initializer sites");
        };
        assert_eq!(left.definition, right.definition);
        let owner = ScanUnit::Owner(left.definition);
        let baseline = scan(&mut evaluation, owner).unwrap();
        assert!(baseline.imports.is_empty());
        assert_eq!(baseline.partitions.len(), 1);
        for (call, name) in [(left, "left"), (right, "right")] {
            let activated = evaluation
                .with_initializer_activation(call.site, call.definition, |evaluation| {
                    scan(evaluation, owner)
                })
                .unwrap();
            assert_eq!(activated.imports, [name]);
            assert!(activated.partitions.is_empty());
            assert_eq!(scan(&mut evaluation, owner).unwrap(), baseline);
        }
        let reached = run_program_fixture_with_callback(
            &[("entry", source), ("left", ""), ("right", "")],
            &[ENTRY],
            &[],
            &callback,
        )
        .unwrap();
        assert_eq!(reached[&ENTRY].contextual_calls.len(), 2);
        assert_eq!(
            reached.keys().copied().collect::<Vec<_>>(),
            [ENTRY, ModuleId(1), ModuleId(2)]
        );
    }
}
