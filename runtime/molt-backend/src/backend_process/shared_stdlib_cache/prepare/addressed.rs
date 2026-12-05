//! Native archive preparation from an admitted symbolic program.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use molt_backend::passes::{AppCallableRequirements, SourceSplitNames};
use molt_backend::tir::cache::CompilationCache;
use molt_backend::tir::pipeline_cache::request_parallel_map;
use molt_backend::{FunctionIR, NativeBackendModuleContext, NativeSourceFunction, SimpleIR};
use molt_ir::addressed_program::{
    BodyOrigin, FunctionDeclaration, FunctionDigest, ResolvedBody, ResolvedProgram,
};
use molt_ir::backend_environment::{self as backend_env, BackendEnv};
use molt_ir::call_binding::PythonSignature;
use molt_ir::content_digest::CompilationCacheKey;
use molt_ir::function_table::project_document;
use molt_ir::stdlib_modules::is_user_owned_module;
use molt_ir::{FunctionId, FunctionSet, FunctionTable, PartitionReleaseObservers};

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
            .map(|registry| registry.relocation_roots().map(str::to_owned).collect())
            .unwrap_or_default();
        let reached = molt_backend::passes::reachable_with_symbols(
            functions.iter().map(FunctionDeclaration::symbol),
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
        let library_body = |id: FunctionId| {
            let row = &functions[id.index()];
            !row.is_extern()
                && !is_user_owned_module(
                    row.module(),
                    request.entry_module,
                    request.explicit_stdlib_modules,
                )
        };
        for id in selection.reached.iter() {
            let row = &functions[id.index()];
            selection.occupied.insert(row.symbol().to_owned());
            if is_user_owned_module(
                row.module(),
                request.entry_module,
                request.explicit_stdlib_modules,
            ) {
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
        backend_env::current_codegen_environment()?.as_bytes(),
    );
    authority.field(
        b"split-limit",
        &molt_backend::passes::max_function_ops().to_be_bytes(),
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
                let application =
                    prepare_application(program, request, selection, retained, object_cache)?;
                if timing_enabled() {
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
    if timing_enabled() {
        eprintln!(
            "MOLT_BACKEND_TIMING: addressed stdlib admission materialize reason={disposition}"
        );
    }

    if !selection.library_is_closed {
        return materialize_and_prepare(program, request, None);
    }
    let mut record = None;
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
    let result = materialize_and_prepare(program, request, Some(&mut observe))?;
    if let Some(record) = record
        && let Some(cache) = result.1.object_cache.as_ref()
        && cache.executable_unchanged()?
    {
        *retained = resident.install_stdlib(Arc::new(record));
    }
    Ok(result)
}

fn timing_enabled() -> bool {
    backend_env::var(BackendEnv::MOLT_BACKEND_TIMING).as_deref() == Ok("1")
}

fn materialize_and_prepare<'a>(
    program: ResolvedProgram,
    request: NativeStdlibCachePrepare<'a>,
    observe: Option<StdlibPartitionObserver<'_>>,
) -> io::Result<(SimpleIR, NativeApplicationArtifactOptions<'a>)> {
    let started = Instant::now();
    let timing = timing_enabled();
    let mut resident_decodes = [0; 2];
    let mut ir = program
        .into_document(|bodies| {
            request_parallel_map(bodies, ResolvedBody::materialize)
                .into_iter()
                .map(|body| {
                    body.map(|(function, origin)| {
                        if timing && origin == BodyOrigin::ResidentWire {
                            let application = is_user_owned_module(
                                function.module.as_deref(),
                                request.entry_module,
                                request.explicit_stdlib_modules,
                            );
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
) -> io::Result<(SimpleIR, NativeApplicationArtifactOptions<'a>)> {
    let callable_manifest = selection.callable_manifest(&program)?;
    let archive = Path::new(request.stdlib_archive_path.expect("admitted archive"));
    let limit = molt_backend::passes::max_function_ops();
    let original_len = program.declarations().len();
    let mut occupied = selection.occupied;
    let mut originals = Vec::<(FunctionId, FunctionIR)>::new();
    let mut chunks = Vec::new();
    let mut body_facts = Vec::new();
    let mut resident_decodes = 0;
    let app_bodies = selection
        .application
        .into_iter()
        .map(|id| program.take_body(id).map(|body| (id, body)))
        .collect::<Result<Vec<_>, _>>()
        .map_err(io::Error::other)?;
    let app_bodies = request_parallel_map(app_bodies, |(id, body)| {
        body.materialize()
            .map(|(function, origin)| (id, function, origin))
    });
    for body in app_bodies {
        let (id, body, origin) = body.map_err(io::Error::other)?;
        resident_decodes += usize::from(origin == BodyOrigin::ResidentWire);
        let split = molt_backend::passes::prepare_source_split(
            body,
            limit,
            &mut occupied,
            original_len + chunks.len(),
        );
        let mut facts = NativeSourceFunction::default();
        facts.record_split(split.outcome, limit);
        body_facts.push(facts);
        originals.push((id, split.body));
        for chunk in split.chunks {
            chunks.push((FunctionId::from_index(original_len + chunks.len()), chunk));
        }
    }
    body_facts.resize(
        originals.len() + chunks.len(),
        NativeSourceFunction::default(),
    );
    originals.extend(chunks);
    let functions = project_document(originals, |id| {
        let declaration = &program.declarations()[id.index()];
        retained
            .declarations
            .get(declaration.symbol())
            .unwrap_or(declaration)
            .external_provider()
            .expect("admitted provider declaration")
    });
    let table = FunctionTable::of(&functions);
    let definitions: Vec<_> = functions.iter().filter(|row| !row.is_extern).collect();
    let (link, carriers_reused) = NativeBackendModuleContext::prepare_linkage_sources(
        &definitions,
        &table,
        CompilationCache::open_backend_namespace().as_mut(),
    );
    for (facts, source) in body_facts
        .iter_mut()
        .zip(&functions)
        .filter_map(|(facts, function)| (!function.is_extern).then_some(facts))
        .zip(&link)
    {
        facts.contract = source.facts.contract;
    }
    body_facts.resize(functions.len(), NativeSourceFunction::default());
    let linkage_dependencies = NativeBatchObjectJob::dependency_names(
        &functions,
        Some(&callable_manifest),
        request.module_registry.as_ref(),
    );
    let context = NativeBackendModuleContext::from_prepared_sources(
        definitions
            .iter()
            .zip(&link)
            .map(|(function, row)| (function.name.as_str(), row)),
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
        registry.partition_release_observers = Some(retained.release_observers.clone());
    }
    eprintln!(
        "{}: incremental -- compiling {} user functions ({} stdlib extern from {})",
        request.log_prefix,
        definitions.len(),
        functions.len() - definitions.len(),
        archive.display()
    );
    if timing_enabled() {
        let (unopened_library, unopened_ops) = selection
            .library
            .iter()
            .filter(|&&id| program.body_origin(id) == Some(BodyOrigin::ResidentWire))
            .fold((0, 0), |(rows, ops), &id| {
                (rows + 1, ops + program.operation_count(id))
            });
        eprintln!(
            "MOLT_BACKEND_TIMING: addressed native bodies stdlib_rows={} stdlib_resident_unopened={} stdlib_resident_unopened_ops={unopened_ops} app_resident_decoded={} app_linkage_reused={}",
            selection.library.len(),
            unopened_library,
            resident_decodes,
            carriers_reused
        );
    }
    let ir = SimpleIR {
        functions,
        profile: program.profile,
    };
    let options = NativeApplicationArtifactOptions {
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
    };
    Ok((ir, options))
}
