//! Synchronous, revision-owned deferred source queries on the frontend carrier.

mod application_entries;
mod corpus;
pub(super) use corpus::capture_request;
pub(crate) use corpus::run_corpus;
mod builtin_bindings;
mod initializers;
mod program;
#[cfg(all(feature = "filesystem-discovery", molt_backend_daemon))]
pub(super) use program::FilesystemState;
mod source_bodies;
mod transfer;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use molt_discovery::closed_world::premise::CallbackWritable;
use molt_discovery::closed_world::program::{
    OwnerEvaluationCache, OwnerQuery, OwnerTransferKind, ProgramModule, ProgramSource,
    ProgramSourceRefusal, ProgramSyntax, SourceIdentity,
};
use molt_discovery::closed_world::scan::ModuleContext;
use molt_discovery::closed_world::transfer::{CodeRebinding, UnitEntry, UnitPolicy};
use molt_discovery::namespace_summary::{
    InitializerBuiltinWrites, NamespaceSummary, namespace_summary,
};
use molt_discovery::{SourceKey, TargetMinor};
use molt_ir::addressed_program::FunctionDigest;
use molt_ir::deterministic_hash::{HashMap, HashSet};
use molt_python_identity::Bits;

use super::protocol::schema_generated as wire;
use super::syntax_facts::{bind_declared_source, is_sha256, source_text, text_key};
use transfer::SourceKeys;

fn normal_none_intrinsics(words: &[u64]) -> Result<Bits<4>, String> {
    let mask = Bits(
        words
            .try_into()
            .map_err(|_| "normal intrinsic results need four identity words")?,
    );
    if !molt_discovery::catalog_generated::FEATURE_DEPENDENT_NONE_INTRINSICS.contains(mask) {
        return Err("invalid intrinsic in normal return premise".into());
    }
    Ok(mask)
}

/// Activations include class and type-alias bodies as well as functions.
/// An absent coordinate is still a negative premise answer for this source.
fn activation_key(key: &wire::SourceKey) -> Option<SourceKey> {
    use molt_discovery::SourceKind;
    let kind = SourceKind::from_name(&key.kind)?;
    if !matches!(
        kind,
        SourceKind::FunctionDef
            | SourceKind::AsyncFunctionDef
            | SourceKind::ClassDef
            | SourceKind::TypeAlias
            | SourceKind::Lambda
            | SourceKind::GeneratorExp
    ) {
        return None;
    }
    Some(SourceKey {
        line: key.line,
        col: key.col,
        end_line: key.end_line,
        end_col: key.end_col,
        kind,
    })
}

struct OwnerNamespace {
    own_writes: Option<Vec<Box<str>>>,
    refinements: HashSet<SourceKey>,
    initializer_builtin_writes: InitializerBuiltinWrites,
    initializer_writes: Vec<molt_discovery::namespace_summary::InitializerWrite>,
    builtin_writes: Box<[builtin_bindings::NamedWrite]>,
    #[cfg(all(feature = "filesystem-discovery", any(unix, windows)))]
    foreign_writes: Vec<molt_discovery::namespace_summary::WriteRow>,
    #[cfg(all(feature = "filesystem-discovery", any(unix, windows)))]
    own_namespace_line: u32,
    #[cfg(all(feature = "filesystem-discovery", any(unix, windows)))]
    own_namespace_deletes: Vec<molt_discovery::namespace_summary::OwnNamespaceDeleteRow>,
}

impl OwnerNamespace {
    fn collect(summary: std::borrow::Cow<'_, NamespaceSummary>) -> Self {
        Self {
            own_writes: summary
                .own_names
                .as_ref()
                .map(|names| names.iter().cloned().collect()),
            refinements: summary
                .foreign_writes
                .iter()
                .filter(|row| row.key_source.is_some() || !row.borrowed_if.is_empty())
                .filter_map(|row| row.source_owner)
                .collect(),
            initializer_builtin_writes: summary.initializer_builtin_writes(),
            initializer_writes: summary.initializer_writes.clone(),
            builtin_writes: builtin_bindings::builtin_writes(&summary),
            #[cfg(all(feature = "filesystem-discovery", any(unix, windows)))]
            own_namespace_line: summary.own_namespace_line,
            #[cfg(all(feature = "filesystem-discovery", any(unix, windows)))]
            own_namespace_deletes: summary.own_namespace_deletes.clone(),
            #[cfg(all(feature = "filesystem-discovery", any(unix, windows)))]
            foreign_writes: summary.into_owned().foreign_writes,
        }
    }
}

/// A Q1 computation can hand its exact admitted syntax and namespace inputs
/// to the same connection without building an SSA until an owner is requested.
pub(super) struct PreparedSource {
    declarations: wire::ModuleNamesFacts,
    program: ProgramSource,
    namespace: Arc<OwnerNamespace>,
}

impl PreparedSource {
    pub(super) fn new(
        program: ProgramSource,
        summary: &NamespaceSummary,
        declarations: wire::ModuleNamesFacts,
    ) -> Self {
        Self {
            declarations,
            program,
            namespace: Arc::new(OwnerNamespace::collect(std::borrow::Cow::Borrowed(summary))),
        }
    }
}

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
enum SourceSlot {
    Path(String),
    Inline(String),
}

#[derive(Hash, PartialEq, Eq)]
struct SourceView {
    slot: SourceSlot,
    target: TargetMinor,
    support_roots: Vec<String>,
}

impl SourceView {
    fn of(source: &wire::SyntaxFactsSource, target: TargetMinor) -> Self {
        Self::new(
            source.path.as_deref(),
            &source.key,
            target,
            &source.support_roots,
        )
    }

    fn new(path: Option<&str>, digest: &str, target: TargetMinor, roots: &[String]) -> Self {
        let slot = match path {
            Some(path) => SourceSlot::Path(path.into()),
            None => SourceSlot::Inline(digest.into()),
        };
        Self {
            slot,
            target,
            support_roots: roots.to_vec(),
        }
    }
}

/// The latest publication of each kind belongs to its parsed generation.
/// The locks only exchange immutable publications. Readers retain their
/// own references during I/O and while binding an output.
struct SourceProducts {
    declarations: wire::ModuleNamesFacts,
    initializer: std::sync::Mutex<Option<initializers::InitializerOutcome>>,
    callables: std::sync::Mutex<Option<Arc<source_bodies::PublishedCallables>>>,
}

impl SourceProducts {
    fn new(declarations: wire::ModuleNamesFacts) -> Arc<Self> {
        Arc::new(Self {
            declarations,
            initializer: Default::default(),
            callables: Default::default(),
        })
    }
}

struct SourceRevision {
    products: Arc<SourceProducts>,
    digest: String,
    source: Arc<ProgramSource>,
    namespaces: HashMap<Option<String>, Arc<OwnerNamespace>>,
    file_execution: Option<(Vec<String>, bool)>,
}

impl SourceRevision {
    fn namespace(&mut self, package: Option<&str>, target: TargetMinor) -> Arc<OwnerNamespace> {
        Arc::clone(
            self.namespaces
                .entry(package.map(str::to_owned))
                .or_insert_with(|| {
                    Arc::new(OwnerNamespace::collect(std::borrow::Cow::Owned(
                        namespace_summary(self.source.tree(), package, target),
                    )))
                }),
        )
    }
}

/// Each parsed generation stays with its source slot and target. Discovery
/// and owner queries share the tree that the initializer can lower.
#[derive(Default)]
struct SourceRevisions {
    profile: Option<molt_ir::backend_environment::ProfileStream>,
    parses: usize,
    parse_us: u64,
    bind_us: u64,
    slots: HashMap<SourceView, SourceRevision>,
}

impl SourceRevisions {
    fn install(
        &mut self,
        target: TargetMinor,
        source: &wire::SyntaxFactsSource,
        fresh: PreparedSource,
    ) {
        let slot = SourceView::of(source, target);
        if let Some(prior) = self.slots.get_mut(&slot)
            && prior.digest == source.key
        {
            prior
                .namespaces
                .insert(source.package.clone(), fresh.namespace);
            return;
        }
        self.slots.insert(
            slot,
            SourceRevision {
                products: SourceProducts::new(fresh.declarations),
                digest: source.key.clone(),
                source: Arc::new(fresh.program),
                file_execution: None,
                namespaces: [(source.package.clone(), fresh.namespace)]
                    .into_iter()
                    .collect(),
            },
        );
    }

    fn acquire(
        &mut self,
        target: TargetMinor,
        input: &wire::SyntaxFactsSource,
    ) -> Result<Option<(&mut SourceRevision, bool)>, ProgramSourceRefusal> {
        self.acquire_with(SourceView::of(input, target), &input.key, || {
            source_text(input)
        })
    }

    fn acquire_with<'text>(
        &mut self,
        mut view: SourceView,
        digest: &str,
        read: impl FnOnce() -> Option<std::borrow::Cow<'text, str>>,
    ) -> Result<Option<(&mut SourceRevision, bool)>, ProgramSourceRefusal> {
        let installed =
            |view: &SourceView| self.slots.get(view).is_some_and(|row| row.digest == digest);
        if installed(&view) {
            return Ok(self.slots.get_mut(&view).map(|revision| (revision, false)));
        }
        if matches!(view.slot, SourceSlot::Path(_)) {
            let path = std::mem::replace(&mut view.slot, SourceSlot::Inline(digest.into()));
            if installed(&view) {
                return Ok(self.slots.get_mut(&view).map(|revision| (revision, false)));
            }
            view.slot = path;
        }
        let Some(text) = read() else {
            return Ok(None);
        };
        let start = std::time::Instant::now();
        let syntax = ProgramSyntax::admit(&text, view.target);
        self.parses += 1;
        let elapsed = start.elapsed();
        self.parse_us += elapsed.as_micros() as u64;
        use molt_passes::tir::pass_delta::{CompilerEvent, CompilerStage, Unit, WorkResult};
        let record = |stage, elapsed, ok| {
            if let Some(stream) = &self.profile {
                CompilerEvent::new(
                    stage,
                    Unit::Source {
                        digest,
                        roots: &view.support_roots,
                    },
                    elapsed,
                    if ok {
                        WorkResult::Computed
                    } else {
                        WorkResult::Refused
                    },
                )
                .emit(stream);
            }
        };
        record(CompilerStage::Parse, elapsed, syntax.is_ok());
        let syntax = syntax?;
        let start = std::time::Instant::now();
        let bound = bind_declared_source(syntax, &view.support_roots);
        let elapsed = start.elapsed();
        self.bind_us += elapsed.as_micros() as u64;
        record(CompilerStage::Bind, elapsed, bound.is_ok());
        let (source, declarations) = bound?;
        let revision = self.slots.entry(view).insert_entry(SourceRevision {
            products: SourceProducts::new(declarations),
            digest: digest.into(),
            source: Arc::new(source),
            file_execution: None,
            namespaces: HashMap::default(),
        });
        Ok(Some((revision.into_mut(), true)))
    }
}

/// A stdio connection is request-serial. Each client operation owns exactly
/// the source generations it uses, and replaces a changed path atomically.
#[derive(Default)]
pub(super) struct OwnerSession {
    pub(super) image_request: Option<super::image::Pending>,
    syntax_parallelism: Option<usize>,
    operation: Option<u64>,
    program: program::ProgramState,
    // The database remains warm when a new compiler operation replaces its
    // per-request query state. The publication fence still checks its inputs.
    #[cfg(all(feature = "filesystem-discovery", any(unix, windows)))]
    filesystem: program::FilesystemState,
    evaluation: OwnerEvaluationCache,
    revisions: SourceRevisions,
    held_initializers: BTreeMap<String, initializers::HeldInitializer>,
    held_application: Option<molt_ir::addressed_program::AddressedProgram>,
    initializer_owners: HashMap<FunctionDigest, String>,
}

/// Keep the source and its namespace analysis on the same admitted revision.
struct LoweringSource {
    products: Arc<SourceProducts>,
    source: Arc<ProgramSource>,
    namespace: Arc<OwnerNamespace>,
    parsed: bool,
    pinned_classes: PinnedClasses,
}

/// Resolved once, at source admission. Later stages carry the typed class.
type PinnedClasses = Arc<
    [(
        molt_discovery::NodeId,
        molt_discovery::pinned_class::PinnedClass,
    )],
>;

impl OwnerSession {
    fn lowering_source(
        &mut self,
        module: &str,
        input: &wire::SyntaxFactsSource,
        target: TargetMinor,
    ) -> Result<LoweringSource, String> {
        if let Some(held) = self.held_filesystem_source(module, input, target)? {
            return Ok(held);
        }
        let Some((revision, parsed)) = self
            .revisions
            .acquire(target, input)
            .map_err(|error| format!("lowering source for {module}: {error:?}"))?
        else {
            return Err(format!("lowering source changed: {module}"));
        };
        Ok(LoweringSource {
            products: Arc::clone(&revision.products),
            namespace: revision.namespace(input.package.as_deref(), target),
            source: revision.source.clone(),
            parsed,
            pinned_classes: PinnedClasses::default(),
        })
    }

    pub(super) fn syntax_parallelism(&mut self) -> usize {
        *self
            .syntax_parallelism
            .get_or_insert_with(|| std::thread::available_parallelism().map_or(1, usize::from))
    }

    fn replace_initializers(
        &mut self,
        replaced: &BTreeSet<String>,
        candidates: Vec<initializers::HeldInitializer>,
    ) -> Result<(), String> {
        let mut new_owners = HashMap::default();
        for candidate in &candidates {
            let module = &candidate.publication.authority.context.module;
            for digest in candidate.program.digests() {
                if self
                    .held_application
                    .as_ref()
                    .is_some_and(|body| body.ships(digest))
                    || self
                        .initializer_owners
                        .get(digest)
                        .is_some_and(|owner| !replaced.contains(owner))
                    || new_owners.insert(*digest, module.clone()).is_some()
                {
                    return Err(format!("multiple owners of compiler body {digest}"));
                }
            }
        }
        for module in replaced {
            self.forget_initializer(module);
        }
        self.initializer_owners.extend(new_owners);
        self.held_initializers
            .extend(candidates.into_iter().map(|candidate| {
                (
                    candidate.publication.authority.context.module.clone(),
                    candidate,
                )
            }));
        Ok(())
    }

    fn forget_initializer(&mut self, module: &str) {
        if let Some(prior) = self.held_initializers.remove(module) {
            for digest in prior.program.digests() {
                self.initializer_owners.remove(digest);
            }
        }
    }

    #[cfg(feature = "native-backend")]
    pub(super) fn holds_initializer(&self, digest: &FunctionDigest) -> bool {
        self.initializer_owners.contains_key(digest)
            || self
                .held_application
                .as_ref()
                .is_some_and(|body| body.ships(digest))
    }

    #[cfg(feature = "native-backend")]
    pub(super) fn take_initializers(
        &mut self,
        digests: impl IntoIterator<Item = FunctionDigest>,
    ) -> Result<Vec<molt_ir::addressed_program::AddressedProgram>, String> {
        let mut requested = BTreeMap::<&str, BTreeSet<_>>::new();
        let mut application = BTreeSet::new();
        for digest in digests {
            if self
                .held_application
                .as_ref()
                .is_some_and(|body| body.ships(&digest))
            {
                application.insert(digest);
                continue;
            }
            let module = self
                .initializer_owners
                .get(&digest)
                .ok_or_else(|| format!("unavailable held initializer body {digest}"))?;
            requested.entry(module).or_default().insert(digest);
        }
        let mut fragments =
            Vec::with_capacity(requested.len() + usize::from(!application.is_empty()));
        if !application.is_empty() {
            let held = self
                .held_application
                .as_mut()
                .expect("admitted application owner");
            fragments.push(held.take_compiler_fragment(&application)?);
            if held.digests().is_empty() {
                self.held_application = None;
            }
        }

        let mut consumed_modules = Vec::new();
        for (module, digests) in requested {
            let held = self
                .held_initializers
                .get_mut(module)
                .expect("indexed initializer owner");
            fragments.push(held.program.take_compiler_fragment(&digests)?);
            if held.program.digests().is_empty() {
                consumed_modules.push(module.to_owned());
            }
        }
        for fragment in &fragments {
            for digest in fragment.digests() {
                self.initializer_owners.remove(digest);
            }
        }
        for module in consumed_modules {
            self.held_initializers.remove(&module);
        }
        Ok(fragments)
    }

    pub(super) fn symbolic_body(&self, digest: &FunctionDigest) -> Option<&molt_ir::FunctionIR> {
        self.held_application
            .as_ref()
            .and_then(|program| program.symbolic_body(digest))
            .or_else(|| {
                let module = self.initializer_owners.get(digest)?;
                self.held_initializers
                    .get(module)?
                    .program
                    .symbolic_body(digest)
            })
    }

    pub(super) fn begin(&mut self, operation: u64) {
        if self.operation != Some(operation) {
            self.revisions.slots.clear();
            self.held_initializers.clear();
            self.held_application = None;
            self.initializer_owners.clear();
            self.program = program::ProgramState::default();
            self.evaluation = OwnerEvaluationCache::default();
            self.operation = Some(operation);
        }
    }

    pub(super) fn admit(
        &mut self,
        target: TargetMinor,
        source: &wire::SyntaxFactsSource,
        fresh: PreparedSource,
    ) {
        self.revisions.install(target, source, fresh);
    }

    pub(super) fn answer(
        &mut self,
        request: &wire::OwnerScansRequest,
    ) -> Result<wire::OwnerScansResponse, String> {
        let target =
            TargetMinor::from_minor(request.target_minor).ok_or("unsupported owner scan target")?;
        let input = &request.source;
        if !is_sha256(&input.key)
            || (input.path.is_none() && input.text.is_none())
            || !input.support_roots.is_empty()
        {
            return Err(
                "owner scans require a complete source with a content key and path or text".into(),
            );
        }
        if let Some(text) = &input.text
            && text_key(text) != input.key
        {
            return Err("owner scan source text does not match its content key".into());
        }
        self.begin(request.operation);
        let mut answer = wire::OwnerScansResponse {
            producer: super::SOURCE_PUBLICATION_PRODUCER.into(),
            source_key: input.key.clone(),
            source_missing: false,
            source_parsed: false,
            initializer_solves: 0,
            foreign_slots: Vec::new(),
            normal_result_reads: vec![0; 4],
            answers: Vec::new(),
        };
        let Some((revision, parsed)) = self
            .revisions
            .acquire(target, input)
            .map_err(|err| format!("owner scan source refused: {err:?}"))?
        else {
            answer.source_missing = true;
            return Ok(answer);
        };
        answer.source_parsed = parsed;
        answer
            .answers
            .resize_with(request.queries.len(), || wire::OwnerScanAnswer {
                keys: Vec::new(),
                read_opaque: false,
                transfer: None,
            });
        let premise = &request.premise;
        if premise.foreign_writes.is_none() || premise.code_rebinding {
            return Ok(answer);
        }
        let namespace = revision.namespace(input.package.as_deref(), target);
        let source = &revision.source;
        let owner =
            |key: &wire::SourceKey| activation_key(key).filter(|key| source.has_owner(*key));
        let words = |items: &[String]| {
            items
                .iter()
                .map(|s| Box::<str>::from(s.as_str()))
                .collect::<Vec<_>>()
        };
        let callback = CallbackWritable::from_spelled_premise(
            &source.table().names,
            premise.foreign_writes.as_deref().map(words).as_deref(),
            premise.foreign_universe.as_deref().map(words).as_deref(),
            namespace.own_writes.as_deref(),
        )
        .with_initializer_writes(&source.table().names, &namespace.initializer_writes);
        let opaque = premise
            .opaque_activation_sources
            .as_ref()
            .map(|rows| {
                rows.iter()
                    .map(|key| activation_key(key).ok_or("unknown activation kind"))
                    .collect::<Result<Vec<_>, _>>()
            })
            .transpose()?;
        let members = |words: &[u64]| {
            words
                .try_into()
                .map(Bits::<3>)
                .map_err(|_| String::from("owner scan needs three member mask words"))
        };
        let policy = UnitPolicy {
            callback: &callback,
            canonical_imports: true,
            noncanonical_imports: &premise.noncanonical_imports,
            callback_member_writes: members(&premise.member_writes)?,
            entry_invalid_members: members(&premise.entry_member_writes)?,
            normal_none_intrinsics: normal_none_intrinsics(&premise.normal_none_intrinsics)?,
            foreign_writes_builtins: premise.foreign_writes.as_deref().is_some_and(|words| {
                words
                    .iter()
                    .any(|word| word == molt_discovery::module_names::MODULE_BUILTINS)
            }),
            target_minor: target.minor(),
            target_sys_platform: request.target_sys_platform.as_deref(),
            entry: UnitEntry::MODULE,
            native_class_preparation: true,
            activation_arguments: &[],
            code_rebinding: CodeRebinding::Closed,
        };
        let module = ProgramModule {
            identity: SourceIdentity::Module(request.module_name.as_deref().unwrap_or("__main__")),
            source,
            context: ModuleContext {
                module_name: request.module_name.as_deref(),
                is_package: request.is_package,
            },
            policy: &policy,
            opaque_activation_sources: opaque.as_deref(),
        };
        let mut eligible = Vec::new();
        for (index, query) in request.queries.iter().enumerate() {
            let Some(key) = owner(&query.owner).filter(|key| !namespace.refinements.contains(key))
            else {
                continue;
            };
            let Some(kind) = source.transfer_kind(key) else {
                continue;
            };
            if kind == OwnerTransferKind::StraightLineCalls {
                let spellings = &request.source_execution_names;
                if revision
                    .file_execution
                    .as_ref()
                    .is_none_or(|(prior, _)| prior != spellings)
                {
                    revision.file_execution =
                        Some((spellings.clone(), source.references_any(spellings)));
                }
                if revision
                    .file_execution
                    .as_ref()
                    .is_some_and(|(_, found)| *found)
                {
                    continue;
                }
            }
            let arguments = query
                .arguments
                .iter()
                .map(|arg| (arg.slot as usize, Box::<str>::from(arg.value.as_str())))
                .collect::<Vec<_>>();
            eligible.push((index, key, kind, arguments));
        }
        let batch = eligible
            .iter()
            .map(|(_, key, _, arguments)| OwnerQuery {
                owner: *key,
                arguments,
                opaque_activation_sources: opaque.as_deref(),
            })
            .collect::<Vec<_>>();
        let before = self.evaluation.initializer_solves();
        for ((index, _, kind, _), scan) in eligible.iter().zip(
            module
                .scan_owners_resident(&batch, &mut self.evaluation)
                .map_err(|err| format!("owner scan refused: {err:?}"))?,
        ) {
            let mut keys = SourceKeys::default();
            let transfer = keys.transfer(&scan, *kind);
            answer.answers[*index] = wire::OwnerScanAnswer {
                keys: keys.keys,
                read_opaque: scan.read_opaque,
                transfer,
            };
        }
        answer.initializer_solves = self.evaluation.initializer_solves() - before;
        answer.normal_result_reads = self.evaluation.normal_result_reads().0.to_vec();
        answer.foreign_slots = self
            .evaluation
            .foreign_slots()
            .iter()
            .map(ToString::to_string)
            .collect();
        Ok(answer)
    }
}
