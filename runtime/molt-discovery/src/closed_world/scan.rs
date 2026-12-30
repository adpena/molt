//! The scan projection (`python_import_scan._collect_imports`): what one
//! scan unit's execution imports and declares, read from the solved
//! transfer.
//!
//! A unit is a module body at import or one activation of a function,
//! lambda or generator expression body (a `source_owner` scan). It projects
//! the import statements and absolute import calls the unit executes: their
//! candidate modules (`imports`), star-import modules, the source binding
//! each alias or call publishes, the site of each import statement alias
//! and import call (`source_sites`), and the callable declarations its
//! execution makes
//! (`source_values.declarations`). A statement executes when its block is
//! reachable from the unit's entry with every conditional edge pruned by
//! static truth (`ModuleImportFlow.may_execute`); a class body executes when
//! its definition does. A nested function body never executes in its
//! definer's unit.

use crate::SourceKind;
use crate::symtable::BindingId;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, OnceLock};

use crate::catalog_generated::{
    IMPORT_CALLABLE_IDENTITIES, ImportArgumentRole, ImportBehavior, ImportCallable,
    SOURCE_CALLABLE_IDENTITIES, import_callable,
};
use crate::closed_world::cfg::{Cfg, Event, Terminator};
pub use crate::closed_world::exports::{ExportUncertainty, SourceAllExports};
use crate::closed_world::partitions::{CallEvidence, ParameterClass, activation_partition};
use crate::closed_world::regions::{
    RegionExtent, RegionPhase, execution_regions, visit_import_regions,
};
use crate::closed_world::scope::{ScopeId, ScopeKind, ScopeTree};
use crate::closed_world::table::ModuleTable;
use crate::closed_world::transfer::{
    FromList, LoaderImportAnchor, MemberCall, ModuleEvaluation, RuntimeValue, SourceAttribute,
    SourceCall, SourceClass, SourceElement, decorator_application, is_loaded,
};
use crate::facts::result::DemandPhase;
use crate::tree::{ImportMode, Node, NodeId, SourceKey, Tree};
use crate::value::Scalar;
use molt_codegen_abi::NameId;
use molt_python_identity::{IdentityMask, PythonIdentity};

/// The import context of the scanned module (`ModuleImportContext`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleContext<'a> {
    /// `None` for the entry script.
    pub module_name: Option<&'a str>,
    pub is_package: bool,
}

impl ModuleContext<'_> {
    pub(super) fn package(&self) -> Option<&str> {
        let name = self.module_name?;
        Some(if self.is_package {
            name
        } else {
            name.rsplit_once('.')?.0
        })
    }
}

/// One alias's source binding (`_SourceImportBinding`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceBinding {
    pub alias: SourceKey,
    pub bases: Vec<String>,
    pub member: ImportedMember,
}

/// What an import alias binds of its base modules.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportedMember {
    /// The module itself: `import a.b`, or a module an import call returns.
    Module,
    /// Every public name: `from m import *`.
    All,
    /// One member: `from m import x`.
    Name(Box<str>),
}

impl ImportedMember {
    fn of(member: &str) -> Self {
        if member == "*" {
            ImportedMember::All
        } else {
            ImportedMember::Name(member.into())
        }
    }

    /// The `from` spelling, for the Python parity fixtures.
    pub fn spelling(&self) -> Option<&str> {
        match self {
            ImportedMember::Module => None,
            ImportedMember::All => Some("*"),
            ImportedMember::Name(name) => Some(name),
        }
    }
}

/// The code one scan projects (`_collect_imports`' `source_owner`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanUnit {
    /// The module body at import (`source_owner=None`).
    Module,
    /// One activation of the function, lambda or generator expression
    /// defined by this node.
    Owner(NodeId),
}

/// What an import request is (`ImportOperationKind`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportRequestKind {
    Statement,
    /// `importlib.import_module` or `importlib.util.find_spec`.
    ImportModule,
    /// `__import__`.
    DunderImport,
}

impl ImportRequestKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ImportRequestKind::Statement => "statement",
            ImportRequestKind::ImportModule => "import_module",
            ImportRequestKind::DunderImport => "dunder_import",
        }
    }
}

/// One import operation with the captured operands this scan can project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportRequest {
    pub kind: ImportRequestKind,
    pub name: String,
    pub level: u32,
    pub fromlist: Vec<String>,
    /// The `globals` operand of a possible `__import__` call.
    pub globals: ImportGlobals,
    /// The value an `import_module` call's `package` operand captures.
    pub package_argument: Option<MetadataValue>,
    /// A `__import__` level operand of a type that must raise.
    pub level_is_invalid: bool,
}

/// The supplied globals mapping and the metadata its capture establishes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportGlobals {
    Omitted,
    Supplied,
    Captured(ImportGlobalsState),
}

/// Metadata fields read by the relative import protocol. `None` marks an
/// absent field, distinct from a present Python `None` value.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportGlobalsState {
    pub package: Option<MetadataValue>,
    pub spec_parent: Option<MetadataValue>,
    pub name: Option<MetadataValue>,
    pub has_path: bool,
}

impl ImportGlobals {
    /// A supplied mapping is never evidence for the lexical package.
    fn package(&self) -> Result<&str, ImportError> {
        match self {
            ImportGlobals::Captured(state) => match &state.package {
                Some(MetadataValue::Known(package)) => Ok(package.as_str()),
                Some(MetadataValue::Invalid) => Err(ImportError::InvalidPackage),
                Some(MetadataValue::Unknown) => Err(ImportError::UnknownPackage),
                None | Some(MetadataValue::None) => match (&state.spec_parent, &state.name) {
                    (None | Some(MetadataValue::None), Some(MetadataValue::Known(name))) => {
                        Ok(if state.has_path {
                            name.as_str()
                        } else {
                            name.rsplit_once('.').map_or("", |(parent, _)| parent)
                        })
                    }
                    _ => Err(ImportError::UnknownPackage),
                },
            },
            ImportGlobals::Omitted => Err(ImportError::NoParent),
            ImportGlobals::Supplied => Err(ImportError::UnknownPackage),
        }
    }

    /// Capture metadata from a fresh dictionary whose keys are proved.
    /// Later writes in the display replace earlier values for the same key.
    /// Unknown keys and unpacking leave the mapping's metadata unprojected.
    fn from_operand(
        tree: &Tree,
        evaluation: &mut ModuleEvaluation<'_>,
        node: Option<NodeId>,
    ) -> Self {
        let Some(node) = node else {
            return Self::Omitted;
        };
        let Node::Dict { keys, values } = tree.node(node) else {
            return Self::Supplied;
        };
        let mut state = ImportGlobalsState::default();
        for (key, &value) in keys.iter().zip(values) {
            let Some(key) = key.and_then(|key| import_name_value(tree, evaluation, key)) else {
                return Self::Supplied;
            };
            let Scalar::Str(key) = key else {
                continue;
            };
            let Some(key) = key.as_utf8() else {
                continue;
            };
            match key {
                "__package__" => state.package = Some(evaluation.metadata_value(value)),
                "__name__" => state.name = Some(evaluation.metadata_value(value)),
                "__spec__" => {
                    state.spec_parent = Some(match tree.node(value) {
                        Node::Constant {
                            value: crate::tree::Constant::None,
                        } => MetadataValue::None,
                        Node::Constant { .. } => MetadataValue::Invalid,
                        _ => MetadataValue::Unknown,
                    });
                }
                "__path__" => state.has_path = true,
                _ => {}
            }
        }
        Self::Captured(state)
    }
}

/// An import metadata value captured from an operand
/// (`StaticMetadataValue`): a known string, `None`, or unknown.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum MetadataValue {
    Known(String),
    None,
    /// A value of another known kind, which an import rejects.
    Invalid,
    Unknown,
}

impl MetadataValue {
    /// `(kind, value)` as the scan payload spells it.
    pub fn parts(&self) -> (&'static str, Option<&str>) {
        match self {
            MetadataValue::Known(value) => ("known", Some(value)),
            MetadataValue::None => ("none", None),
            MetadataValue::Invalid => ("invalid", None),
            MetadataValue::Unknown => ("unknown", None),
        }
    }
}

/// The graph candidates of one request (`StaticImportPlan`). This port
/// plans proven requests (no error) and requests that need runtime custody.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportPlan {
    pub modules: Vec<String>,
    /// Why the request cannot import, in name order.
    pub errors: Vec<ImportError>,
    pub requires_runtime: bool,
    pub requires_runtime_execution: bool,
}

/// Why a static import request cannot import (`ImportResolutionError`):
/// the errors an absolute or package-anchored request plans.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ImportError {
    BeyondTop,
    EmptyName,
    InvalidPackage,
    NoParent,
    UnknownPackage,
}

impl ImportError {
    pub fn as_str(self) -> &'static str {
        match self {
            ImportError::BeyondTop => "beyond_top",
            ImportError::EmptyName => "empty_name",
            ImportError::InvalidPackage => "invalid_package",
            ImportError::NoParent => "no_parent",
            ImportError::UnknownPackage => "unknown_package",
        }
    }
}

impl ImportPlan {
    fn proven(modules: Vec<String>) -> Self {
        ImportPlan {
            modules,
            errors: Vec::new(),
            requires_runtime: false,
            requires_runtime_execution: false,
        }
    }

    fn failed(error: ImportError) -> Self {
        Self {
            modules: Vec::new(),
            errors: vec![error],
            requires_runtime: error == ImportError::UnknownPackage,
            requires_runtime_execution: false,
        }
    }

    /// The plan of a site whose request is unknown until run time.
    fn runtime() -> Self {
        ImportPlan {
            modules: Vec::new(),
            errors: Vec::new(),
            requires_runtime: true,
            requires_runtime_execution: true,
        }
    }
}

/// One executed import operation (`SourceImportSite`): a statement alias,
/// or an import call (`request` `None` when its operands decide it only at
/// run time).
///
/// Relative statements that climb past the top-level package and relative
/// `__import__` calls still need additional error or globals-state modeling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportSite {
    pub source: SourceKey,
    pub request: Option<ImportRequest>,
    pub plan: ImportPlan,
    /// The plan without the fromlist (`owner_plan`).
    pub owner_plan: ImportPlan,
    /// `(asname or name, name)` per alias of a `from` import.
    pub bindings: Vec<(String, String)>,
    /// A known star survives an open request. This is a file obligation,
    /// independent of the owner's static binding and the call's return.
    witnessed_star: Option<Box<[String]>>,
}

impl ImportSite {
    fn record_star_owners(&mut self, star: Option<Vec<String>>) {
        self.witnessed_star = star.map(|mut owners| {
            owners.sort_unstable();
            owners.dedup();
            owners.into_boxed_slice()
        });
    }

    pub fn star_owners(&self) -> Option<&[String]> {
        self.witnessed_star.as_deref().or_else(|| {
            self.request
                .as_ref()
                .filter(|request| request.fromlist.iter().any(|member| member == "*"))
                .map(|_| self.owner_plan.modules.as_slice())
        })
    }

    /// A site whose request resolves statically to `name` and `fromlist`.
    fn proven(source: SourceKey, request: ImportRequest, base: &str) -> Self {
        let members: Vec<&str> = request.fromlist.iter().map(String::as_str).collect();
        ImportSite {
            source,
            plan: ImportPlan::proven(candidates(base, &members)),
            owner_plan: ImportPlan::proven(candidates(base, &[])),
            request: Some(request),
            bindings: Vec::new(),
            witnessed_star: None,
        }
    }

    /// Bind only an exact request. The full and owner plans share resolution.
    fn call(source: SourceKey, request: ImportRequest) -> Self {
        let (mut plan, mut owner_plan) = match request.call_base() {
            Ok(base) => {
                let members: Vec<_> = request.fromlist.iter().map(String::as_str).collect();
                let modules = candidates(&base, &members);
                (
                    ImportPlan::proven(modules),
                    ImportPlan::proven(vec![base.into_owned()]),
                )
            }
            Err(error) => (ImportPlan::failed(error), ImportPlan::failed(error)),
        };
        if request.level > 0 && plan.errors.is_empty() {
            plan.requires_runtime_execution = true;
            owner_plan.requires_runtime_execution = true;
        }
        Self {
            source,
            request: Some(request),
            plan,
            owner_plan,
            bindings: Vec::new(),
            witnessed_star: None,
        }
    }

    /// `record_site(node, None)`.
    fn runtime(source: SourceKey) -> Self {
        ImportSite {
            source,
            request: None,
            plan: ImportPlan::runtime(),
            owner_plan: ImportPlan::runtime(),
            bindings: Vec::new(),
            witnessed_star: None,
        }
    }
}

/// What a function's activation returns (`FunctionKind`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum FunctionKind {
    Sync,
    Async,
    Generator,
    AsyncGenerator,
}

impl FunctionKind {
    pub(crate) fn from_flags(is_async: bool, yields: bool) -> Self {
        match (is_async, yields) {
            (false, false) => Self::Sync,
            (false, true) => Self::Generator,
            (true, false) => Self::Async,
            (true, true) => Self::AsyncGenerator,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            FunctionKind::Sync => "sync",
            FunctionKind::Async => "async",
            FunctionKind::Generator => "gen",
            FunctionKind::AsyncGenerator => "asyncgen",
        }
    }
}

/// The callable shape a definition's execution declares
/// (`PythonSourceCallableDeclaration`, `_declare_function`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Declaration {
    pub owner: SourceKey,
    pub kind: FunctionKind,
    /// Positional-only then positional-or-keyword parameters.
    pub positional: Vec<SourceKey>,
    pub vararg: Option<SourceKey>,
    /// Positional-or-keyword then keyword-only parameters, by name.
    pub keywords: Vec<(String, SourceKey)>,
    pub kwarg: Option<SourceKey>,
    /// The parameters without a default, in key order.
    pub required: Vec<SourceKey>,
}

/// A named definition already classified by the source symbol-table pass.
pub(crate) struct CallableDeclaration {
    pub kind: FunctionKind,
    declaration: OnceLock<Option<Box<Declaration>>>,
}

impl CallableDeclaration {
    pub(crate) fn new(kind: FunctionKind) -> Self {
        Self {
            kind,
            declaration: OnceLock::new(),
        }
    }

    pub(crate) fn get(&self, tree: &Tree, owner: NodeId) -> Option<&Declaration> {
        self.declaration
            .get_or_init(|| {
                let arguments = match tree.node(owner) {
                    Node::FunctionDef { args, .. } | Node::Lambda { args, .. } => Some(*args),
                    Node::GeneratorExp { .. } => None,
                    _ => return None,
                };
                Some(Box::new(declaration_shape(
                    tree,
                    tree.source_key(owner),
                    self.kind,
                    arguments,
                )))
            })
            .as_deref()
    }
}

/// What one activation returns and yields (`PythonFunctionResult`): the
/// source origins of its values, each set in key order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FunctionResult {
    pub owner: SourceKey,
    pub returned: Vec<SourceKey>,
    pub returned_exposed: Vec<SourceKey>,
    pub yielded: Vec<SourceKey>,
    pub yielded_exposed: Vec<SourceKey>,
    /// Every completion returns a call's own value: no fall-through, at
    /// least one executed `return`, and each returns a call whose value's
    /// only origin is that call.
    pub returns_calls_only: bool,
}

/// A reachable initializer call whose callee is a specific local synchronous
/// function. Both nodes belong to the scanned module's canonical tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalFunctionCall {
    pub site: NodeId,
    pub definition: NodeId,
}

/// Whether the module initializer can complete normally.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct InitializerFlow {
    pub normal_exit: bool,
}

/// What one scan unit's execution imports and declares.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UnitScan {
    pub(super) body: Arc<UnitBody>,
    /// The calls whose receiver may be an instance, which the program
    /// dispatches by member name, in key order.
    pub member_calls: Vec<Arc<MemberCall>>,
    /// The calls of source callables in the unit's region, in key order
    /// (`source_values.calls`).
    pub calls: Vec<Arc<SourceCall>>,
    /// What each call of a source callable would import if it were an
    /// import callable, in evaluation order (`source_values.call_imports`).
    pub call_imports: Vec<CallImport>,
    /// The demands the unit's execution makes of source values
    /// (`source_demands`). A set: the consumer joins each incidence once and
    /// drains to a fixed point, so the order carries no meaning.
    pub demands: Arc<[SourceDemand]>,
}

impl std::ops::Deref for UnitScan {
    type Target = UnitBody;

    fn deref(&self) -> &Self::Target {
        &self.body
    }
}

/// Body facts apart from contextual call and demand columns. Their
/// equality is checked independently because a new argument can change
/// a call without changing the rest of the transfer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UnitBody {
    pub imports: Vec<String>,
    /// A reachable call may invoke the runtime import protocol.
    pub uses_runtime_import_protocol: bool,
    /// A loaded expression may expose the runtime import cache.
    pub reads_import_cache: bool,
    /// An operand exposure consulted the opaque activation premise.
    pub read_opaque: bool,
    /// The module-level export proof shared by its initializer and owner scans.
    pub all_exports: SourceAllExports,
    /// The list that a package's initializer itself leaves (its own unit). A
    /// star import runs with it unless other code replaced it, so its names are
    /// files that the program can need. `all_exports` is the proof that no other
    /// code replaces it.
    pub initializer_exports: Option<Arc<[Box<str>]>>,
    pub star_modules: Vec<String>,
    /// The module globals that can only hold a class whose creation facts
    /// hold, in name-table order (a module initializer's unit).
    pub classes_exported: Vec<(Box<str>, super::transfer::SourceCreation)>,
    pub bindings: Vec<SourceBinding>,
    pub sites: Vec<ImportSite>,
    /// In source-key order, the unit's owner first among equals.
    pub declarations: Vec<Declaration>,
    /// A function or lambda owner's result (`source_values.functions`).
    pub function: Option<FunctionResult>,
    /// Member reads of source values in the unit's region, in key order
    /// (`source_values.attributes`).
    pub attributes: Vec<SourceAttribute>,
    pub(super) runtime_values: Vec<(SourceKey, RuntimeValue)>,
    /// The imported names that can give a native import object.
    pub(super) importer_names: Vec<NameId>,
    /// The unit makes a template string.
    pub(super) makes_template: bool,
    /// The member facts of each class statement executed in the unit's
    /// region, in key order.
    pub classes: Vec<SourceClass>,
    /// Each evaluated expression in the unit's region that may be a source
    /// callable, with those identities, in key order
    /// (`source_values.callables`).
    pub callables: Vec<(SourceKey, IdentityMask)>,
    /// The source elements read in the unit's region, in key order
    /// (`source_values.elements`).
    pub elements: Vec<SourceElement>,
    /// A `def` or `lambda` owner's argument classes, unless the scan binds
    /// activation arguments (`source_values.activation_partitions`).
    pub partitions: Vec<(SourceKey, Vec<ParameterClass>)>,
    /// The member writes the unit's execution makes on a source receiver,
    /// in evaluation order (`source_values.attribute_writes`).
    pub attribute_writes: Vec<AttributeWrite>,
    /// Origins whose namespace is observed without a finite member name.
    pub open_members: Vec<SourceKey>,
    /// Reads and stores of the runtime module registry, including aliases.
    pub registry: Vec<RegistryAccess>,
    /// Values stored directly into module slots by reached global statements.
    pub(super) global_stores: Vec<(Box<str>, Vec<SourceKey>)>,
    pub(super) unary_invocations: Vec<(SourceKey, MappingOperand)>,
    /// Exact local callees of reachable initializer sites, in evaluation order.
    pub local_calls: Vec<LocalFunctionCall>,
    pub(super) initializer_flow: Option<InitializerFlow>,
    /// Reached sites of the source and member calls above. Other call
    /// expressions cannot add an edge to the cross-module flow.
    pub(super) reached_call_sites: Vec<SourceKey>,
    /// Each `await` or `yield from` of a source value in the unit's region,
    /// with that value's origins, in key order (`source_values.completions`).
    pub completions: Vec<(SourceKey, Vec<SourceKey>)>,
}

/// One demand of a source value (`_SourceValueDemand`): why the value's
/// deferred code may run, with the call's operand count, the scanned owner
/// and the argument call that reaches it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SourceDemand {
    pub source: SourceKey,
    pub phase: DemandPhase,
    pub argument_count: Option<u32>,
    pub owner: Option<SourceKey>,
    pub argument_call: Option<SourceKey>,
    /// The program can discharge this exposure by closing this call's targets.
    pub(super) projected_call: Option<SourceKey>,
}

/// A conditional import plan of a source call and its returned-value
/// provenance (`SourceImportCall`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallImport {
    /// The import callables of the plan's signature group.
    pub identities: IdentityMask,
    pub site: ImportSite,
    pub returned_modules: Vec<String>,
    pub returned_sources: Vec<SourceKey>,
    pub returned_exposed: Vec<SourceKey>,
}

/// A member store or delete on a source receiver, or a `setattr` or
/// `delattr` call with a source receiver (`SourceAttributeWrite`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttributeWrite {
    pub source: SourceKey,
    /// The scanned owner (`None` for the module body).
    pub owner: Option<SourceKey>,
    /// The receiver's source origins, in key order.
    pub receivers: Vec<SourceKey>,
    /// Direct values assigned to this field, consumed when its name is selected.
    pub stored: Vec<SourceKey>,
    /// The member names, when finite.
    pub names: Option<Vec<Box<str>>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegistryAccess {
    Read(Option<Box<str>>, SourceKey),
    Write(Option<Box<str>>, Vec<SourceKey>),
}

/// The operand of an exact unary observation cannot escape via the
/// return value. A second, unresolved execution loses the proof.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MappingOperand {
    Observed,
    Open,
}

pub fn is_compiler_intrinsics_module(module: &str) -> bool {
    module == "_intrinsics" || module.ends_with("._intrinsics")
}

/// An ordinary absolute member declaration binds compiler-provided
/// values directly. A deferred binding must still force its provider.
/// Star imports have no individual member binding and remain subject
/// to each consumer's star-import policy.
#[derive(Clone, Copy)]
pub struct CompilerImport(());

impl CompilerImport {
    pub fn of(declaration: &Node) -> Option<Self> {
        if let Node::ImportFrom {
            module: Some(module),
            level: 0,
            ..
        } = declaration
            && ImportMode::of(declaration) == Some(ImportMode::Ordinary)
            && is_compiler_intrinsics_module(module)
        {
            return Some(Self(()));
        }
        None
    }

    /// An unlisted member has the inert value None.
    pub fn callable(self, member: &str) -> Option<crate::catalog_generated::CompilerIntrinsic> {
        crate::catalog_generated::compiler_intrinsic_callable(member)
    }
}

/// `static_import_candidates`.
fn candidates(base: &str, names: &[&str]) -> Vec<String> {
    if base.is_empty() {
        return Vec::new();
    }
    std::iter::once(base.to_owned())
        .chain(
            names
                .iter()
                .filter(|name| !name.is_empty() && **name != "*")
                .map(|name| format!("{base}.{name}")),
        )
        .collect()
}

fn import_members<'tree>(tree: &'tree Tree, aliases: &[NodeId]) -> Vec<&'tree str> {
    aliases
        .iter()
        .filter_map(|&alias| match tree.node(alias) {
            Node::Alias { name, .. } => Some(name.as_ref()),
            _ => None,
        })
        .collect()
}

/// The absolute base of a relative import, or `None` when it climbs past
/// the top-level package.
fn relative_base(context: &ModuleContext<'_>, level: u32, module: Option<&str>) -> Option<String> {
    package_relative_name(context.package()?, level as usize, module.unwrap_or(""))
}

pub fn package_relative_name(mut package: &str, level: usize, module: &str) -> Option<String> {
    for _ in 1..level {
        package = package.rsplit_once('.')?.0;
    }
    if package.is_empty() {
        return None;
    }
    let mut base =
        String::with_capacity(package.len() + usize::from(!module.is_empty()) + module.len());
    base.push_str(package);
    if !module.is_empty() {
        base.push('.');
        base.push_str(module);
    }
    Some(base)
}

/// What a walk of one graph's edges asks of its evaluation.
pub(super) trait FlowFacts {
    fn test_truth(&mut self, test: NodeId) -> Option<bool>;
    /// Whether the import-only suite that `handler` guards always succeeds.
    fn suite_succeeded(&self, handler: super::cfg::BlockId) -> bool;
}

impl FlowFacts for ModuleEvaluation<'_> {
    fn test_truth(&mut self, test: NodeId) -> Option<bool> {
        self.truth(test)
    }

    fn suite_succeeded(&self, handler: super::cfg::BlockId) -> bool {
        self.import_succeeded(handler)
    }
}

/// The blocks of `cfg` reachable from its entry, with each conditional edge
/// whose test has a static truth pruned to the taken side.
pub(super) fn reachable_blocks(cfg: &Cfg, evaluation: &mut impl FlowFacts) -> Vec<bool> {
    let mut seen = vec![false; cfg.blocks.len()];
    let mut work = vec![cfg.entry];
    while let Some(block) = work.pop() {
        if std::mem::replace(&mut seen[block.index()], true) {
            continue;
        }
        let data = &cfg.blocks[block.index()];
        if let Some(handler) = data.exception {
            // A disjoint exception bypasses the inner handlers, but can still
            // reach an outer handler, finally suite or context manager exit.
            let target = cfg
                .import_suites
                .iter()
                .find(|suite| suite.dispatch == handler)
                .filter(|_| evaluation.suite_succeeded(handler))
                .map_or(handler, |suite| suite.unhandled);
            work.push(target);
        }
        match &data.terminator {
            Terminator::Branch { test, then, orelse } => match evaluation.test_truth(*test) {
                Some(true) => work.push(*then),
                Some(false) => work.push(*orelse),
                None => work.extend([*then, *orelse]),
            },
            _ => work.extend(cfg.successors(block)),
        }
    }
    seen
}

/// The event nodes the execution of `root`'s body reaches: its own and
/// those of every class body and generator expression body whose
/// definition it reaches (the scan visits a generator expression's body
/// where the expression is evaluated; list, set and dict comprehensions are
/// already inline in their parent's graph). The last result says whether the
/// root's fall-through completion is reachable.
pub(super) fn executed_nodes(
    table: &ModuleTable,
    evaluation: &mut ModuleEvaluation<'_>,
    root: ScopeId,
) -> (HashSet<NodeId>, HashSet<ScopeId>, bool) {
    let mut executed = HashSet::new();
    let mut scopes = HashSet::new();
    let mut work = vec![root];
    let mut normal_exit = false;
    while let Some(scope) = work.pop() {
        if !scopes.insert(scope) {
            continue;
        }
        let cfg = table.graphs[scope.0 as usize].cfg();
        let reachable = reachable_blocks(cfg, evaluation);
        if scope == root {
            normal_exit = cfg.exit.is_some_and(|exit| reachable[exit.index()]);
        }
        for (block, live) in cfg.blocks.iter().zip(reachable) {
            if !live {
                continue;
            }
            for event in &block.events {
                let node = match event {
                    Event::Read { node, .. }
                    | Event::Write { node, .. }
                    | Event::Delete { node, .. }
                    | Event::Effect { node, .. }
                    | Event::Define { node } => *node,
                };
                executed.insert(node);
                if let Event::Define { node } = event
                    && let Some(child) = table.scopes.scope_of(*node)
                    && matches!(
                        table.scopes.scopes[child.0 as usize].kind,
                        ScopeKind::Class | ScopeKind::Comprehension
                    )
                {
                    work.push(child);
                }
            }
        }
    }
    (executed, scopes, normal_exit)
}

/// What `unit`'s execution imports and declares. `None` when an owner
/// unit names no function, lambda or generator expression scope.
///
/// `opaque` is the unit's premise of opaque activations
/// (`opaque_activation_sources`, `None` when absent): it chooses how a
/// call of proven source functions exposes its operands, so units that
/// differ only there share one evaluation.
pub fn scan_unit(
    tree: &Tree,
    table: &ModuleTable,
    evaluation: &mut ModuleEvaluation<'_>,
    context: &ModuleContext<'_>,
    unit: ScanUnit,
    opaque: Option<&[SourceKey]>,
) -> Option<UnitScan> {
    let root = match unit {
        ScanUnit::Module => ScopeId::MODULE,
        ScanUnit::Owner(owner) => table.scopes.scope_of(owner)?,
    };
    let (executed, mut scopes, normal_exit) = executed_nodes(table, evaluation, root);
    let mut declared = executed.clone();
    if let ScanUnit::Owner(owner) = unit
        && let Some(definer) = table.scopes.scope(root).parent
    {
        // The owner's decorators, defaults and annotations ran in its
        // definer when its definition executed: the definitions they hold
        // are declared within the owner's region (`in_region`). The
        // definer's own definers run too (the unit's binding path).
        let region: HashSet<NodeId> = tree.walk(owner).into_iter().collect();
        let (definer_nodes, definer_scopes, _) = executed_nodes(table, evaluation, definer);
        declared.extend(
            definer_nodes
                .into_iter()
                .filter(|node| region.contains(node)),
        );
        scopes.extend(definer_scopes);
        let mut ancestor = table.scopes.scope(definer).parent;
        while let Some(scope) = ancestor {
            scopes.insert(scope);
            ancestor = table.scopes.scope(scope).parent;
        }
    }
    let mut annotations: Vec<_> = declared
        .iter()
        .filter_map(|node| table.scopes.annotation_scope(*node))
        .collect();
    annotations.sort_unstable();
    while let Some(annotation) = annotations.pop() {
        if !scopes.insert(annotation) {
            continue;
        }
        let (nodes, annotation_scopes, _) = executed_nodes(table, evaluation, annotation);
        annotations.extend(
            nodes
                .iter()
                .filter_map(|node| table.scopes.annotation_scope(*node)),
        );
        declared.extend(nodes);
        scopes.extend(annotation_scopes);
    }
    evaluation.solve_scopes(&scopes);
    let declarations = declarations(tree, table, &declared, unit);
    let (callables, reads_import_cache) = source_reads(tree, evaluation, &declared);
    let function = match unit {
        ScanUnit::Owner(owner) => function_result(tree, table, evaluation, &executed, owner, root),
        ScanUnit::Module => None,
    };
    let mut projector = Projector {
        tree,
        projection: Projection::Selected(&executed),
        evaluation,
        context,
        out: UnitBody::default(),
    };
    match unit {
        ScanUnit::Module => {
            if let Node::Module { body } = tree.node(Tree::ROOT) {
                projector.body(body);
            }
        }
        ScanUnit::Owner(owner) => match tree.node(owner) {
            Node::FunctionDef { body, .. } => projector.body(body),
            // An expression body's calls belong to no statement of the unit.
            Node::Lambda { body, .. } => projector.expression_call_imports(*body, root),
            Node::GeneratorExp { .. } => projector.expression_call_imports(owner, root),
            _ => return None,
        },
    }
    let mut out = projector.out;
    out.all_exports = evaluation.all_exports();
    if unit == ScanUnit::Module && context.is_package {
        let left = match &out.all_exports {
            SourceAllExports::Unknown(super::exports::ExportUncertainty::ForeignWrite) => {
                super::exports::initializer(tree, table, evaluation)
            }
            proven => proven.clone(),
        };
        if let SourceAllExports::Known(names) = left {
            out.initializer_exports = Some(names);
        }
    }
    if unit == ScanUnit::Module {
        out.classes_exported = evaluation.exported_classes();
    }
    out.declarations = declarations;
    out.function = function;
    let region = match unit {
        ScanUnit::Module => None,
        ScanUnit::Owner(owner) => Some(tree.source_key(owner)),
    };
    out.callables = callables;
    out.reads_import_cache = reads_import_cache;
    let generated;
    let roots: &[NodeId] = match unit {
        ScanUnit::Module => match tree.node(Tree::ROOT) {
            Node::Module { body } => body,
            _ => &[],
        },
        ScanUnit::Owner(owner) => match tree.node(owner) {
            Node::FunctionDef { body, .. } => body,
            Node::Lambda { body, .. } => std::slice::from_ref(body),
            Node::GeneratorExp { .. } => {
                generated =
                    crate::lexical::regions(tree, owner, table.scopes.annotation_execution).body;
                &generated
            }
            _ => &[],
        },
    };
    let regions = execution_regions(
        tree,
        evaluation,
        roots,
        unit == ScanUnit::Module,
        table.scopes.annotation_execution,
    );
    let mut calls = Vec::new();
    for &(node, phase) in &regions {
        match tree.node(node) {
            Node::Call { func, .. }
                if phase == RegionPhase::Evaluate && executed.contains(&node) =>
            {
                calls.push((node, *func));
                out.reached_call_sites.push(tree.source_key(node));
            }
            // Applying a decorator is a call even for a bare name.
            Node::ClassDef { decorator_list, .. } | Node::FunctionDef { decorator_list, .. }
                if !decorator_list.is_empty() && executed.contains(&node) =>
            {
                out.reached_call_sites.extend(
                    decorator_list
                        .iter()
                        .map(|&expression| decorator_application(tree, expression)),
                );
            }
            _ => {}
        }
    }
    let reachable_calls = calls.iter().copied();
    for (site, func) in reachable_calls.clone() {
        if let Node::Call { args, keywords, .. } = tree.node(site)
            && let [arg] = args.as_ref()
            && keywords.is_empty()
            && !matches!(tree.node(*arg), Node::Starred { .. })
            // A proved scalar cannot be a namespace mapping. Keeping
            // its call site would invalidate the cross-module transfer
            // after an edit unrelated to any binding or mapping use.
            && evaluation.value(*arg).is_none()
        {
            let callee = evaluation.identities(func);
            let effect = if callee.count() == 1
                && callee
                    .intersects(crate::catalog_generated::BUILTIN_OBSERVES_ARGUMENTS_IDENTITIES)
            {
                MappingOperand::Observed
            } else {
                MappingOperand::Open
            };
            out.unary_invocations.push((tree.source_key(site), effect));
        }
    }
    out.reached_call_sites.sort_unstable();
    out.reached_call_sites.dedup();
    if unit == ScanUnit::Module {
        let mut eligible = HashMap::new();
        out.local_calls = reachable_calls
            .clone()
            .filter_map(|(site, _)| {
                let definition = evaluation.initializer_function_definition(site)?;
                if !executed.contains(&definition) {
                    return None;
                }
                let immediate = *eligible.entry(definition).or_insert_with(|| {
                    matches!(
                        tree.node(definition),
                        Node::FunctionDef { decorator_list, type_params, .. }
                        if decorator_list.is_empty() && type_params.is_empty()
                    ) && table
                        .callable_declaration(tree, definition)
                        .is_some_and(|callee| {
                            callee.kind == FunctionKind::Sync
                                && callee.positional.is_empty()
                                && callee.keywords.is_empty()
                                && callee.vararg.is_none()
                                && callee.kwarg.is_none()
                        })
                });
                immediate.then_some(LocalFunctionCall { site, definition })
            })
            .collect();
        out.initializer_flow = Some(InitializerFlow { normal_exit });
        if !out.local_calls.is_empty() {
            let safe = evaluation
                .safe_initializer_call_sites(out.local_calls.iter().map(|call| call.site));
            out.local_calls.retain(|call| safe.contains(&call.site));
        }
    }
    let owner_key = match unit {
        ScanUnit::Module => None,
        ScanUnit::Owner(owner) => Some(tree.source_key(owner)),
    };
    out.attribute_writes = attribute_writes(tree, evaluation, &executed, &regions, owner_key);
    let call_imports = call_imports(tree, evaluation, reachable_calls);
    evaluation.prepare_iterations(&scopes);
    let demands;
    let mut dictionary_stores = HashSet::new();
    (demands, out.uses_runtime_import_protocol, out.read_opaque) = Demands {
        tree,
        table,
        evaluation,
        executed: &executed,
        scopes: &scopes,
        owner: owner_key,
        opaque,
        rows: Vec::new(),
        writes: &mut out.attribute_writes,
        open_members: &mut out.open_members,
        dictionary_stores: &mut dictionary_stores,
        registry: &mut out.registry,
        global_stores: &mut out.global_stores,
        imports: &out.bindings,
        read_opaque: false,
        uses_runtime_import_protocol: false,
    }
    .project(&regions, unit);
    if let ScanUnit::Owner(owner) = unit
        && !evaluation.binds_activation_arguments()
        && !evaluation.has_initializer_activation()
        && matches!(
            tree.node(owner),
            Node::FunctionDef { .. } | Node::Lambda { .. }
        )
    {
        // A call the unit's analysis evaluates has evidence: its callee's
        // identities and whether a source callable may receive it.
        let classes = activation_partition(tree, owner, |call| {
            let Node::Call { func, .. } = tree.node(call) else {
                return None;
            };
            executed.contains(&call).then(|| CallEvidence {
                callees: evaluation.identities(*func),
                reaches_source: evaluation
                    .origins(*func)
                    .is_some_and(|(origins, _)| !origins.is_empty()),
            })
        });
        out.partitions = vec![(tree.source_key(owner), classes)];
    }
    out.attributes = evaluation.source_attributes(region, &scopes);
    for attribute in &out.attributes {
        if Some(attribute.name.as_ref()) == crate::symbol::sym::DUNDER_DICT.catalog_spelling()
            && !dictionary_stores.contains(&attribute.source)
        {
            out.open_members.extend(attribute.receivers.iter().copied());
        }
    }
    out.runtime_values = evaluation.runtime_values(region, &scopes);
    out.classes = evaluation.source_classes(region, &scopes);
    out.elements = evaluation.source_elements(region, &scopes);
    let calls: Vec<_> = evaluation
        .source_calls(region, &scopes)
        .into_iter()
        .map(Arc::new)
        .collect();
    let member_calls: Vec<_> = evaluation
        .source_member_calls(region, &scopes)
        .into_iter()
        .map(Arc::new)
        .collect();
    out.reached_call_sites.retain(|site| {
        calls.binary_search_by_key(site, |call| call.owner).is_ok()
            || member_calls
                .binary_search_by_key(site, |row| row.call.owner)
                .is_ok()
    });
    out.completions = evaluation.source_completions(region, &scopes);
    // Execution admits providers only for reached syntax. The lowering
    // inventory below uses the same rules over all emitted regions.
    let mut providers = SyntaxProviders::default();
    let mut pattern_reads = Vec::new();
    for node in executed {
        let data = tree.node(node);
        providers.observe(data);
        out.makes_template |= matches!(data, Node::TemplateStr { .. });
        // A class pattern reads each attribute that it names.
        if let Node::MatchClass { kwd_attrs, .. } = data {
            pattern_reads.extend(
                kwd_attrs
                    .iter()
                    .filter_map(|name| super::importer_source(name)),
            );
        }
    }
    pattern_reads.sort_unstable_by_key(|name| name.as_str());
    out.importer_names = out
        .bindings
        .iter()
        .filter_map(|binding| match &binding.member {
            ImportedMember::Name(name) => super::importer_source(name),
            ImportedMember::Module | ImportedMember::All => None,
        })
        .chain(pattern_reads)
        .collect();
    out.imports.extend(providers.names());
    Some(UnitScan {
        body: Arc::new(out),
        calls,
        member_calls,
        call_imports,
        demands,
    })
}

#[derive(Default)]
struct SyntaxProviders {
    typing: bool,
}

impl SyntaxProviders {
    fn observe(&mut self, node: &Node) {
        match node {
            Node::FunctionDef { type_params, .. } | Node::ClassDef { type_params, .. } => {
                self.typing |= !type_params.is_empty();
            }
            Node::TypeAlias { .. } => self.typing = true,
            _ => {}
        }
    }

    fn names(self) -> impl Iterator<Item = String> {
        self.typing
            .then(|| crate::catalog_generated::TYPING_MODULE.to_owned())
            .into_iter()
    }
}

/// Ordered source obligations. Unlike graph witnesses, unresolved sites do
/// not contribute guessed lexical providers to this projection.
#[derive(Debug, PartialEq, Eq)]
pub struct ImportInventory {
    /// Additional candidates for packaging only. They never authorize a static import.
    witnesses: Vec<String>,
    /// The packages whose `__all__` a called function reads.
    witnessed_stars: Vec<String>,
    deferred: BTreeSet<SourceKey>,
    star_children: Option<Vec<String>>,
    pub sites: Vec<ImportSite>,
    pub exports: SourceAllExports,
}

/// Only a statement can be a dormant explicit-lazy declaration.
pub struct StarDemand {
    pub owner: String,
    pub statement: bool,
    pub deferred: bool,
}

/// File availability and initialization have different consumers. Deferred
/// edges remain in the closed image, even if the initializer never reads them.
pub struct InitializationImports {
    pub immediate: Vec<String>,
    pub deferred: Vec<String>,
    pub statements: ImportPlan,
    pub stars: Vec<StarDemand>,
    pub star_children: Option<Vec<String>>,
}

impl ImportInventory {
    /// A native package must include every possible initializer dependency.
    /// Module-attribute providers collect files for statements only. A
    /// candidate can require runtime resolution even when its file is known.
    pub fn into_initialization(self) -> InitializationImports {
        let mut immediate = self.witnesses;
        let mut deferred = Vec::new();
        let mut statements = ImportPlan::proven(Vec::new());
        let mut stars: Vec<_> = self
            .witnessed_stars
            .into_iter()
            .map(|owner| StarDemand {
                owner,
                statement: false,
                deferred: false,
            })
            .collect();
        for site in self.sites {
            let dormant = self.deferred.contains(&site.source);
            if let Some(owners) = site.star_owners() {
                let statement = site
                    .request
                    .as_ref()
                    .is_some_and(|r| r.kind == ImportRequestKind::Statement);
                stars.extend(owners.iter().map(|owner| StarDemand {
                    owner: owner.clone(),
                    statement,
                    deferred: dormant,
                }));
            }
            let mut modules = site.plan.modules;
            if let Some(request) = site.request
                && request.kind == ImportRequestKind::Statement
                && statements.errors.is_empty()
                && !statements.requires_runtime
            {
                if site.owner_plan.requires_runtime && !modules.is_empty() {
                    // Keep possible files for a callback-sensitive anchor.
                    // This is never evidence of a statically bound module.
                    statements.requires_runtime_execution = true;
                    statements.modules.extend(modules.iter().cloned());
                } else if !site.owner_plan.errors.is_empty() || site.owner_plan.requires_runtime {
                    statements = site.owner_plan;
                } else {
                    // From an unnamed relative base, only a star requests the
                    // parent itself. Ordinary names identify its children.
                    let children_only =
                        request.name.is_empty() && !request.fromlist.iter().any(|n| n == "*");
                    statements.modules.extend(
                        modules
                            .iter()
                            .filter(|name| {
                                !children_only || !site.owner_plan.modules.contains(name)
                            })
                            .cloned(),
                    );
                }
            }
            if dormant {
                deferred.append(&mut modules);
            } else {
                immediate.append(&mut modules);
            }
        }
        for names in [&mut immediate, &mut deferred, &mut statements.modules] {
            names.sort_unstable();
            names.dedup();
        }
        deferred.retain(|name| immediate.binary_search(name).is_err());
        InitializationImports {
            immediate,
            deferred,
            statements,
            stars,
            star_children: self.star_children,
        }
    }

    pub(super) fn collect(
        source: &super::program::ProgramSource,
        context: &ModuleContext<'_>,
        policy: &super::transfer::UnitPolicy<'_>,
        extent: RegionExtent,
    ) -> Self {
        let tree = source.tree();
        let table = source.table();
        let Node::Module { body } = tree.node(Tree::ROOT) else {
            unreachable!("a program source is a module");
        };
        let mut evaluation = match extent {
            RegionExtent::ExecutedUnit => {
                ModuleEvaluation::for_file_inventory(tree, table, policy, None)
            }
            RegionExtent::LoweringInventory => ModuleEvaluation::new(tree, table, policy),
        };
        let mut nodes = Vec::new();
        let mut reads = Vec::new();
        let mut definitions = Vec::new();
        let track_lazy =
            extent == RegionExtent::ExecutedUnit && !table.scopes.deferred_globals.is_empty();
        visit_import_regions(
            tree,
            &mut evaluation,
            body,
            table.scopes.annotation_execution,
            extent,
            |node| match tree.node(node) {
                Node::Import { .. } | Node::ImportFrom { .. } | Node::Call { .. } => {
                    nodes.push(node)
                }
                Node::FunctionDef {
                    is_async: false, ..
                } if extent == RegionExtent::ExecutedUnit => definitions.push(node),
                // The CFG distinguishes loads (including augmented targets) from stores.
                Node::Name { id, .. }
                    if track_lazy && table.scopes.deferred_globals.contains(id.as_ref()) =>
                {
                    reads.push(node);
                }
                _ => {}
            },
        );
        let mut forced = HashSet::new();
        for read in reads {
            evaluation.reaching_imports(read, &mut forced);
        }
        let called = called_bodies(tree, &mut evaluation, &table.scopes, definitions, &nodes);
        let mut projector = Projector {
            tree,
            projection: Projection::Inventory(extent),
            evaluation: &mut evaluation,
            context,
            out: UnitBody::default(),
        };
        let mut deferred = BTreeSet::new();
        for node in nodes {
            if track_lazy
                && let Node::Import {
                    names,
                    is_lazy: true,
                }
                | Node::ImportFrom {
                    names,
                    is_lazy: true,
                    ..
                } = tree.node(node)
            {
                // A lazy declaration creates one independently forced binding
                // per alias. Resolve relative names at the statement's effect,
                // but give each result the location of its own binding.
                for alias in names.iter() {
                    let one = std::slice::from_ref(alias);
                    let start = projector.out.sites.len();
                    if let Node::ImportFrom { module, level, .. } = tree.node(node) {
                        projector.import_from(node, module.as_deref(), one, *level);
                    } else {
                        projector.import(one);
                    }
                    for site in &mut projector.out.sites[start..] {
                        site.source = tree.source_key(*alias);
                        if !forced.contains(alias) {
                            deferred.insert(site.source);
                        }
                    }
                }
                continue;
            }
            projector.import_node(node);
        }
        let mut sites = std::mem::take(&mut projector.out.sites);
        // A call can run its function's imports. They are files that the
        // initializer may need, never a proof of what its names bind.
        for node in called {
            projector.import_node(node);
        }
        let mut witnessed_stars = Vec::new();
        for site in std::mem::take(&mut projector.out.sites) {
            witnessed_stars.extend(site.star_owners().unwrap_or_default().iter().cloned());
            projector.out.imports.extend(site.plan.modules);
        }
        // Evaluation order differs from spelling order for defaults, class
        // bodies and assignments. A stable sort keeps same-statement aliases.
        sites.sort_by_key(|site| (site.source.line, site.source.col));
        Self {
            witnesses: projector.out.imports,
            witnessed_stars,
            deferred,
            sites,
            star_children: if extent == RegionExtent::ExecutedUnit
                && context.is_package
                && let Some(owner) = context.module_name
            {
                match super::exports::initializer(tree, table, &mut evaluation) {
                    SourceAllExports::Known(names) => {
                        Some(names.iter().map(|name| format!("{owner}.{name}")).collect())
                    }
                    SourceAllExports::Absent => Some(Vec::new()),
                    SourceAllExports::Incomplete | SourceAllExports::Unknown(_) => None,
                }
            } else {
                Some(Vec::new())
            },
            exports: if extent == RegionExtent::LoweringInventory {
                evaluation.all_exports()
            } else {
                SourceAllExports::Incomplete
            },
        }
    }
}

/// The import candidates in the functions that the calls of an initializer can
/// run, through the calls of those functions in turn. A call of a plain name is
/// followed to each `def` that can be the value of that name, whichever scope
/// binds it. The order of the statements is not read, so a rebound name gives
/// all its definitions.
///
/// These calls run imports too, and are not followed:
/// - a method, or any other callee that is not a plain name;
/// - a `def` under a second name: an assignment, a parameter or a result;
/// - the construction of a class;
/// - a decorator, and a special method that an operation calls;
/// - a lambda, and the body of an `async def`.
///
/// The result says which files a start can need. [`Ssa::initializer_call`]
/// proves which definition a call reads, but only for a module-scope call
/// without arguments, so it cannot give all these files.
///
/// [`Ssa::initializer_call`]: super::ssa::Ssa::initializer_call
fn called_bodies(
    tree: &Tree,
    evaluation: &mut ModuleEvaluation<'_>,
    scopes: &ScopeTree,
    mut pending: Vec<NodeId>,
    initializer: &[NodeId],
) -> Vec<NodeId> {
    let mut called: Vec<NodeId> = Vec::new();
    // A called body can define a name that an earlier call reads, so each side
    // of the join waits for the other.
    let mut definitions: HashMap<BindingId, Vec<NodeId>> = HashMap::new();
    let mut reads: HashSet<BindingId> = HashSet::new();
    pending.extend_from_slice(initializer);
    while let Some(node) = pending.pop() {
        let mut bodies = Vec::new();
        match tree.node(node) {
            Node::FunctionDef { .. } => {
                let Some(name) = scopes.symbols().written(node) else {
                    continue;
                };
                if reads.contains(&name) {
                    bodies.push(node);
                } else {
                    definitions.entry(name).or_default().push(node);
                }
            }
            Node::Call { func, .. } if matches!(tree.node(*func), Node::Name { .. }) => {
                for name in scopes.symbols().readable(*func) {
                    reads.insert(name);
                    bodies.extend(definitions.remove(&name).unwrap_or_default());
                }
            }
            _ => {}
        }
        for definition in bodies {
            let Node::FunctionDef { body, .. } = tree.node(definition) else {
                unreachable!("only function definitions were selected");
            };
            let region =
                execution_regions(tree, evaluation, body, false, scopes.annotation_execution);
            for (node, phase) in region {
                if phase != RegionPhase::Evaluate {
                    continue;
                }
                match tree.node(node) {
                    Node::Import { .. } | Node::ImportFrom { .. } => called.push(node),
                    Node::Call { .. } => {
                        called.push(node);
                        pending.push(node);
                    }
                    Node::FunctionDef {
                        is_async: false, ..
                    } => pending.push(node),
                    _ => {}
                }
            }
        }
    }
    called
}

/// Possible module reads while lowering the selected source. These sites do
/// not establish reachability or permit activation of a dormant definition.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct LoweringImportInventory {
    pub providers: BTreeSet<String>,
    pub obligations: Box<[LoweringImportObligation]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LoweringImportRequirement {
    ResolveAtRuntime,
    ExecuteRuntimeProtocol,
    ReadStarExports,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct LoweringImportObligation {
    pub source: SourceKey,
    pub requirement: LoweringImportRequirement,
    pub candidates: Vec<String>,
}

pub(super) fn lowering_import_inventory(
    tree: &Tree,
    table: &ModuleTable,
    evaluation: &mut ModuleEvaluation<'_>,
    context: &ModuleContext<'_>,
) -> LoweringImportInventory {
    let Node::Module { body } = tree.node(Tree::ROOT) else {
        unreachable!("a program source is a module");
    };
    let mut nodes = Vec::new();
    let mut providers = SyntaxProviders::default();
    let mut included = HashSet::new();
    // Plain import syntax already carries its declaration. Only the relative
    // projector needs to test a statement against its execution region.
    visit_import_regions(
        tree,
        evaluation,
        body,
        table.scopes.annotation_execution,
        RegionExtent::LoweringInventory,
        |node| match tree.node(node) {
            Node::ImportFrom { level: 1.., .. } => {
                included.insert(node);
                nodes.push(node);
            }
            Node::Import { .. } | Node::ImportFrom { .. } | Node::Call { .. } => nodes.push(node),
            other => providers.observe(other),
        },
    );
    let mut projector = Projector {
        tree,
        projection: Projection::Selected(&included),
        evaluation,
        context,
        out: UnitBody::default(),
    };
    let mut extra = BTreeSet::new();
    let mut obligations = BTreeMap::new();
    for node in nodes {
        match tree.node(node) {
            Node::Import { names, .. } => extra.extend(names.iter().filter_map(|&alias| {
                let Node::Alias { name, .. } = tree.node(alias) else {
                    return None;
                };
                Some(name.to_string())
            })),
            Node::ImportFrom {
                module,
                names,
                level,
                ..
            } => {
                if *level != 0 {
                    let start = projector.out.sites.len();
                    projector.import_from(node, module.as_deref(), names, *level);
                    if let Some(site) = projector.out.sites.get(start) {
                        if site.plan.requires_runtime
                            && let Some(base) = relative_base(context, *level, module.as_deref())
                        {
                            let candidates = candidates(&base, &import_members(tree, names));
                            extra.extend(candidates.iter().cloned());
                            obligations.insert(
                                (site.source, LoweringImportRequirement::ResolveAtRuntime),
                                candidates,
                            );
                        }
                    } else {
                        projector
                            .out
                            .sites
                            .push(ImportSite::runtime(tree.source_key(node)));
                    }
                } else if let Some(base) = module
                    .as_deref()
                    .filter(|_| CompilerImport::of(tree.node(node)).is_none())
                {
                    let members = import_members(tree, names);
                    if members.contains(&"*") {
                        obligations.insert(
                            (
                                tree.source_key(node),
                                LoweringImportRequirement::ReadStarExports,
                            ),
                            vec![base.to_owned()],
                        );
                    }
                    extra.extend(candidates(base, &members));
                }
            }
            Node::Call { .. } => projector.call_import(node),
            _ => unreachable!("only explicit import candidates were collected"),
        }
    }
    extra.extend(providers.names());
    extra.extend(projector.out.imports);
    for site in projector.out.sites {
        if let Some(owners) = site.star_owners() {
            extra.extend(owners.iter().cloned());
            obligations.insert(
                (site.source, LoweringImportRequirement::ReadStarExports),
                owners.to_vec(),
            );
        }
        if site.plan.requires_runtime {
            obligations
                .entry((site.source, LoweringImportRequirement::ResolveAtRuntime))
                .or_insert(site.plan.modules);
        }
        if site.plan.requires_runtime_execution {
            obligations.insert(
                (
                    site.source,
                    LoweringImportRequirement::ExecuteRuntimeProtocol,
                ),
                site.owner_plan.modules.clone(),
            );
        }
    }
    LoweringImportInventory {
        providers: extra,
        obligations: obligations
            .into_iter()
            .map(
                |((source, requirement), candidates)| LoweringImportObligation {
                    source,
                    requirement,
                    candidates,
                },
            )
            .collect(),
    }
}

/// Evaluate every expression of `evaluated`, so the transfer publishes its
/// member selections and element rows, and return the possible source
/// callables among the loaded ones (`source_callables`), in key order.
fn source_reads(
    tree: &Tree,
    evaluation: &mut ModuleEvaluation<'_>,
    evaluated: &HashSet<NodeId>,
) -> (Vec<(SourceKey, IdentityMask)>, bool) {
    let mut nodes: Vec<NodeId> = evaluated
        .iter()
        .copied()
        .filter(|&node| tree.node(node).is_expr())
        .collect();
    nodes.sort_by_key(|&node| tree.source_key(node));
    let mut callables = Vec::new();
    let mut reads_import_cache = false;
    for node in nodes {
        if !is_loaded(tree, node) {
            // A member or subscript store or delete publishes the member
            // or mapping write when its target is evaluated.
            if matches!(
                tree.node(node),
                Node::Attribute { .. } | Node::Subscript { .. }
            ) {
                evaluation.origins(node);
            }
            continue;
        }
        let identities = evaluation.identities(node);
        reads_import_cache |= identities.intersects(PythonIdentity::SYS_MODULES.mask());
        let followed = identities & SOURCE_CALLABLE_IDENTITIES;
        if !followed.is_empty() {
            callables.push((tree.source_key(node), followed));
        }
    }
    (callables, reads_import_cache)
}

/// The demand projection of one unit (`_visit`'s `demand` calls and
/// `_source_demands` rows) over its execution regions.
struct Demands<'t, 'e, 'a> {
    tree: &'t Tree,
    table: &'t ModuleTable,
    evaluation: &'e mut ModuleEvaluation<'a>,
    executed: &'t HashSet<NodeId>,
    scopes: &'t HashSet<ScopeId>,
    owner: Option<SourceKey>,
    /// The unit's opaque activation sources (`opaque_activation_sources`).
    opaque: Option<&'t [SourceKey]>,
    read_opaque: bool,
    rows: Vec<SourceDemand>,
    writes: &'e mut [AttributeWrite],
    open_members: &'e mut Vec<SourceKey>,
    dictionary_stores: &'e mut HashSet<SourceKey>,
    registry: &'e mut Vec<RegistryAccess>,
    global_stores: &'e mut Vec<(Box<str>, Vec<SourceKey>)>,
    imports: &'e [SourceBinding],
    uses_runtime_import_protocol: bool,
}

impl Demands<'_, '_, '_> {
    fn project(
        mut self,
        regions: &[(NodeId, RegionPhase)],
        unit: ScanUnit,
    ) -> (Arc<[SourceDemand]>, bool, bool) {
        // A generator expression's clauses advance with its body, never
        // with the creation of the generator: their facts come first and
        // name no consumer.
        if let ScanUnit::Owner(owner) = unit
            && let Node::GeneratorExp { generators, .. } = self.tree.node(owner)
        {
            for clause in generators.clone() {
                self.iteration(clause, None);
            }
        }
        for &(node, phase) in regions {
            match phase {
                RegionPhase::Evaluate => self.visit(node),
                RegionPhase::Context(phase) => self.demand(node, phase, false, None),
            }
        }
        // Each demand once, at its first occurrence.
        let mut seen = HashSet::new();
        self.rows.retain(|row| {
            seen.insert((
                row.source,
                row.phase,
                row.argument_count,
                row.owner,
                row.argument_call,
                row.projected_call,
            ))
        });
        (
            self.rows.into(),
            self.uses_runtime_import_protocol,
            self.read_opaque,
        )
    }

    /// The rows of one loop's iteration fact, for `owner`.
    fn iteration(&mut self, clause: NodeId, owner: Option<SourceKey>) {
        for deferred in self.evaluation.node_iteration(clause, self.scopes) {
            if deferred.phase != DemandPhase::Call {
                self.rows.push(SourceDemand {
                    source: deferred.source,
                    phase: deferred.phase,
                    argument_count: None,
                    owner,
                    projected_call: None,
                    argument_call: deferred.argument_call,
                });
            }
        }
    }

    fn row(&mut self, source: SourceKey, phase: DemandPhase, argument_count: Option<u32>) {
        self.rows.push(SourceDemand {
            source,
            phase,
            argument_count,
            owner: self.owner,
            projected_call: None,
            argument_call: None,
        });
    }

    /// `demand`: the value's origins (its exposed origins for `contents`)
    /// at `phase` (an escape exposes them), the module escapes it holds, and
    /// the module namespace it exposes.
    fn demand(
        &mut self,
        node: NodeId,
        phase: DemandPhase,
        contents: bool,
        argument_count: Option<u32>,
    ) {
        let Some(view) = self.evaluation.demand_view(node) else {
            return;
        };
        let mut origins = if contents { view.exposed } else { view.origins };
        if phase == DemandPhase::Call {
            origins.retain(|origin| {
                !view.deferred.iter().any(|deferred| {
                    deferred.phase == DemandPhase::Factory && deferred.source == *origin
                })
            });
        }
        origins.sort();
        origins.dedup();
        let shown = if phase == DemandPhase::Escape {
            DemandPhase::Expose
        } else {
            phase
        };
        for origin in origins {
            self.row(origin, shown, argument_count);
        }
        if !matches!(
            phase,
            DemandPhase::Read | DemandPhase::Factory | DemandPhase::Expose
        ) {
            let refs = if contents {
                view.exposed_deferred
            } else {
                view.deferred
            };
            let escape = if phase == DemandPhase::Escape {
                DemandPhase::Expose
            } else {
                DemandPhase::Escape
            };
            for deferred in refs {
                if deferred.source.kind == SourceKind::Module
                    && deferred.phase == DemandPhase::Escape
                {
                    self.row(deferred.source, escape, None);
                }
            }
        }
        if view.exposes_module_globals && !matches!(phase, DemandPhase::Read | DemandPhase::Factory)
        {
            let module = self.tree.source_key(Tree::ROOT);
            self.open_members.push(module);
            self.row(module, DemandPhase::Expose, None);
        }
    }

    /// Whether a binding of `name` by `node` publishes it: the binding's
    /// scope declares it `global` or `nonlocal` (`publishes_binding`).
    fn publishes(&self, node: NodeId, name: &str) -> bool {
        let declarations = &self.table.scopes.scope(self.table.owner(node)).declarations;
        declarations.globals.contains(name) || declarations.nonlocals.contains(name)
    }

    fn registry_key(&mut self, key: NodeId) -> Option<Box<str>> {
        match self.evaluation.value(key)? {
            Scalar::Str(text) => text.as_utf8().map(Into::into),
            _ => None,
        }
    }

    /// Route direct stores through the receiver, retaining the ordinary
    /// publication for containers, unknown receivers and composite targets.
    fn store(&mut self, statement: NodeId, target: NodeId, value: NodeId) {
        if !self.publishes_target(statement, target) {
            return;
        }
        if let Node::Name { id, .. } = self.tree.node(target)
            && self
                .table
                .scopes
                .scope(self.table.owner(statement))
                .declarations
                .globals
                .contains(id)
            && let Some(view) = self.evaluation.demand_view(value)
            && !view.origins.is_empty()
        {
            self.global_stores.push((id.clone(), view.origins));
        }
        if let Node::Subscript {
            value: owner,
            slice,
            ..
        } = self.tree.node(target)
            && self
                .evaluation
                .identities(*owner)
                .intersects(PythonIdentity::SYS_MODULES.mask())
            && let Some(view) = self.evaluation.demand_view(value)
        {
            let key = self.registry_key(*slice);
            let direct = key.is_some()
                && !view.origins.is_empty()
                && view.origins == view.exposed
                && !view.exposes_module_globals
                && self.evaluation.identities(*owner) == PythonIdentity::SYS_MODULES.mask();
            self.registry.push(RegistryAccess::Write(key, view.origins));
            if direct {
                return;
            }
        }
        if matches!(self.tree.node(target), Node::Attribute { .. })
            && let Some(write) = self
                .writes
                .iter_mut()
                .find(|w| w.source == self.tree.source_key(target))
            && let Some(view) = self.evaluation.demand_view(value)
        {
            write.stored = view.origins;
            // Import aliases resolve through the provider graph. Non-module
            // receivers can invoke setters and expose the value immediately.
            if write.receivers.iter().all(|r| {
                r.kind == SourceKind::Alias
                    && self.imports.iter().any(|binding| {
                        binding.alias == *r && binding.member == ImportedMember::Module
                    })
            }) && !write.stored.is_empty()
                && write.stored == view.exposed
                && !view.exposes_module_globals
                && !view
                    .exposed_deferred
                    .iter()
                    .any(|d| d.phase == DemandPhase::Escape)
            {
                return;
            }
        }
        self.demand(value, DemandPhase::Escape, true, None);
    }

    /// `publishes_target`.
    fn publishes_target(&self, node: NodeId, target: NodeId) -> bool {
        match self.tree.node(target) {
            Node::Name { id, .. } => self.publishes(node, id),
            Node::Tuple { elts, .. } | Node::List { elts, .. } => {
                elts.iter().any(|&child| self.publishes_target(node, child))
            }
            Node::Starred { value, .. } => self.publishes_target(node, *value),
            Node::Attribute { .. } | Node::Subscript { .. } => true,
            _ => false,
        }
    }

    /// Whether a statement or call may execute (`may_execute`): some node
    /// of its own code is executed.
    fn may_execute(&self, node: NodeId) -> bool {
        let tree = self.tree;
        self.executed.contains(&node)
            || tree.walk(node).into_iter().any(|child| {
                self.executed.contains(&child) && self.table.owner(child) == self.table.owner(node)
            })
    }

    fn visit(&mut self, node: NodeId) {
        let tree = self.tree;
        let data = tree.node(node);
        if (data.is_stmt() || matches!(data, Node::Call { .. })) && !self.may_execute(node) {
            return;
        }
        if let Node::Subscript {
            value,
            slice,
            ctx: crate::tree::Ctx::Load,
        } = data
            && self
                .evaluation
                .identities(*value)
                .intersects(PythonIdentity::SYS_MODULES.mask())
        {
            let key = self.registry_key(*slice);
            self.registry
                .push(RegistryAccess::Read(key, tree.source_key(node)));
        }
        if let Node::Call { func, args, .. } = data
            && let Some(&receiver) = args.first()
        {
            let callee = self.evaluation.identities(*func);
            let vars = PythonIdentity::BUILTIN_VARS.mask();
            let open = (callee.intersects(vars)
                && (callee != vars || !crate::namespace_summary::mapping_store_only(tree, node)))
                || (callee.intersects(
                    PythonIdentity::BUILTIN_GETATTR.mask() | PythonIdentity::BUILTIN_HASATTR.mask(),
                ) && args.get(1).is_some_and(|&arg| {
                    !matches!(self.evaluation.value(arg), Some(Scalar::Str(_)))
                }));
            if open && let Some((origins, _)) = self.evaluation.origins(receiver) {
                self.open_members.extend(origins);
            }
        }
        if let Node::Attribute { attr, .. } = data
            && Some(attr.as_ref()) == crate::symbol::sym::DUNDER_DICT.catalog_spelling()
            && crate::namespace_summary::mapping_store_only(tree, node)
        {
            self.dictionary_stores.insert(tree.source_key(node));
        }
        // The statement's or expression's recorded executions; the call
        // visit below owns the invocation demand.
        let mut projected = Vec::new();
        let unconditional = self.evaluation.node_deferred(
            node,
            self.scopes,
            self.opaque,
            &mut self.read_opaque,
            &mut projected,
        );
        for (deferred, projected_call) in unconditional.into_iter().map(|d| (d, None)).chain(
            projected
                .into_iter()
                .map(|d| (d, Some(tree.source_key(node)))),
        ) {
            if deferred.phase != DemandPhase::Call {
                self.rows.push(SourceDemand {
                    source: deferred.source,
                    phase: deferred.phase,
                    argument_count: None,
                    owner: self.owner,
                    projected_call,
                    argument_call: deferred.argument_call,
                });
            }
        }
        // A loop's iteration fact (`demand_iteration`): a `for` statement,
        // or each clause of an inline comprehension.
        let loops: &[NodeId] = match data {
            Node::For { .. } => std::slice::from_ref(&node),
            Node::ListComp { generators, .. }
            | Node::SetComp { generators, .. }
            | Node::DictComp { generators, .. } => generators,
            _ => &[],
        };
        for &clause in loops {
            self.iteration(clause, self.owner);
        }
        match data {
            Node::Call {
                func,
                args,
                keywords,
            } => {
                let unpacked = args
                    .iter()
                    .any(|&arg| matches!(tree.node(arg), Node::Starred { .. }))
                    || keywords.iter().any(|&keyword| {
                        matches!(tree.node(keyword), Node::Keyword { arg: None, .. })
                    });
                let count = (!unpacked).then(|| (args.len() + keywords.len()) as u32);
                if !self.uses_runtime_import_protocol {
                    let callees = self.evaluation.identities(*func);
                    self.uses_runtime_import_protocol =
                        IMPORT_CALLABLE_IDENTITIES.iter().copied().any(|identity| {
                            if !callees.intersects(identity.mask()) {
                                return false;
                            }
                            let callable =
                                import_callable(identity).expect("catalog import callable");
                            !callable.positional_only
                                || count.is_none_or(|count| {
                                    count as usize >= callable.minimum_arguments
                                })
                        });
                }
                self.demand(*func, DemandPhase::Call, false, count);
                self.demand(node, DemandPhase::Read, false, None);
            }
            Node::Attribute { ctx, .. } | Node::Name { ctx, .. } | Node::Subscript { ctx, .. }
                if *ctx == crate::tree::Ctx::Load =>
            {
                self.demand(node, DemandPhase::Read, false, None);
            }
            Node::FunctionDef {
                name,
                decorator_list,
                ..
            }
            | Node::ClassDef {
                name,
                decorator_list,
                ..
            } => {
                for &decorator in decorator_list {
                    self.demand(decorator, DemandPhase::Call, false, Some(1));
                }
                if self.publishes(node, name)
                    || matches!(data, Node::ClassDef { .. }) && !decorator_list.is_empty()
                {
                    self.row(tree.source_key(node), DemandPhase::Expose, None);
                }
            }
            Node::MatchClass { cls, .. } => {
                self.demand(*cls, DemandPhase::InstanceCheck, false, None);
            }
            Node::Assign { targets, value, .. } => {
                for &target in targets {
                    self.store(node, target, *value);
                }
            }
            Node::AnnAssign {
                target,
                value: Some(value),
                ..
            } => self.store(node, *target, *value),
            Node::AugAssign { target, value, .. } => {
                if self.publishes_target(node, *target) {
                    self.demand(*value, DemandPhase::Escape, true, None);
                }
            }
            Node::NamedExpr { target, value } => {
                if matches!(tree.node(*target), Node::Name { id, .. } if self.publishes(node, id)) {
                    self.demand(*value, DemandPhase::Escape, true, None);
                }
            }
            Node::For { target, iter, .. } => {
                if self.publishes_target(node, *target) {
                    self.demand(*iter, DemandPhase::Escape, true, None);
                }
            }
            Node::With { items, .. } => {
                for &item in items {
                    if let Node::WithItem {
                        context_expr,
                        optional_vars: Some(target),
                    } = tree.node(item)
                        && self.publishes_target(node, *target)
                    {
                        self.demand(*context_expr, DemandPhase::Escape, true, None);
                    }
                }
            }
            Node::Match { subject, cases } => {
                let mut names = Vec::new();
                for &case in cases {
                    if let Node::MatchCase { pattern, .. } = tree.node(case) {
                        crate::lexical::pattern_capture_names(tree, *pattern, &mut names);
                    }
                }
                if names.iter().any(|name| self.publishes(node, name)) {
                    self.demand(*subject, DemandPhase::Escape, true, None);
                }
            }
            Node::ImportFrom { names, .. } => {
                for &alias in names {
                    if let Node::Alias { name, asname } = tree.node(alias) {
                        let bound = asname.as_deref().unwrap_or(name);
                        let phase = if self.publishes(node, bound) {
                            DemandPhase::Expose
                        } else {
                            DemandPhase::Read
                        };
                        self.row(tree.source_key(alias), phase, None);
                    }
                }
            }
            Node::TypeAlias { name, .. } if self.publishes_target(node, *name) => {
                self.row(tree.source_key(node), DemandPhase::Expose, None);
            }
            _ => {}
        }
    }
}

/// Every scope of the module, for a fact the whole analysis holds.
/// The import callable signatures of the catalog, each with the identities
/// that share it, in catalog order (`import_callable_groups`).
fn import_callable_groups() -> Vec<(ImportCallable, IdentityMask)> {
    let mut groups: Vec<(ImportCallable, IdentityMask)> = Vec::new();
    for &identity in IMPORT_CALLABLE_IDENTITIES {
        let Some(callable) = import_callable(identity) else {
            continue;
        };
        match groups.iter_mut().find(|(known, _)| *known == callable) {
            Some((_, identities)) => *identities |= identity.mask(),
            None => groups.push((callable, identity.mask())),
        }
    }
    groups
}

/// The conditional import plans of the unit's source calls
/// (`_conditional_import_call_plans`): a call of a source callable whose
/// callees are not all source callables may be any import callable, so each
/// signature group it can bind to plans the request it would make; an
/// operand-dependent name leaves an opaque plan. Each plan appears once.
fn call_imports(
    tree: &Tree,
    evaluation: &mut ModuleEvaluation<'_>,
    reached_calls: impl Iterator<Item = (NodeId, NodeId)>,
) -> Vec<CallImport> {
    // Snapshot membership before evaluating operands can publish more calls.
    let calls: Vec<_> = reached_calls
        .filter(|&(call, _)| evaluation.has_published_call(tree.source_key(call)))
        .collect();
    if calls.is_empty() {
        return Vec::new();
    }
    let groups = import_callable_groups();
    let mut out: Vec<CallImport> = Vec::new();
    for (call, func) in calls {
        let callees = evaluation.identities(func);
        let closed = !callees.is_empty() && (callees & !SOURCE_CALLABLE_IDENTITIES).is_empty();
        for (callable, identities) in &groups {
            if closed && !callees.intersects(*identities) {
                continue;
            }
            for plan in call_import_transfers(tree, evaluation, call, callable, *identities) {
                if !out.contains(&plan) {
                    out.push(plan);
                }
            }
        }
    }
    out
}

/// Resolve the name operand for both direct discovery and call projections.
/// Preserve a known non-string so a caller can distinguish it from unknown.
fn import_name_value(
    tree: &Tree,
    evaluation: &mut ModuleEvaluation<'_>,
    node: NodeId,
) -> Option<Scalar> {
    use crate::namespace_summary::{NameArg, Spelling, string_spelling_with_facts};

    evaluation.value(node).or_else(|| {
        let spelling = string_spelling_with_facts(tree, NameArg::Expr(node), |operand| {
            match evaluation.value(operand) {
                Some(Scalar::Str(text)) => text.as_utf8().map(Box::from),
                _ => None,
            }
        });
        match spelling {
            Spelling::Exact(text) => Some(Scalar::Str((&*text).into())),
            Spelling::Bound(_) | Spelling::OneOf(_) | Spelling::Unknown => None,
        }
    })
}

/// Possible spellings, before resolving the call anchor. The call stays
/// runtime bound. Two uncertain fields may be correlated, so do not combine
/// their alternatives into invented names.
fn import_name_witnesses(
    tree: &Tree,
    evaluation: &mut ModuleEvaluation<'_>,
    node: NodeId,
) -> Vec<String> {
    use crate::namespace_summary::{FormatPiece, format_piece};

    if let Node::JoinedStr { values } = tree.node(node) {
        let mut prefix = String::new();
        let mut suffix = String::new();
        let mut alternatives = None;
        for &value in values {
            let text = match format_piece(tree, value) {
                FormatPiece::Literal(text) => text.into(),
                FormatPiece::Field(operand) => {
                    if let Some(Scalar::Str(text)) = import_name_value(tree, evaluation, operand) {
                        text
                    } else {
                        let witnessed = evaluation.import_spellings(operand, None);
                        if alternatives.is_some() || witnessed.is_empty() {
                            return Vec::new();
                        }
                        alternatives = Some(witnessed);
                        continue;
                    }
                }
                FormatPiece::Opaque => return Vec::new(),
            };
            let Some(text) = text.as_utf8() else {
                return Vec::new();
            };
            if alternatives.is_some() {
                suffix.push_str(text);
            } else {
                prefix.push_str(text);
            }
        }
        alternatives
            .into_iter()
            .flatten()
            .map(|spelling| format!("{prefix}{spelling}{suffix}"))
            .collect()
    } else {
        evaluation.import_spellings(node, None)
    }
}

/// One call's plans under one import signature
/// (`_source_import_call_transfers`), for the requests this port plans:
/// an operand-dependent name (opaque), and an absolute name with no
/// `globals` operand and a known or absent `package`.
fn call_import_transfers(
    tree: &Tree,
    evaluation: &mut ModuleEvaluation<'_>,
    call: NodeId,
    callable: &ImportCallable,
    identities: IdentityMask,
) -> Vec<CallImport> {
    let Some(bound) = bind_import_call(tree, call, callable) else {
        return Vec::new();
    };
    let name = bound.role(ImportArgumentRole::Name);
    let name_value = name.and_then(|node| import_name_value(tree, evaluation, node));
    if matches!(&name_value, Some(value) if !matches!(value, Scalar::Str(_))) {
        // A known non-string name cannot import.
        return Vec::new();
    }
    let (mut returned_sources, mut returned_exposed) = match bound
        .role(ImportArgumentRole::Fallback)
        .filter(|_| callable.behavior == ImportBehavior::Fallback)
    {
        Some(fallback) => evaluation.origins(fallback).unwrap_or_default(),
        None => (Vec::new(), Vec::new()),
    };
    returned_sources.sort();
    returned_exposed.sort();
    let source = tree.source_key(call);
    let Some(name) = name_value.as_ref().and_then(|value| match value {
        Scalar::Str(name) => name.as_utf8(),
        _ => None,
    }) else {
        return vec![CallImport {
            identities,
            site: ImportSite::runtime(source),
            returned_modules: Vec::new(),
            returned_sources,
            returned_exposed,
        }];
    };
    // Relative requests require the caller's import-state transfer.
    if bound.candidate_level(evaluation) != Some(0) {
        return Vec::new();
    }
    // Level zero never consults package metadata. Even a live globals
    // mapping cannot invalidate this absolute file witness.
    let globals =
        ImportGlobals::from_operand(tree, evaluation, bound.role(ImportArgumentRole::Globals));
    let dunder = callable.behavior == ImportBehavior::Dunder;
    let members = bound.fromlist(evaluation);
    let package_argument = match bound.role(ImportArgumentRole::Package).filter(|_| !dunder) {
        None => None,
        Some(node) => {
            if matches!(tree.node(node), Node::Name { id, .. } if matches!(&**id, "__package__" | "__name__"))
            {
                return Vec::new();
            }
            Some(evaluation.metadata_value(node))
        }
    };
    let request = ImportRequest {
        kind: if dunder {
            ImportRequestKind::DunderImport
        } else {
            ImportRequestKind::ImportModule
        },
        name: name.to_string(),
        level: 0,
        fromlist: members.names,
        globals,
        package_argument,
        level_is_invalid: false,
    };
    let mut site = ImportSite::call(source, request);
    if !members.complete || bound.requires_runtime_binding {
        site.witnessed_star = site.star_owners().map(Box::from);
        site.request = None;
        site.plan.requires_runtime = true;
        site.plan.requires_runtime_execution = true;
        if dunder
            && matches!(
                bound.operand(ImportArgumentRole::Level),
                ImportOperand::Expanded
            )
        {
            // This row only witnesses the absolute arm. The caller still
            // resolves a level supplied in the expansion at runtime.
            site.owner_plan.requires_runtime = true;
            site.owner_plan.requires_runtime_execution = true;
        }
    }
    // `static_import_call_result_modules`.
    let owner_modules = &site.owner_plan.modules;
    let returned_modules = match callable.behavior {
        ImportBehavior::Finder => Vec::new(),
        ImportBehavior::Leaf | ImportBehavior::Fallback => owner_modules.clone(),
        ImportBehavior::Dunder => absolute_dunder_returned_modules(owner_modules, members.truth),
    };
    vec![CallImport {
        identities,
        site,
        returned_modules,
        returned_sources,
        returned_exposed,
    }]
}

/// An absolute `__import__` returns the root when the fromlist is false and
/// the requested module when it is true. Unknown truth admits both.
fn absolute_dunder_returned_modules(
    owner_modules: &[String],
    fromlist_truth: Option<bool>,
) -> Vec<String> {
    if fromlist_truth == Some(true) {
        return owner_modules.to_vec();
    }
    let mut returned = Vec::new();
    for module in owner_modules {
        let root = module.split('.').next().unwrap_or(module).to_owned();
        if !returned.contains(&root) {
            returned.push(root);
        }
    }
    if fromlist_truth.is_none() {
        for module in owner_modules {
            if !returned.contains(module) {
                returned.push(module.clone());
            }
        }
    }
    returned
}

impl ImportRequest {
    /// File witnesses and static plans obey the same import protocol. A
    /// relative importlib name carries its depth; __import__ carries a level.
    fn call_base(&self) -> Result<Cow<'_, str>, ImportError> {
        let (package, level, tail) =
            if self.kind == ImportRequestKind::ImportModule && self.name.starts_with('.') {
                let package = match &self.package_argument {
                    None | Some(MetadataValue::None) => return Err(ImportError::NoParent),
                    Some(MetadataValue::Invalid) => return Err(ImportError::InvalidPackage),
                    Some(MetadataValue::Unknown) => return Err(ImportError::UnknownPackage),
                    Some(MetadataValue::Known(package)) => package.as_str(),
                };
                let tail = self.name.trim_start_matches('.');
                (package, self.name.len() - tail.len(), tail)
            } else if self.level > 0 {
                (
                    self.globals.package()?,
                    self.level as usize,
                    self.name.as_str(),
                )
            } else if self.name.is_empty() {
                return Err(ImportError::EmptyName);
            } else {
                return Ok(Cow::Borrowed(&self.name));
            };
        if package.is_empty() {
            return Err(ImportError::NoParent);
        }
        package_relative_name(package, level, tail)
            .map(Cow::Owned)
            .ok_or(ImportError::BeyondTop)
    }
}

/// The member writes on source receivers among the unit's regions
/// (`record_attribute_write`): a member store or delete target, and a
/// `setattr` (three operands) or `delattr` (two) call that may be the
/// builtin or `type`'s, in evaluation order, each once. Only executed
/// writes have a receiver value.
fn attribute_writes(
    tree: &Tree,
    evaluation: &mut ModuleEvaluation<'_>,
    executed: &HashSet<NodeId>,
    regions: &[(NodeId, RegionPhase)],
    owner: Option<SourceKey>,
) -> Vec<AttributeWrite> {
    let mut writes: Vec<AttributeWrite> = Vec::new();
    for &(node, phase) in regions {
        if phase != RegionPhase::Evaluate || !executed.contains(&node) {
            continue;
        }
        let (receiver, names) = match tree.node(node) {
            Node::Attribute {
                value, attr, ctx, ..
            } if *ctx != crate::tree::Ctx::Load => (*value, Some(vec![attr.clone()])),
            Node::Call {
                func,
                args,
                keywords,
            } if keywords.is_empty() && matches!(args.len(), 2 | 3) => {
                let mutators = if args.len() == 3 {
                    PythonIdentity::BUILTIN_SETATTR.mask() | PythonIdentity::TYPE_SETATTR.mask()
                } else {
                    PythonIdentity::BUILTIN_DELATTR.mask() | PythonIdentity::TYPE_DELATTR.mask()
                };
                if !evaluation.identities(*func).intersects(mutators)
                    || args
                        .iter()
                        .any(|&arg| matches!(tree.node(arg), Node::Starred { .. }))
                {
                    continue;
                }
                let names = evaluation
                    .closed_names(args[1])
                    .map(|set| set.names.into_iter().collect());
                (args[0], names)
            }
            _ => continue,
        };
        let Some((mut receivers, _)) = evaluation.origins(receiver) else {
            continue;
        };
        if receivers.is_empty() {
            continue;
        }
        receivers.sort();
        receivers.dedup();
        let write = AttributeWrite {
            source: tree.source_key(node),
            owner,
            receivers,
            stored: Vec::new(),
            names,
        };
        if !writes.contains(&write) {
            writes.push(write);
        }
    }
    writes
}

/// What a function or lambda owner's activation returns and yields
/// (`_analyze_function_job`'s `source_function_results` row, or a generator
/// expression's yields).
fn function_result(
    tree: &Tree,
    table: &ModuleTable,
    evaluation: &mut ModuleEvaluation<'_>,
    executed: &HashSet<NodeId>,
    owner: NodeId,
    scope: ScopeId,
) -> Option<FunctionResult> {
    let cfg = table.graphs[scope.index()].cfg();
    let reachable = reachable_blocks(cfg, evaluation);
    let mut returned = Vec::new();
    let mut returned_exposed = Vec::new();
    let mut returns_calls_only = true;
    let mut reached = false;
    let mut add = |value: Option<NodeId>,
                   evaluation: &mut ModuleEvaluation<'_>,
                   returned: &mut Vec<SourceKey>,
                   returned_exposed: &mut Vec<SourceKey>| {
        reached = true;
        let Some(value) = value else {
            returns_calls_only = false;
            return;
        };
        let (origins, exposed) = evaluation.origins(value).unwrap_or_default();
        returns_calls_only &=
            matches!(tree.node(value), Node::Call { .. }) && origins == [tree.source_key(value)];
        returned.extend(origins);
        returned_exposed.extend(exposed);
    };
    let normal = match tree.node(owner) {
        Node::FunctionDef { .. } => {
            for &(statement, block) in &cfg.returns {
                if reachable[block.index()]
                    && let Node::Return { value } = tree.node(statement)
                {
                    add(*value, evaluation, &mut returned, &mut returned_exposed);
                }
            }
            cfg.exit.is_some_and(|exit| reachable[exit.index()])
        }
        // A lambda returns its body's value.
        Node::Lambda { body, .. } => {
            add(
                Some(*body),
                evaluation,
                &mut returned,
                &mut returned_exposed,
            );
            false
        }
        Node::GeneratorExp { .. } => {
            returns_calls_only = false;
            false
        }
        _ => return None,
    };
    let mut yielded = Vec::new();
    let mut yielded_exposed = Vec::new();
    // A generator expression yields its element each time its innermost
    // loop reaches the payload (`_eval_comprehension`), whose effect point
    // is the expression itself in its own graph.
    if let Node::GeneratorExp { elt, .. } = tree.node(owner)
        && executed.contains(&owner)
    {
        let (origins, exposed) = evaluation.origins(*elt).unwrap_or_default();
        yielded.extend(origins);
        yielded_exposed.extend(exposed);
    }
    for node in tree.walk(owner) {
        if !executed.contains(&node) || table.owner(node) != scope {
            continue;
        }
        let origins = match tree.node(node) {
            Node::Yield { value: Some(value) } => evaluation.origins(*value),
            // `yield from` yields its iterable's elements, a projection of
            // its own (`YieldFrom.elements`).
            Node::YieldFrom { value } => {
                let key = tree.source_key(node);
                evaluation.element_origins(
                    *value,
                    SourceKey {
                        kind: SourceKind::YieldFromElements,
                        ..key
                    },
                )
            }
            _ => continue,
        };
        let (origins, exposed) = origins.unwrap_or_default();
        yielded.extend(origins);
        yielded_exposed.extend(exposed);
    }
    let set = |mut keys: Vec<SourceKey>| {
        keys.sort();
        keys.dedup();
        keys
    };
    Some(FunctionResult {
        owner: tree.source_key(owner),
        returned: set(returned),
        returned_exposed: set(returned_exposed),
        yielded: set(yielded),
        yielded_exposed: set(yielded_exposed),
        returns_calls_only: returns_calls_only && reached && !normal,
    })
}

/// The callable declarations within `unit`'s region: the owner's own and
/// each function, lambda and generator expression definition in
/// `executed` (`_queue_function`, `_deferred_function_result`, a generator
/// expression's evaluation), in source-key order.
fn declarations(
    tree: &Tree,
    table: &ModuleTable,
    executed: &HashSet<NodeId>,
    unit: ScanUnit,
) -> Vec<Declaration> {
    let mut nodes: Vec<NodeId> = executed
        .iter()
        .copied()
        .filter(|&node| {
            matches!(
                tree.node(node),
                Node::FunctionDef { .. } | Node::Lambda { .. } | Node::GeneratorExp { .. }
            ) && table.scopes.scope_of(node).is_some()
        })
        .collect();
    if let ScanUnit::Owner(owner) = unit {
        nodes.push(owner);
    }
    let mut declarations: Vec<Declaration> = nodes
        .into_iter()
        .filter_map(|node| table.callable_declaration(tree, node).cloned())
        .collect();
    declarations.sort_by_key(|declaration| declaration.owner);
    declarations.dedup_by_key(|declaration| declaration.owner);
    declarations
}

/// `_declare_function` for a definition; a generator expression declares
/// only its kind.
pub(super) fn declaration(
    tree: &Tree,
    table: &ModuleTable,
    definition: NodeId,
    scope: ScopeId,
) -> Option<Declaration> {
    // Whether the definition's own code (not a nested scope's, nor its
    // decorators and defaults) holds a node `matches` accepts.
    let own = |matches: fn(&Node) -> bool| {
        tree.walk(definition).into_iter().any(|node| {
            node != definition && matches(tree.node(node)) && table.owner(node) == scope
        })
    };
    let yields = || own(|node| matches!(node, Node::Yield { .. } | Node::YieldFrom { .. }));
    let (kind, arguments) = match tree.node(definition) {
        Node::FunctionDef { is_async, args, .. } => {
            (FunctionKind::from_flags(*is_async, yields()), Some(*args))
        }
        Node::Lambda { args, .. } => (FunctionKind::from_flags(false, yields()), Some(*args)),
        Node::GeneratorExp { generators, .. } => {
            let asynchronous = generators.iter().any(|&generator| {
                matches!(
                    tree.node(generator),
                    Node::Comprehension { is_async: true, .. }
                )
            }) || own(|node| matches!(node, Node::Await { .. }));
            let kind = if asynchronous {
                FunctionKind::AsyncGenerator
            } else {
                FunctionKind::Generator
            };
            (kind, None)
        }
        _ => return None,
    };
    Some(declaration_shape(
        tree,
        tree.source_key(definition),
        kind,
        arguments,
    ))
}

fn declaration_shape(
    tree: &Tree,
    owner: SourceKey,
    kind: FunctionKind,
    arguments: Option<NodeId>,
) -> Declaration {
    let Some(Node::Arguments {
        posonlyargs,
        args: positional_or_keyword,
        vararg,
        kwonlyargs,
        kw_defaults,
        kwarg,
        defaults,
    }) = arguments.map(|args| tree.node(args))
    else {
        return Declaration {
            owner,
            kind,
            positional: Vec::new(),
            vararg: None,
            keywords: Vec::new(),
            kwarg: None,
            required: Vec::new(),
        };
    };
    let name = |arg: NodeId| match tree.node(arg) {
        Node::Arg { arg, .. } => arg.to_string(),
        _ => String::new(),
    };
    let positional: Vec<NodeId> = posonlyargs
        .iter()
        .chain(positional_or_keyword)
        .copied()
        .collect();
    let mut required: Vec<SourceKey> = positional
        [..positional.len().saturating_sub(defaults.len())]
        .iter()
        .chain(
            kwonlyargs
                .iter()
                .zip(kw_defaults)
                .filter(|(_, default)| default.is_none())
                .map(|(arg, _)| arg),
        )
        .map(|&arg| tree.source_key(arg))
        .collect();
    required.sort();
    Declaration {
        owner,
        kind,
        positional: positional.iter().map(|&arg| tree.source_key(arg)).collect(),
        vararg: vararg.map(|arg| tree.source_key(arg)),
        keywords: positional_or_keyword
            .iter()
            .chain(kwonlyargs)
            .map(|&arg| (name(arg), tree.source_key(arg)))
            .collect(),
        kwarg: kwarg.map(|arg| tree.source_key(arg)),
        required,
    }
}

/// One walk of a unit's statements in source order.
enum Projection<'t> {
    Selected(&'t HashSet<NodeId>),
    Inventory(RegionExtent),
}

impl Projection<'_> {
    fn contains(&self, node: &NodeId) -> bool {
        match self {
            Self::Selected(nodes) => nodes.contains(node),
            Self::Inventory(_) => true,
        }
    }
}

struct Projector<'t, 'e, 'a> {
    tree: &'t Tree,
    projection: Projection<'t>,
    evaluation: &'e mut ModuleEvaluation<'a>,
    context: &'t ModuleContext<'t>,
    out: UnitBody,
}

impl Projector<'_, '_, '_> {
    fn body(&mut self, body: &[NodeId]) {
        let tree = self.tree;
        for &statement in body {
            self.call_imports(statement);
            match tree.node(statement) {
                Node::Import { names, .. } => self.import(names),
                Node::ImportFrom {
                    module,
                    names,
                    level,
                    ..
                } => self.import_from(statement, module.as_deref(), names, *level),
                Node::ClassDef { body, .. } | Node::With { body, .. } => self.body(body),
                Node::If { body, orelse, .. }
                | Node::While { body, orelse, .. }
                | Node::For { body, orelse, .. } => {
                    self.body(body);
                    self.body(orelse);
                }
                Node::Try {
                    body,
                    handlers,
                    orelse,
                    finalbody,
                    ..
                } => {
                    self.body(body);
                    for &handler in handlers {
                        if let Node::ExceptHandler { body, .. } = tree.node(handler) {
                            self.body(body);
                        }
                    }
                    self.body(orelse);
                    self.body(finalbody);
                }
                Node::Match { cases, .. } => {
                    for &case in cases {
                        if let Node::MatchCase { body, .. } = tree.node(case) {
                            self.body(body);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn import(&mut self, names: &[NodeId]) {
        let tree = self.tree;
        for &alias in names {
            let Node::Alias { name, asname } = tree.node(alias) else {
                continue;
            };
            if !self.projection.contains(&alias) {
                continue;
            }
            let Some(statement) = tree.parent(alias) else {
                continue;
            };
            let mut site = ImportSite::proven(
                tree.source_key(statement),
                ImportRequest {
                    kind: ImportRequestKind::Statement,
                    name: name.to_string(),
                    level: 0,
                    fromlist: Vec::new(),
                    globals: ImportGlobals::Omitted,
                    package_argument: None,
                    level_is_invalid: false,
                },
                name,
            );
            if matches!(self.projection, Projection::Inventory(_)) {
                site.bindings
                    .push((tree.import_binding(alias).to_owned(), name.to_string()));
                self.out.sites.push(site);
                continue;
            }
            self.out.sites.push(site);
            self.out.imports.push(name.to_string());
            let bound = if asname.is_some() {
                name.to_string()
            } else {
                name.split('.').next().unwrap_or(name).to_owned()
            };
            self.out.bindings.push(SourceBinding {
                alias: tree.source_key(alias),
                bases: vec![bound],
                member: ImportedMember::Module,
            });
        }
    }

    fn import_from(
        &mut self,
        statement: NodeId,
        module: Option<&str>,
        names: &[NodeId],
        level: u32,
    ) {
        let tree = self.tree;
        if !self.projection.contains(&statement)
            || CompilerImport::of(tree.node(statement)).is_some()
        {
            return;
        }
        let members = import_members(tree, names);
        // The reaching package binding takes precedence over the loader,
        // even for a top-level entry with no lexical package.
        let anchor = (level != 0).then(|| {
            self.evaluation
                .relative_import_anchor(statement, self.context)
        });
        let base = match &anchor {
            None => Some(module.unwrap_or("").to_owned()),
            Some(LoaderImportAnchor::ExplicitPackage(package)) => {
                package_relative_name(package, level as usize, module.unwrap_or(""))
            }
            Some(_) => relative_base(self.context, level, module),
        };
        let source = tree.source_key(statement);
        let request = ImportRequest {
            kind: ImportRequestKind::Statement,
            name: module.unwrap_or("").to_owned(),
            level,
            fromlist: members.iter().map(|member| (*member).to_owned()).collect(),
            globals: ImportGlobals::Omitted,
            package_argument: None,
            level_is_invalid: false,
        };
        let mut site = match (&base, anchor) {
            (None, anchor) => {
                if !matches!(self.projection, Projection::Inventory(_))
                    && anchor != Some(LoaderImportAnchor::UnknownPackage)
                {
                    return;
                }
                let error = match anchor {
                    Some(LoaderImportAnchor::UnknownPackage) => ImportError::UnknownPackage,
                    Some(LoaderImportAnchor::ExplicitPackage(package)) if !package.is_empty() => {
                        ImportError::BeyondTop
                    }
                    Some(LoaderImportAnchor::ExplicitPackage(_)) => ImportError::NoParent,
                    _ if relative_base(self.context, 1, None).is_some() => ImportError::BeyondTop,
                    _ => ImportError::NoParent,
                };
                let plan = ImportPlan::failed(error);
                ImportSite {
                    source,
                    request: Some(request),
                    owner_plan: plan.clone(),
                    plan,
                    bindings: Vec::new(),
                    witnessed_star: None,
                }
            }
            (Some(base), None | Some(LoaderImportAnchor::PackageAndSpec)) => {
                ImportSite::proven(source, request, base)
            }
            (
                Some(base),
                Some(LoaderImportAnchor::PackageOnly | LoaderImportAnchor::ExplicitPackage(_)),
            ) => {
                let mut site = ImportSite::proven(source, request, base);
                site.plan.requires_runtime_execution = true;
                site.owner_plan.requires_runtime_execution = true;
                site
            }
            (Some(base), Some(LoaderImportAnchor::UnknownPackage)) => {
                // Code the pass cannot follow may rebind `__package__`, so
                // the run-time loader resolves the target. The lexical
                // package is the one the lowered body names, so its
                // candidates enter the image as witnesses.
                if matches!(self.projection, Projection::Selected(_)) {
                    self.out.imports.extend(candidates(base, &members));
                }
                let plan = ImportPlan::failed(ImportError::UnknownPackage);
                ImportSite {
                    source,
                    request: Some(request),
                    owner_plan: plan.clone(),
                    plan,
                    bindings: Vec::new(),
                    witnessed_star: None,
                }
            }
        };
        let star = members.contains(&"*");
        if site.owner_plan.requires_runtime
            && (star
                || !matches!(
                    self.projection,
                    Projection::Inventory(RegionExtent::LoweringInventory)
                ))
        {
            let mut owners = star.then(Vec::new);
            // A prior import may replace metadata. Its ordinary return
            // still reaches the loader binding. An explicit write cuts that
            // path, and a conditional write can contribute another path.
            for package in self.evaluation.statement_packages(statement, self.context) {
                let Some(resolved) =
                    package_relative_name(&package, level as usize, module.unwrap_or(""))
                else {
                    continue;
                };
                if matches!(self.projection, Projection::Selected(_)) {
                    // The lexical witness already belongs to this site.
                    if base.as_ref() != Some(&resolved) {
                        self.out.imports.extend(candidates(&resolved, &members));
                    }
                } else if matches!(
                    self.projection,
                    Projection::Inventory(RegionExtent::ExecutedUnit)
                ) {
                    site.plan.modules.extend(candidates(&resolved, &members));
                }
                // Runtime resolution cannot choose one binding, but every
                // arriving package can require its own __all__ children.
                if let Some(owners) = &mut owners {
                    owners.push(resolved);
                }
            }
            site.record_star_owners(owners);
        }
        site.bindings = names
            .iter()
            .filter_map(|&alias| match tree.node(alias) {
                Node::Alias { name, asname } => Some((
                    asname.as_deref().unwrap_or(name).to_owned(),
                    name.to_string(),
                )),
                _ => None,
            })
            .collect();
        if matches!(self.projection, Projection::Inventory(_)) {
            self.out.sites.push(site);
            return;
        }
        let Some(base) = base else {
            if star {
                self.out.sites.push(site);
            }
            return;
        };
        self.out.imports.extend(site.plan.modules.iter().cloned());
        if !site.plan.requires_runtime && star && !base.is_empty() {
            self.out.star_modules.push(base.clone());
        }
        self.out.sites.push(site);
        for (&alias, member) in names.iter().zip(&members) {
            self.out.bindings.push(SourceBinding {
                alias: tree.source_key(alias),
                bases: vec![base.clone()],
                member: ImportedMember::of(member),
            });
        }
    }

    fn import_node(&mut self, node: NodeId) {
        match self.tree.node(node) {
            Node::Import { names, .. } => self.import(names),
            Node::ImportFrom {
                module,
                names,
                level,
                ..
            } => {
                self.import_from(node, module.as_deref(), names, *level);
            }
            Node::Call { .. } => self.call_import(node),
            _ => unreachable!("only import candidates were selected"),
        }
    }

    /// The import calls a statement's own evaluation executes, in source
    /// order (a nested statement's calls belong to that statement).
    fn call_imports(&mut self, statement: NodeId) {
        let tree = self.tree;
        let mut calls = Vec::new();
        let mut region = vec![statement];
        let mut next = 0;
        while let Some(&node) = region.get(next) {
            next += 1;
            let ast = tree.node(node);
            if matches!(ast, Node::Call { .. }) && self.projection.contains(&node) {
                calls.push(node);
            }
            ast.for_each_child(|child| {
                if !tree.node(child).is_stmt() {
                    region.push(child);
                }
            });
        }
        calls.sort_by_key(|&node| {
            let key = tree.source_key(node);
            (
                key.line,
                key.col,
                std::cmp::Reverse((key.end_line, key.end_col)),
            )
        });
        for call in calls {
            self.call_import(call);
        }
    }

    /// The import calls an expression-bodied unit (a lambda or generator
    /// expression) executes, in source order.
    fn expression_call_imports(&mut self, body: NodeId, scope: ScopeId) {
        let tree = self.tree;
        let table = self.evaluation.table();
        let mut calls: Vec<NodeId> = tree
            .walk(body)
            .into_iter()
            .filter(|&node| {
                matches!(tree.node(node), Node::Call { .. })
                    && self.projection.contains(&node)
                    && table.owner(node) == scope
            })
            .collect();
        calls.sort_by_key(|&node| {
            let key = tree.source_key(node);
            (
                key.line,
                key.col,
                std::cmp::Reverse((key.end_line, key.end_col)),
            )
        });
        for call in calls {
            self.call_import(call);
        }
    }

    /// One import call's absolute candidates and the modules its value may
    /// be (`_collect_import_call` for an absolute request).
    fn call_import(&mut self, call: NodeId) {
        let Node::Call { func, .. } = self.tree.node(call) else {
            return;
        };
        let callees = self.evaluation.identities(*func);
        let tree = self.tree;
        let source = tree.source_key(call);
        // Keep the import signature separate from other possible callees.
        // A dormant function can have one import signature and opaque
        // alternatives. It still has just one import request to inventory.
        let mut signatures = IdentityMask::EMPTY;
        for id in IMPORTERS {
            if callees.intersects(id.mask()) {
                signatures |= id.mask();
            }
        }
        if signatures.is_empty() || signatures != callees {
            for id in IMPORTERS {
                if !signatures.intersects(id.mask())
                    && self.evaluation.class_callee_may_be(*func, id)
                {
                    signatures |= id.mask();
                }
            }
        }
        if signatures.is_empty() {
            return;
        }
        let mut star = None;
        let mut site = ImportSite::runtime(source);
        if !self.evaluation.has_initializer_activation()
            || (signatures == callees && self.evaluation.initializer_import_is_canonical(call))
        {
            // A signature recovered only from a mapping, or one of several
            // reaching importers, contributes files but never a binding.
            for identity in IMPORTERS {
                if signatures.intersects(identity.mask())
                    && let Some(callable) = import_callable(identity)
                {
                    let files_only =
                        signatures != identity.mask() || !callees.intersects(signatures);
                    if let Some(exact) = self.import_arm(call, callable, files_only, &mut star) {
                        site = exact;
                    }
                }
            }
        }
        site.record_star_owners(star);
        self.out.sites.push(site);
    }

    fn import_arm(
        &mut self,
        call: NodeId,
        callable: ImportCallable,
        files_only: bool,
        star: &mut Option<Vec<String>>,
    ) -> Option<ImportSite> {
        let tree = self.tree;
        let source = tree.source_key(call);
        let bound = bind_import_call(tree, call, &callable)?;
        let name_node = bound.role(ImportArgumentRole::Name)?;
        let value = import_name_value(tree, self.evaluation, name_node);
        let name = match &value {
            Some(Scalar::Str(name)) => name.as_utf8(),
            _ => None,
        };
        let dunder = callable.behavior == ImportBehavior::Dunder;
        let level = bound.candidate_level(self.evaluation)?;
        let members = bound.fromlist(self.evaluation);
        let complete =
            !files_only && !bound.requires_runtime_binding && name.is_some() && members.complete;
        let globals = bound.role(ImportArgumentRole::Globals);
        let package = bound.role(ImportArgumentRole::Package);
        let mut request = ImportRequest {
            kind: if dunder {
                ImportRequestKind::DunderImport
            } else {
                ImportRequestKind::ImportModule
            },
            name: name.unwrap_or_default().to_owned(),
            level,
            fromlist: members.names,
            globals: ImportGlobals::from_operand(tree, self.evaluation, globals),
            package_argument: package.map(|node| self.evaluation.metadata_value(node)),
            level_is_invalid: false,
        };
        // These are possible files only. Do not pair independently joined
        // names and packages or infer a binding from their presence.
        if let Some(name) = name
            && name.starts_with('.')
            && !matches!(
                self.projection,
                Projection::Inventory(RegionExtent::LoweringInventory)
            )
            && matches!(request.package_argument, Some(MetadataValue::Unknown))
            && let Some(package) = package
        {
            let tail = name.trim_start_matches('.');
            let depth = name.len() - tail.len();
            let loader = relative_base(self.context, 1, None);
            for anchor in self.evaluation.import_spellings(package, loader) {
                self.out
                    .imports
                    .extend(package_relative_name(&anchor, depth, tail));
            }
        }
        let mut anchors = if level > 0
            && !matches!(
                self.projection,
                Projection::Inventory(RegionExtent::LoweringInventory)
            )
            && globals.is_some_and(|node| {
                self.evaluation
                    .identities(node)
                    .intersects(PythonIdentity::CURRENT_GLOBALS.mask())
            }) {
            self.evaluation.statement_packages(call, self.context)
        } else {
            Vec::new()
        };
        if name.is_none() && anchors.len() > 1 {
            anchors.sort_unstable();
            anchors.dedup();
            if anchors.len() > 1 {
                anchors.clear();
            }
        }
        if !complete || !anchors.is_empty() {
            let members: Vec<_> = request.fromlist.iter().map(String::as_str).collect();
            let mut arm_star = members.contains(&"*").then(|| star.get_or_insert_default());
            let mut record = |base: &str| {
                self.out.imports.extend(candidates(base, &members));
                if let Some(owners) = arm_star.as_mut() {
                    owners.push(base.to_owned());
                }
            };
            let mut retain = |request: &ImportRequest| {
                if dunder && request.name.starts_with('.') {
                    return;
                }
                if !complete && let Ok(base) = request.call_base() {
                    record(&base);
                }
                for anchor in &anchors {
                    if let Some(base) = package_relative_name(anchor, level as usize, &request.name)
                    {
                        record(&base);
                    }
                }
            };
            if name.is_some() {
                retain(&request);
            } else {
                for spelling in import_name_witnesses(tree, self.evaluation, name_node) {
                    request.name = spelling;
                    retain(&request);
                }
            }
        }
        let inventory = matches!(self.projection, Projection::Inventory(_));
        if files_only {
            return None;
        }
        let site = if complete && !(dunder && request.name.starts_with('.')) {
            let site = ImportSite::call(source, request);
            if !inventory {
                self.out.imports.extend(site.plan.modules.iter().cloned());
            }
            site
        } else {
            ImportSite::runtime(source)
        };
        // A dynamic fromlist admits both return shapes independently of
        // file retention. An uncertain name never publishes a binding.
        if let Some(name) = name
            && level == 0
            && !name.is_empty()
            && !name.starts_with('.')
            && dunder
        {
            self.out.bindings.push(SourceBinding {
                alias: source,
                bases: absolute_dunder_returned_modules(&[name.to_owned()], members.truth),
                member: ImportedMember::Module,
            });
        } else if !dunder
            && callable.behavior != ImportBehavior::Finder
            && !site.plan.modules.is_empty()
        {
            self.out.bindings.push(SourceBinding {
                alias: source,
                bases: site.plan.modules.clone(),
                member: ImportedMember::Module,
            });
        }
        Some(site)
    }
}

const IMPORTERS: [PythonIdentity; 3] = [
    PythonIdentity::BUILTINS_IMPORT,
    PythonIdentity::IMPORTLIB_IMPORT_MODULE,
    PythonIdentity::IMPORTLIB_FIND_SPEC,
];

/// Missing operands have defaults only when no expansion can supply them.
enum ImportOperand {
    Explicit(NodeId),
    Omitted,
    Expanded,
}

/// A call's operands bound to their import roles.
pub(crate) struct BoundImportCall {
    roles: Vec<(ImportArgumentRole, NodeId)>,
    /// A starred or `**` operand leaves the binding to run time.
    requires_runtime_binding: bool,
}

impl BoundImportCall {
    fn operand(&self, role: ImportArgumentRole) -> ImportOperand {
        match self.role(role) {
            Some(node) => ImportOperand::Explicit(node),
            None if self.requires_runtime_binding => ImportOperand::Expanded,
            None => ImportOperand::Omitted,
        }
    }

    fn fromlist(&self, evaluation: &mut ModuleEvaluation<'_>) -> FromList {
        match self.operand(ImportArgumentRole::Fromlist) {
            ImportOperand::Explicit(node) => evaluation.fromlist(node),
            ImportOperand::Omitted => FromList {
                names: Vec::new(),
                complete: true,
                truth: Some(false),
            },
            ImportOperand::Expanded => FromList {
                names: Vec::new(),
                complete: false,
                truth: None,
            },
        }
    }

    /// An empty expansion witnesses the default level, but never proves it.
    fn candidate_level(&self, evaluation: &mut ModuleEvaluation<'_>) -> Option<u32> {
        match self.operand(ImportArgumentRole::Level) {
            ImportOperand::Omitted | ImportOperand::Expanded => Some(0),
            ImportOperand::Explicit(node) => match evaluation.value(node)? {
                Scalar::Int(level) => u32::try_from(level.as_i64()?).ok(),
                Scalar::Bool(level) => Some(u32::from(level)),
                _ => None,
            },
        }
    }

    pub(crate) fn role(&self, role: ImportArgumentRole) -> Option<NodeId> {
        self.roles
            .iter()
            .find(|(bound, _)| *bound == role)
            .map(|&(_, node)| node)
    }
}

/// `bind_static_import_call_arguments`: `None` when Python's binding must
/// fail (a missing, excess, duplicate or unexpected argument).
pub(crate) fn bind_import_call(
    tree: &Tree,
    call: NodeId,
    callable: &ImportCallable,
) -> Option<BoundImportCall> {
    let Node::Call { args, keywords, .. } = tree.node(call) else {
        return None;
    };
    let names = callable.parameter_names;
    let keyword = |node: NodeId| match tree.node(node) {
        Node::Keyword { arg, value } => Some((arg.as_deref(), *value)),
        _ => None,
    };
    if callable.positional_only
        && keywords
            .iter()
            .any(|&node| keyword(node).is_some_and(|(arg, _)| arg.is_some()))
    {
        return None;
    }
    let positional_minimum = args
        .iter()
        .filter(|&&node| !matches!(tree.node(node), Node::Starred { .. }))
        .count();
    if positional_minimum > names.len() {
        return None;
    }
    let mut bound: Vec<(&str, NodeId)> = Vec::new();
    let mut requires_runtime_binding = false;
    for &argument in args {
        if matches!(tree.node(argument), Node::Starred { .. }) {
            requires_runtime_binding = true;
        } else if !requires_runtime_binding {
            bound.push((names[bound.len()], argument));
        }
    }
    for &node in keywords {
        let (arg, value) = keyword(node)?;
        let Some(arg) = arg else {
            requires_runtime_binding = true;
            continue;
        };
        let index = names.iter().position(|name| *name == arg)?;
        if bound.iter().any(|(name, _)| *name == arg) || index < positional_minimum {
            return None;
        }
        bound.push((names[index], value));
    }
    if !requires_runtime_binding
        && names[..callable.minimum_arguments]
            .iter()
            .any(|name| !bound.iter().any(|(bound, _)| bound == name))
    {
        return None;
    }
    let roles = names
        .iter()
        .zip(callable.argument_roles)
        .filter_map(|(name, role)| {
            bound
                .iter()
                .find(|(bound, _)| bound == name)
                .map(|&(_, node)| (*role, node))
        })
        .collect();
    Some(BoundImportCall {
        roles,
        requires_runtime_binding,
    })
}
