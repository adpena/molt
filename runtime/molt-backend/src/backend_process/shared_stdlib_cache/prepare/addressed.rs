//! Native archive preparation from an admitted symbolic program.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use molt_backend::passes::{AppCallableRequirements, SourceSplitNames};
use molt_backend::tir::cache::CompilationCache;
use molt_backend::{
    FunctionIR, NativeBackendModuleContext, NativePreparedSource, NativeSourceFunction, SimpleIR,
};
use molt_ir::addressed_program::{
    BodyOrigin, FunctionDeclaration, FunctionDigest, ResolvedBody, ResolvedProgram,
};
use molt_ir::backend_environment::{BackendEnv, BackendEnvironment};
use molt_ir::call_binding::PythonSignature;
use molt_ir::content_digest::CompilationCacheKey;
use molt_ir::function_table::project_document_rows;
use molt_ir::runtime_callable_abi_generated::CompiledExecutionEntry;
use molt_ir::stdlib_modules::bind_stdlib_functions;
use molt_ir::{FunctionId, FunctionSet, FunctionTable, PartitionReleaseObservers};
use molt_tir::trampolines::CallableMetadata;

use super::super::super::daemon::{DaemonCache, StdlibPlanLease};
use super::super::super::native_batch::NativeBatchObjectJob;
use super::super::{NativeObjectCache, admit_or_invalidate_shared_stdlib_cache};
use super::partition::PreparedStdlibPartition;
use super::request::NativeStdlibCachePrepare;
use super::{NativeApplicationArtifactOptions, StdlibPartitionObserver};

#[cfg(test)]
mod tests;

#[derive(PartialEq, Eq)]
struct ResolvedSite {
    operation: usize,
    provider: Box<str>,
    publication: Option<PythonSignature>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct ApplicationSourceKey([u8; 32]);

pub(crate) struct RetainedApplicationSource {
    prepared: NativePreparedSource,
}

impl RetainedApplicationSource {
    pub(crate) fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.prepared.abi.param_types.capacity()
                * std::mem::size_of::<molt_ir::tir::types::TirType>()
            + self.prepared.abi.parameter_custody.capacity()
                * std::mem::size_of::<molt_ir::ParameterCustody>()
            + self
                .prepared
                .facts
                .callables
                .as_ref()
                .map_or(0, |callables| {
                    std::mem::size_of::<CallableMetadata>() + callables.retained_bytes()
                })
    }
}

fn application_source_key(program: &ResolvedProgram, id: FunctionId) -> ApplicationSourceKey {
    let mut key = CompilationCacheKey::new(b"molt-addressed-native-source-v1");
    key.field(b"body", program.digest(id).as_bytes());
    program.builtin_load_proof(id).add_to_key(&mut key);
    for (index, target, publication) in program.bindings(id) {
        let provider = &program.declarations()[target.index()];
        key.field(b"operation", &(index as u64).to_be_bytes());
        key.field(b"provider", provider.symbol().as_bytes());
        key.field(b"extern", &[u8::from(provider.is_extern())]);
        if let Some(publication) = publication {
            key.field(
                b"publication",
                &serde_json::to_vec(publication).expect("callable signature"),
            );
        }
    }
    ApplicationSourceKey(key.finish_bytes())
}

/// Decide from the original declaration. After splitting, even a large
/// function may have a tiny replacement stub with different dependencies.
struct SourceCandidate {
    key: ApplicationSourceKey,
    oversized: Option<(usize, Option<CompiledExecutionEntry>)>,
}

impl SourceCandidate {
    fn admits(&self, facts: &NativeSourceFunction) -> bool {
        self.oversized
            .is_none_or(|(limit, entry)| facts.split_refused_for(limit, entry))
    }
}

fn source_keys(
    program: &ResolvedProgram,
    application: &[FunctionId],
    limit: usize,
    request: &NativeStdlibCachePrepare<'_>,
) -> BTreeMap<String, SourceCandidate> {
    if request.native_output_kind != crate::backend_process::NativeArtifactKind::Archive
        || request.environment.compilation_diagnostics_requested()
    {
        return BTreeMap::new();
    }
    application
        .iter()
        .copied()
        .filter_map(|id| {
            let header = &program.declarations()[id.index()];
            (!header.is_extern()).then(|| {
                (
                    header.symbol().to_owned(),
                    SourceCandidate {
                        key: application_source_key(program, id),
                        oversized: (program.operation_count(id) > limit)
                            .then(|| (limit, program.compiled_entry(id))),
                    },
                )
            })
        })
        .collect()
}

fn publish_application_sources(
    ir: &SimpleIR,
    options: &mut NativeApplicationArtifactOptions<'_>,
    mut keys: BTreeMap<String, SourceCandidate>,
    resident: &DaemonCache,
) {
    let (Some(context), Some(facts)) = (&options.module_context, &mut options.source_facts) else {
        return;
    };
    if keys.is_empty() {
        return;
    }
    let table = FunctionTable::of(&ir.functions);
    let rows = ir
        .functions
        .iter()
        .zip(facts)
        .filter_map(|(function, facts)| {
            let candidate = keys.remove(&function.name)?;
            if !candidate.admits(facts) {
                return None;
            }
            let key = candidate.key;
            let abi = context.function_linkage_abi(&function.name)?;
            if facts.contract.is_none() || function.is_extern {
                return None;
            }
            let mut callables = CallableMetadata::default();
            let has_gpu_operations = callables.extend_function(function, &table);
            facts.callables = Some(Arc::new(callables));
            if has_gpu_operations {
                return None;
            }
            Some((
                key,
                Arc::new(RetainedApplicationSource {
                    prepared: NativePreparedSource {
                        facts: facts.clone(),
                        abi: abi.clone(),
                    },
                }),
            ))
        })
        .collect::<Vec<_>>();
    resident.retain_application_sources(rows);
}

#[derive(PartialEq, Eq)]
struct StdlibSourceInput {
    digest: FunctionDigest,
    sites: Vec<ResolvedSite>,
    symbolic_abi_dependencies: Vec<Box<str>>,
}

struct Selection {
    application: Vec<FunctionId>,
    library: Vec<FunctionId>,
    inputs: Vec<StdlibSourceInput>,
    occupied: BTreeSet<String>,
    reached: FunctionSet,
    library_is_closed: bool,
}

impl Selection {
    fn build(program: &ResolvedProgram, request: &NativeStdlibCachePrepare<'_>) -> Self {
        let functions = program.declarations();
        let ids = functions
            .iter()
            .enumerate()
            .map(|(index, row)| (row.symbol(), FunctionId::from_index(index)))
            .collect::<molt_ir::deterministic_hash::HashMap<_, _>>();
        let roots = request
            .module_registry
            .as_ref()
            .map(|registry| registry.initializer_roots(|symbol| ids.get(symbol).copied()))
            .unwrap_or_default();
        let reached = molt_backend::passes::reachable_with_entries(
            request.environment,
            program.compiled_entries(),
            &roots,
            |id, visit| {
                program.callees(id).for_each(&mut *visit);
                for symbol in program
                    .link_facts(id)
                    .gpu_body_symbols(|name| ids.contains_key(name))
                {
                    if let Some(&target) = ids.get(symbol) {
                        visit(target);
                    }
                }
            },
        );
        let mut selection = Self {
            application: Vec::new(),
            library: Vec::new(),
            inputs: Vec::new(),
            occupied: BTreeSet::new(),
            reached,
            library_is_closed: true,
        };
        let owners = bind_stdlib_functions(
            functions.iter().map(FunctionDeclaration::module),
            request.entry_module,
            request.explicit_stdlib_modules,
        );
        let library_body =
            |id: FunctionId| !functions[id.index()].is_extern() && owners.contains(id);
        for id in selection.reached.iter() {
            let row = &functions[id.index()];
            selection.occupied.insert(row.symbol().to_owned());
            if !owners.contains(id) {
                selection.application.push(id);
            } else {
                selection.library.push(id);
                let links = program.link_facts(id);
                let symbolic_abi_dependencies: Vec<Box<str>> = links
                    .gpu_body_symbols(|name| ids.contains_key(name))
                    .chain(links.builtin_callable_symbols())
                    .filter_map(|symbol| {
                        let target = ids.get(symbol).copied()?;
                        if !selection.reached.contains(target) {
                            return None;
                        }
                        selection.library_is_closed &= library_body(target);
                        Some(symbol.into())
                    })
                    .collect();
                selection.inputs.push(StdlibSourceInput {
                    digest: program.digest(id),
                    sites: program
                        .bindings(id)
                        .map(|(operation, target, publication)| {
                            selection.library_is_closed &= library_body(target);
                            ResolvedSite {
                                operation,
                                provider: functions[target.index()].symbol().into(),
                                publication: publication.cloned(),
                            }
                        })
                        .collect(),
                    symbolic_abi_dependencies,
                });
            }
        }
        selection
    }

    fn callable_manifest(
        &self,
        environment: &BackendEnvironment,
        program: &ResolvedProgram,
    ) -> io::Result<molt_backend::passes::AppCallableManifest> {
        let defined = |name: &str| self.occupied.contains(name);
        let mut requirements = AppCallableRequirements::default();
        for id in self.reached.iter() {
            program
                .callable_facts(id)
                .contribute(&mut requirements, defined);
            for symbol in program.link_facts(id).gpu_body_symbols(defined) {
                if !defined(symbol) {
                    return Err(io::Error::other(format!(
                        "GPU body identity names an absent application function: {symbol}"
                    )));
                }
                requirements.compiled_body_symbols.insert(symbol.to_owned());
            }
        }
        Ok(molt_backend::passes::admit_app_callable_requirements(
            requirements,
            environment,
        ))
    }
}

/// A closed native stdlib owned by the same resident budget as its source
/// wires. The archive reader still verifies the active on-disk generation.
pub(crate) struct RetainedStdlibPartition {
    authority: [u8; 32],
    target: Option<Box<str>>,
    inputs: Vec<StdlibSourceInput>,
    split_names: Vec<SourceSplitNames>,
    declarations: BTreeMap<String, FunctionDeclaration>,
    linkage: NativeBackendModuleContext,
    release_observers: PartitionReleaseObservers,
    manifest: String,
    count: usize,
}

impl RetainedStdlibPartition {
    pub(crate) fn authority(&self) -> &[u8; 32] {
        &self.authority
    }

    fn capture(
        authority: [u8; 32],
        target: Option<&str>,
        partition: &PreparedStdlibPartition,
        inputs: Vec<StdlibSourceInput>,
        split_names: BTreeMap<String, SourceSplitNames>,
    ) -> Self {
        let declarations: BTreeMap<_, _> = partition
            .stdlib_funcs
            .iter()
            .map(|function| {
                (
                    function.name.clone(),
                    FunctionDeclaration::from_body(function),
                )
            })
            .collect();
        let names = declarations.keys().cloned().collect();
        Self {
            authority,
            target: target.map(Box::from),
            inputs,
            split_names: split_names
                .into_iter()
                .filter_map(|(name, witness)| declarations.contains_key(&name).then_some(witness))
                .collect(),
            declarations,
            linkage: partition.module_context.project_object_dependencies(&names),
            release_observers: partition.release_observers.clone(),
            manifest: partition.current_partition_manifest.clone(),
            count: partition.stdlib_funcs.len(),
        }
    }

    /// The producer's source cohort occurs in this lease's canonical order.
    /// This pins a candidate only. Current reachability, bindings and exact
    /// archive authority still decide whether its definitions can be used.
    pub(crate) fn covers_order(
        &self,
        mut order: impl Iterator<Item = FunctionDigest>,
        target: Option<&str>,
    ) -> bool {
        self.target.as_deref() == target
            && !self.inputs.is_empty()
            && self
                .inputs
                .iter()
                .all(|row| order.any(|digest| digest == row.digest))
    }

    fn matches(&self, selection: &Selection) -> bool {
        // The canonical splitter's chunk spelling is injective in original
        // symbol plus chunk index. Another source row's generated symbol
        // cannot compete with this row's probes. Explicit original rows can.
        selection.library_is_closed
            && self.inputs == selection.inputs
            && self
                .split_names
                .iter()
                .all(|witness| witness.matches(&selection.occupied))
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        use std::mem::size_of;
        let strings = |names: &Vec<String>| {
            names.capacity() * size_of::<String>()
                + names.iter().map(String::capacity).sum::<usize>()
        };
        size_of::<Self>()
            + self.target.as_ref().map_or(0, |target| target.len())
            + self.manifest.capacity()
            + self.linkage.retained_bytes()
            + self.inputs.capacity() * size_of::<StdlibSourceInput>()
            + self
                .inputs
                .iter()
                .map(|input| {
                    input.sites.capacity() * size_of::<ResolvedSite>()
                        + input
                            .sites
                            .iter()
                            .map(|site| {
                                site.provider.len()
                                    + site.publication.as_ref().map_or(0, |signature| {
                                        strings(&signature.positional)
                                            + strings(&signature.keyword_only)
                                            + strings(&signature.keyword_only_defaults)
                                    })
                            })
                            .sum::<usize>()
                        + input.symbolic_abi_dependencies.capacity() * size_of::<Box<str>>()
                        + input
                            .symbolic_abi_dependencies
                            .iter()
                            .map(|symbol| symbol.len())
                            .sum::<usize>()
                })
                .sum::<usize>()
            + self.split_names.capacity() * size_of::<SourceSplitNames>()
            + self
                .split_names
                .iter()
                .map(SourceSplitNames::retained_bytes)
                .sum::<usize>()
            + self
                .declarations
                .iter()
                .map(|(symbol, declaration)| {
                    size_of::<(String, FunctionDeclaration)>()
                        + 3 * size_of::<usize>()
                        + symbol.capacity()
                        + declaration.retained_bytes()
                })
                .sum::<usize>()
            + match &self.release_observers {
                PartitionReleaseObservers::Named { function, .. } => function.capacity(),
                PartitionReleaseObservers::Unobserved => 0,
            }
    }
}

pub(crate) enum RetainedStdlibSource {
    /// Link preparation pinned a candidate before body admission.
    Prepared(Option<StdlibPlanLease>),
    /// A direct compile selects the archive without a prepared generation.
    Direct(Option<StdlibPlanLease>),
}

pub(crate) fn prepare_addressed_native_application<'a>(
    mut program: ResolvedProgram,
    mut request: NativeStdlibCachePrepare<'a>,
    resident: &DaemonCache,
    retained_source: &mut RetainedStdlibSource,
) -> io::Result<(SimpleIR, NativeApplicationArtifactOptions<'a>)> {
    let started = Instant::now();
    request.module_registry = program.module_registry.take();
    request.code_slots = std::mem::take(&mut program.code_slots);
    super::validate_native_partition_request(&request)?;
    let Some(archive_path) = request
        .stdlib_archive_path
        .filter(|_| request.can_reuse_stdlib_cache())
    else {
        if let RetainedStdlibSource::Prepared(plan) = retained_source {
            *plan = None;
        }
        return materialize_and_prepare(program, request, None);
    };
    let selection = Selection::build(&program, &request);
    let archive = Path::new(archive_path);
    let mut authority = CompilationCacheKey::new(b"molt-retained-stdlib-facts-v1");
    authority.field(b"archive", archive_path.as_bytes());
    authority.field(
        b"cache-key",
        request.expected_cache_key.unwrap_or_default().as_bytes(),
    );
    authority.field(
        b"cache-manifest",
        request
            .expected_cache_manifest
            .unwrap_or_default()
            .as_bytes(),
    );
    authority.field(
        b"target",
        request.target_triple.unwrap_or_default().as_bytes(),
    );
    authority.field(
        b"codegen",
        request.environment.codegen_identity().as_bytes(),
    );
    authority.field(
        b"split-limit",
        &molt_backend::passes::max_function_ops(request.environment).to_be_bytes(),
    );
    authority.field(
        b"profile",
        &super::super::partition::stdlib_profile_identity(program.profile.as_ref())?,
    );
    let key = authority.finish_bytes();
    let retained = match retained_source {
        RetainedStdlibSource::Prepared(plan) => plan,
        RetainedStdlibSource::Direct(plan) => {
            *plan = resident.lease_stdlib(key);
            plan
        }
    };
    let disposition = match retained.as_ref() {
        None => "snapshot_absent",
        Some(lease) if *lease.plan().authority() != key => "archive_authority_changed",
        Some(_) if !selection.library_is_closed => "closure_changed",
        Some(lease) if lease.plan().matches(&selection) => {
            let retained = lease.plan();
            if let Some(object_cache) = NativeObjectCache::for_archive(
                request.environment,
                request.resources,
                archive,
                request.expected_cache_key,
                request.expected_cache_manifest,
                request.target_triple,
            )? && object_cache.executable_unchanged()?
                && admit_or_invalidate_shared_stdlib_cache(
                    archive,
                    request.expected_cache_key,
                    request.expected_cache_manifest,
                    &retained.manifest,
                    retained.count,
                    request.log_prefix,
                )?
            {
                let timing = timing_enabled(request.environment);
                let application = prepare_application(
                    program,
                    request,
                    selection,
                    retained,
                    object_cache,
                    resident,
                )?;
                if timing {
                    eprintln!(
                        "MOLT_BACKEND_TIMING: addressed stdlib admission retained elapsed_us={}",
                        started.elapsed().as_micros()
                    );
                }
                return Ok(application);
            }
            "archive_unavailable"
        }
        Some(_) => "source_dependencies_changed",
    };
    *retained = None;
    if timing_enabled(request.environment) {
        eprintln!(
            "MOLT_BACKEND_TIMING: addressed stdlib admission materialize reason={disposition}"
        );
    }

    if !selection.library_is_closed {
        return materialize_and_prepare(program, request, None);
    }
    let mut record = None;
    let app_keys = source_keys(
        &program,
        &selection.application,
        molt_backend::passes::max_function_ops(request.environment),
        &request,
    );
    let mut inputs = Some(selection.inputs);
    let target = request.target_triple;
    let mut observe = |partition: &PreparedStdlibPartition, names| {
        record = Some(RetainedStdlibPartition::capture(
            key,
            target,
            partition,
            inputs.take().expect("one stdlib preparation"),
            names,
        ));
    };
    let mut result = materialize_and_prepare(program, request, Some(&mut observe))?;
    if let Some(record) = record
        && let Some(cache) = result.1.object_cache.as_ref()
        && cache.executable_unchanged()?
    {
        *retained = resident.install_stdlib(Arc::new(record));
        publish_application_sources(&result.0, &mut result.1, app_keys, resident);
    }
    Ok(result)
}

fn timing_enabled(environment: &BackendEnvironment) -> bool {
    environment.enabled(BackendEnv::MOLT_BACKEND_TIMING)
}

fn materialize_and_prepare<'a>(
    program: ResolvedProgram,
    request: NativeStdlibCachePrepare<'a>,
    observe: Option<StdlibPartitionObserver<'_>>,
) -> io::Result<(SimpleIR, NativeApplicationArtifactOptions<'a>)> {
    let started = Instant::now();
    let timing = timing_enabled(request.environment);
    let mut resident_decodes = [0; 2];
    let owners = timing.then(|| {
        bind_stdlib_functions(
            program
                .declarations()
                .iter()
                .map(FunctionDeclaration::module),
            request.entry_module,
            request.explicit_stdlib_modules,
        )
    });
    let mut ir = program
        .into_document(|bodies| {
            request
                .resources
                .thread_pools
                .map(request.environment, bodies, ResolvedBody::materialize)
                .into_iter()
                .enumerate()
                .map(|(index, body)| {
                    body.map(|(function, origin)| {
                        if let Some(owners) = &owners
                            && origin == BodyOrigin::ResidentWire
                        {
                            let application = !owners.contains(FunctionId::from_index(index));
                            resident_decodes[usize::from(application)] += 1;
                        }
                        function
                    })
                })
                .collect()
        })
        .map_err(io::Error::other)?
        .ir;
    if timing {
        eprintln!(
            "MOLT_BACKEND_TIMING: addressed native materialized stdlib_resident_decoded={} app_resident_decoded={} decode_us={}",
            resident_decodes[0],
            resident_decodes[1],
            started.elapsed().as_micros(),
        );
    }
    let options = super::prepare_native_application_recording(&mut ir, request, observe)?;
    Ok((ir, options))
}

fn prepare_application<'a>(
    mut program: ResolvedProgram,
    mut request: NativeStdlibCachePrepare<'a>,
    selection: Selection,
    retained: &RetainedStdlibPartition,
    object_cache: NativeObjectCache,
    resident: &DaemonCache,
) -> io::Result<(SimpleIR, NativeApplicationArtifactOptions<'a>)> {
    struct ApplicationRow {
        declaration: FunctionIR,
        facts: NativeSourceFunction,
        retained: Option<(ResolvedBody, Arc<RetainedApplicationSource>)>,
    }

    let callable_manifest = selection.callable_manifest(request.environment, &program)?;
    let archive = Path::new(request.stdlib_archive_path.expect("admitted archive"));
    let limit = molt_backend::passes::max_function_ops(request.environment);
    let original_len = program.declarations().len();
    let mut occupied = selection.occupied;
    let mut keys = source_keys(&program, &selection.application, limit, &request);
    let mut snapshots = resident
        .application_sources(keys.values().map(|row| row.key))
        .collect::<BTreeMap<_, _>>();
    let mut originals = BTreeMap::new();
    let mut chunks = Vec::new();
    let mut resident_decodes = 0;
    let mut unopened = 0;
    let mut misses = Vec::new();
    for id in selection.application {
        let entry = program.compiled_entry(id);
        let body = program.take_body(id).map_err(io::Error::other)?;
        let header = &program.declarations()[id.index()];
        let hit = keys.get(header.symbol()).and_then(|candidate| {
            snapshots
                .remove(&candidate.key)
                .filter(|snapshot| candidate.admits(&snapshot.prepared.facts))
        });
        if let Some(snapshot) = hit {
            keys.remove(header.symbol());
            let declaration = header.header();
            unopened += 1;
            originals.insert(
                id,
                ApplicationRow {
                    declaration,
                    facts: snapshot.prepared.facts.clone().with_compiled_entry(entry),
                    retained: Some((body, snapshot)),
                },
            );
        } else {
            misses.push((id, entry, body));
        }
    }
    let opened = misses.len();
    let app_bodies =
        request
            .resources
            .thread_pools
            .map(request.environment, misses, |(id, entry, body)| {
                body.materialize()
                    .map(|(function, origin)| (id, entry, function, origin))
            });
    for body in app_bodies {
        let (id, entry, body, origin) = body.map_err(io::Error::other)?;
        resident_decodes += usize::from(origin == BodyOrigin::ResidentWire);
        let split = molt_backend::passes::prepare_source_split(
            body,
            entry,
            limit,
            &mut occupied,
            original_len + chunks.len(),
        );
        let mut facts = NativeSourceFunction::default().with_compiled_entry(entry);
        facts.record_split(split.outcome, limit);
        originals.insert(
            id,
            ApplicationRow {
                declaration: split.body,
                facts,
                retained: None,
            },
        );
        for chunk in split.chunks {
            chunks.push((
                FunctionId::from_index(original_len + chunks.len()),
                ApplicationRow {
                    declaration: chunk,
                    facts: NativeSourceFunction::default(),
                    retained: None,
                },
            ));
        }
    }
    let application_rows: Vec<_> = originals.into_iter().chain(chunks).collect();
    let bodies = application_rows.len();
    // Extern rows that declare a body of the retained stdlib document.
    let mut covered = FunctionSet::with_capacity(bodies);
    let mut extern_rows = 0;
    let (rows, externs) = project_document_rows(
        application_rows,
        |id| {
            let declaration = &program.declarations()[id.index()];
            let stdlib = retained.declarations.get(declaration.symbol());
            if stdlib.is_some_and(|stdlib| !stdlib.is_extern()) {
                covered.insert(FunctionId::from_index(bodies + extern_rows));
            }
            extern_rows += 1;
            stdlib
                .unwrap_or(declaration)
                .external_provider()
                .expect("admitted provider declaration")
        },
        |row, remap| {
            if let Some((body, _)) = &mut row.retained {
                body.remap_callees(remap);
            } else {
                for op in &mut row.declaration.ops {
                    op.callee = op.callee.map(&mut *remap);
                }
            }
        },
    );
    let mut body_facts = Vec::with_capacity(rows.len() + externs.len());
    let mut retained_rows = BTreeMap::new();
    let functions = rows
        .into_iter()
        .enumerate()
        .map(|(index, row)| {
            let mut facts = row.facts;
            if let Some((body, snapshot)) = row.retained {
                facts = facts.with_addressed_body(body);
                retained_rows.insert(FunctionId::from_index(index), snapshot);
            }
            body_facts.push(facts);
            row.declaration
        })
        .chain(externs)
        .collect::<Vec<_>>();
    let table = FunctionTable::of(&functions);
    let fresh_ids = table
        .ids()
        .filter(|id| table.defines(*id) && !retained_rows.contains_key(id))
        .collect::<Vec<_>>();
    let fresh_definitions = fresh_ids
        .iter()
        .map(|id| &functions[id.index()])
        .collect::<Vec<_>>();
    let definition_count = fresh_ids.len() + retained_rows.len();
    let (link, carriers_reused) = NativeBackendModuleContext::prepare_linkage_sources(
        request.environment,
        &request.resources.thread_pools,
        &fresh_definitions,
        &table,
        CompilationCache::open_backend_namespace(request.environment, &request.resources.product)
            .as_mut(),
    );
    for (id, source) in fresh_ids.iter().zip(&link) {
        body_facts[id.index()].contract = source.facts.contract;
    }
    body_facts.resize(functions.len(), NativeSourceFunction::default());
    let mut linkage_dependencies = NativeBatchObjectJob::dependency_names(
        &functions,
        Some(&callable_manifest),
        request.module_registry.as_ref(),
    );
    for row in retained_rows.values() {
        let callables = row
            .prepared
            .facts
            .callables
            .as_ref()
            .expect("retained application callable facts");
        linkage_dependencies.extend(callables.escaped_callable_targets.iter().cloned());
    }
    let context = NativeBackendModuleContext::from_prepared_sources(
        fresh_ids
            .iter()
            .zip(&link)
            .map(|(&id, row)| (table.symbol(id), row))
            .chain(
                retained_rows
                    .iter()
                    .map(|(&id, row)| (table.symbol(id), &row.prepared)),
            ),
    )
    .join(
        retained
            .linkage
            .project_object_dependencies(&linkage_dependencies),
    );
    context
        .validate_function_linkage_abis(&functions)
        .map_err(io::Error::other)?;
    if let Some(registry) = request.module_registry.as_mut() {
        registry.partition_release_scan = Some(molt_ir::PartitionReleaseScan::new(
            retained.release_observers.clone(),
            covered,
            &functions,
        ));
    }
    eprintln!(
        "{}: incremental -- compiling {} user functions ({} stdlib extern from {})",
        request.log_prefix,
        definition_count,
        functions.len() - definition_count,
        archive.display()
    );
    if timing_enabled(request.environment) {
        let (unopened_library, unopened_ops) = selection
            .library
            .iter()
            .filter(|&&id| program.body_origin(id) == Some(BodyOrigin::ResidentWire))
            .fold((0, 0), |(rows, ops), &id| {
                (rows + 1, ops + program.operation_count(id))
            });
        eprintln!(
            "MOLT_BACKEND_TIMING: addressed native bodies stdlib_rows={} stdlib_resident_unopened={} stdlib_resident_unopened_ops={unopened_ops} app_resident_decoded={} app_source_opened={opened} app_source_admitted={unopened} app_linkage_reused={}",
            selection.library.len(),
            unopened_library,
            resident_decodes,
            carriers_reused + unopened
        );
    }
    let ir = SimpleIR {
        functions,
        profile: program.profile,
    };
    let mut options = NativeApplicationArtifactOptions {
        environment: request.environment,
        resources: request.resources,
        terminal_batch_cache: None,
        object_cache: Some(object_cache),
        native_output_kind: request.native_output_kind,
        target_triple: request.target_triple,
        stdlib_split_enabled: true,
        app_callable_manifest: Some(callable_manifest),
        log_prefix: request.log_prefix,
        module_registry: request.module_registry,
        code_slots: request.code_slots,
        module_context: Some(context),
        source_facts: Some(body_facts),
        final_program: Default::default(),
    };
    publish_application_sources(&ir, &mut options, keys, resident);
    Ok((ir, options))
}
