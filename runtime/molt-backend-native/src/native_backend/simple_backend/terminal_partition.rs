//! Target-bound terminal function rows for independently emitted application objects.
use super::backend_selection::NativeCodegenBackend;
use super::compile_driver::{NativeCodegenProgram, backend_timing_enabled};
use super::module_metadata::NativeFinalBody;
use super::*;
use crate::tir::drop_phase::{
    ArchiveTerminalBody, TerminalFunctionDependencies, TerminalWireOrigin, terminal_wire_digest,
};
use molt_ir::FunctionId;
use molt_ir::content_digest::{CompilationCacheKey, bytes_to_lower_hex};
use molt_ir::linkage_abi::{NativeFunctionLinkageAbi, ReturnAvailability};
use molt_ir::runtime_callable_abi_generated::CompiledExecutionEntry;

/// The same commitment names the provider's hidden definition and every import.
/// Its fields are in the independently content-addressed object inputs.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckedProvider {
    origin: String,
    body: [u8; 32],
    entry: [u8; 32],
}

impl CheckedProvider {
    fn body_digest(wire: &[u8]) -> [u8; 32] {
        let mut key = CompilationCacheKey::new(b"native-checked-body-v1");
        key.field(b"tir", wire);
        key.finish_bytes()
    }

    fn entry_digest(
        target: &[u8],
        origin: &str,
        clone: &str,
        body: &[u8; 32],
        abi: &NativeFunctionLinkageAbi,
    ) -> [u8; 32] {
        let mut key = CompilationCacheKey::new(b"native-private-checked-provider-v1");
        key.field(b"target", target);
        key.field(b"origin", origin.as_bytes());
        key.field(b"clone", clone.as_bytes());
        key.field(b"body", body);
        key.field(
            b"abi",
            &serde_json::to_vec(abi).expect("serializable linkage"),
        );
        key.finish_bytes()
    }

    fn symbol(&self) -> String {
        format!("__molt_checked_{}", bytes_to_lower_hex(&self.entry))
    }
}

pub struct TerminalObjectRow {
    id: FunctionId,
    entry: Option<CompiledExecutionEntry>,
    pub declaration: FunctionIR,
    pub operations: usize,
}

impl TerminalObjectRow {
    pub fn entry(&self) -> Option<CompiledExecutionEntry> {
        self.entry
    }
}

struct TerminalBody {
    references: BTreeSet<FunctionId>,
    literal_cell_providers: Vec<FunctionId>,
    wire: TerminalWire,
}

enum TerminalWire {
    Encoded(Vec<u8>),
    Cached(ArchiveTerminalBody),
}

impl TerminalWire {
    fn digest(&self) -> [u8; 32] {
        match self {
            Self::Encoded(wire) => terminal_wire_digest(wire),
            Self::Cached(body) => body.wire_digest(),
        }
    }
}

impl AsRef<[u8]> for TerminalWire {
    fn as_ref(&self) -> &[u8] {
        match self {
            Self::Encoded(bytes) => bytes,
            Self::Cached(leaf) => leaf.wire(),
        }
    }
}

impl serde::Serialize for TerminalWire {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(self.as_ref())
    }
}

impl<'de> serde::Deserialize<'de> for TerminalWire {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        serde_bytes::ByteBuf::deserialize(deserializer).map(|bytes| Self::Encoded(bytes.into_vec()))
    }
}

pub struct NativeTerminalArchive {
    target: Vec<u8>,
    externs: Vec<FunctionIR>,
    checked: BTreeMap<FunctionId, CheckedProvider>,
    bodies: Vec<Option<TerminalBody>>,
    pub definitions: Vec<TerminalObjectRow>,
    pub linkage: NativeBackendModuleContext,
    pub callables: crate::passes::AppCallableManifest,
    /// The terminal TIR the archive's objects are emitted from.
    pub late_tir: crate::tir::pipeline_cache::LateTirFacts,
}

/// Local headers and bodies precede the imported headers. The wire's typed
/// callee relocations bind against this object's declaration table on decode.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeTerminalObject {
    target: Vec<u8>,
    pub declarations: Vec<FunctionIR>,
    #[serde(skip)]
    local_entries: Vec<CompiledExecutionEntry>,
    checked: Vec<(FunctionId, CheckedProvider)>,
    bodies: Vec<Option<TerminalWire>>,
}

impl NativeTerminalObject {
    /// Typed definitions carried from the archive until the job is encoded.
    pub fn defines_entry(&self, entry: CompiledExecutionEntry) -> bool {
        self.local_entries.contains(&entry)
    }
}

impl NativeTerminalArchive {
    /// A literal-readiness guard observes writable storage private to the
    /// provider's object. Build just those dependency components before the
    /// ordinary source and size partitioner processes independent definitions.
    pub fn take_literal_cell_partitions(&mut self) -> Vec<Vec<TerminalObjectRow>> {
        let mut edges = vec![Vec::new(); self.bodies.len()];
        for row in &self.definitions {
            let body = self.bodies[row.id.index()]
                .as_ref()
                .expect("unassigned terminal body");
            for &provider in &body.literal_cell_providers {
                if provider != row.id {
                    edges[row.id.index()].push(provider);
                    edges[provider.index()].push(row.id);
                }
            }
        }
        let mut owners = vec![None; edges.len()];
        let mut partitions = Vec::new();
        let mut pending = Vec::new();
        for row in &self.definitions {
            let id = row.id.index();
            if edges[id].is_empty() || owners[id].is_some() {
                continue;
            }
            let partition = partitions.len();
            partitions.push(Vec::new());
            owners[id] = Some(partition);
            pending.push(row.id);
            while let Some(member) = pending.pop() {
                for &neighbor in &edges[member.index()] {
                    if owners[neighbor.index()].is_none() {
                        owners[neighbor.index()] = Some(partition);
                        pending.push(neighbor);
                    }
                }
            }
        }
        self.definitions = std::mem::take(&mut self.definitions)
            .into_iter()
            .filter_map(|row| match owners[row.id.index()] {
                Some(partition) => {
                    partitions[partition].push(row);
                    None
                }
                None => Some(row),
            })
            .collect();
        partitions
    }

    fn imports(&self, definitions: &[TerminalObjectRow]) -> Result<BTreeSet<FunctionId>, String> {
        let locals: BTreeSet<_> = definitions.iter().map(|row| row.id).collect();
        if locals.len() != definitions.len() {
            return Err("duplicate terminal object definition".into());
        }
        let mut imports = BTreeSet::new();
        for id in &locals {
            let body = self
                .bodies
                .get(id.index())
                .and_then(Option::as_ref)
                .ok_or("terminal definition is absent or already assigned to an object")?;
            if let Some(provider) = body
                .literal_cell_providers
                .iter()
                .find(|provider| !locals.contains(provider))
            {
                return Err(format!(
                    "terminal body `{}` must share literal storage with `{}`",
                    self.externs[id.index()].name,
                    self.externs[provider.index()].name,
                ));
            }
            imports.extend(body.references.difference(&locals).copied());
        }
        Ok(imports)
    }

    /// The ordinary worker's exact bodies, checked entries and projected
    /// linkage before creating its job. The metadata-owner job has more inputs.
    pub fn ordinary_batch_input<'a>(
        &'a self,
        definitions: &[TerminalObjectRow],
    ) -> Result<impl serde::Serialize + 'a, String> {
        let mut names = BTreeSet::new();
        let imports = self.imports(definitions)?;
        let definitions = definitions
            .iter()
            .map(|row| {
                // The definitions slice commits to definition role. Project
                // clears the extern bit for these same headers.
                let declaration = &self.externs[row.id.index()];
                names.insert(declaration.name.clone());
                let body = self.bodies[row.id.index()]
                    .as_ref()
                    .expect("validated terminal body");
                (declaration, body.wire.digest(), self.checked.get(&row.id))
            })
            .collect::<Vec<_>>();
        let imports = imports
            .into_iter()
            .map(|id| {
                let declaration = &self.externs[id.index()];
                self.validate_import(id)?;
                names.insert(declaration.name.clone());
                Ok((declaration, self.checked.get(&id)))
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok((
            &self.target,
            definitions,
            imports,
            self.linkage.project_object_dependencies(&names),
        ))
    }

    /// The verified object mapping now owns these wires' results.
    pub fn discard_retained_batch(&mut self, definitions: &[TerminalObjectRow]) {
        for row in definitions {
            self.bodies[row.id.index()]
                .take()
                .expect("admitted batch owns its terminal body");
        }
    }

    fn validate_import(&self, id: FunctionId) -> Result<(), String> {
        let header = &self.externs[id.index()];
        let abi = self
            .linkage
            .function_linkage_abi(&header.name)
            .ok_or_else(|| format!("terminal import `{}` has no provider ABI", header.name))?;
        if abi.checked_raw_return() && !self.checked.contains_key(&id) {
            return Err(format!(
                "terminal import `{}` requires a program-private checked provider",
                header.name
            ));
        }
        Ok(())
    }

    pub fn project(
        &mut self,
        definitions: Vec<TerminalObjectRow>,
    ) -> Result<NativeTerminalObject, String> {
        let imports = self.imports(&definitions)?;
        let local_entries = definitions
            .iter()
            .filter_map(TerminalObjectRow::entry)
            .collect();
        let mut declarations = Vec::with_capacity(definitions.len() + imports.len());
        let mut bodies = Vec::with_capacity(definitions.len() + imports.len());
        let mut checked = Vec::new();
        for row in &definitions {
            let mut header = self.externs[row.id.index()].clone();
            header.is_extern = false;
            if let Some(provider) = self.checked.get(&row.id) {
                checked.push((FunctionId::from_index(declarations.len()), provider.clone()));
            }
            declarations.push(header);
        }
        for id in imports {
            let header = &self.externs[id.index()];
            self.validate_import(id)?;
            if let Some(provider) = self.checked.get(&id) {
                checked.push((FunctionId::from_index(declarations.len()), provider.clone()));
            }
            declarations.push(header.clone());
        }
        // Do not consume any provider until every declared dependency validates.
        for row in definitions {
            let body = self.bodies[row.id.index()]
                .take()
                .expect("validated terminal body");
            bodies.push(Some(body.wire));
        }
        bodies.resize_with(declarations.len(), || None);
        Ok(NativeTerminalObject {
            target: self.target.clone(),
            checked,
            declarations,
            local_entries,
            bodies,
        })
    }
}

impl SimpleBackend {
    fn terminal_object_target(&self) -> Vec<u8> {
        serde_json::to_vec(&self.codegen_identity()).expect("serializable target identity")
    }

    /// Prepare the application document after source admission and any
    /// stdlib projection. Cell publications remain those of its full program.
    pub fn prepare_terminal_archive(
        &mut self,
        mut ir: SimpleIR,
        linkage: NativeBackendModuleContext,
        source_facts: Option<Vec<NativeSourceFunction>>,
    ) -> Result<NativeTerminalArchive, String> {
        self.admit_program(&ir).map_err(|error| error.to_string())?;
        self.program_scope = NativeProgramScope::ApplicationArchive;
        self.skip_shared_stdlib_partition = true;
        self.set_module_context(linkage);
        let backend = self.selected_object_backend();
        let program = self
            .prepare_native_codegen(
                &mut ir,
                source_facts,
                backend,
                true,
                backend_timing_enabled(&self.environment),
                &std::time::Instant::now(),
            )
            .map_err(|error| error.to_string())?;
        let mut linkage = self
            .module_context
            .take()
            .expect("archive provider context");
        let functions = program.final_functions;
        let table = molt_ir::FunctionTable::of(&functions.ir().functions);
        let mut externs = Vec::with_capacity(table.len());
        let mut origins = BTreeMap::new();
        let target = self.terminal_object_target();
        for id in table.ids() {
            let declaration = &functions.ir().functions[id.index()];
            externs.push(declaration.extern_declaration()?);
            if let Some(origin) = functions.private_origin(id) {
                if linkage.function_linkage_abi(&declaration.name).is_some()
                    || program
                        .app_callable_manifest
                        .compiled_bodies
                        .contains(&declaration.name)
                {
                    return Err(format!(
                        "checked clone conflicts with published entry {}",
                        declaration.name
                    ));
                }
                origins.insert(id, origin.to_owned());
            }
            if linkage.function_linkage_abi(&declaration.name).is_none() {
                let abi = functions.linkage(id, None);
                linkage
                    .function_linkage_abis
                    .insert(declaration.name.clone(), abi.clone());
            }
        }
        if backend_timing_enabled(&self.environment) {
            let mut restored = 0;
            let mut published = 0;
            for origin in functions.archive_body_origins() {
                match origin {
                    TerminalWireOrigin::Restored => restored += 1,
                    TerminalWireOrigin::Published => published += 1,
                }
            }
            eprintln!(
                "MOLT_BACKEND_TIMING: archive parent analyzed carriers for {} of {} defined bodies; {restored} terminal wires restored without parent decoding, {published} forwarded from publication",
                functions.analyzed_carrier_count(),
                functions.bodies().count() + restored + published,
            );
        }
        let mut definitions = Vec::new();
        let mut checked = BTreeMap::new();
        let mut bodies: Vec<_> = (0..table.len()).map(|_| None).collect();
        let timing = backend_timing_enabled(&self.environment);
        let mut retained_referenced = 0usize;
        let mut retained_referenced_bytes = 0usize;
        for (id, entry, body) in functions.into_archive_functions() {
            let (wire, operations, dependencies) = match body {
                NativeFinalBody::Materialized(body) => {
                    let bytes = molt_ir::tir::serialize::serialize_tir_function(&body.tir, &table)
                        .map_err(|error| {
                            format!("TIR function artifact serialization failed: {error}")
                        })?;
                    (
                        TerminalWire::Encoded(bytes),
                        body.tir.operation_count(),
                        TerminalFunctionDependencies::of_body(&body.tir),
                    )
                }
                NativeFinalBody::CachedBody(mut body) => {
                    assert!(
                        !origins.contains_key(&id),
                        "private providers require terminal carriers"
                    );
                    let operations = body.operations();
                    let dependencies = body.take_dependencies();
                    if timing && !dependencies.references.is_empty() {
                        retained_referenced += 1;
                        retained_referenced_bytes += body.wire().len();
                    }
                    (TerminalWire::Cached(body), operations, dependencies)
                }
            };
            if let Some(origin) = origins.remove(&id) {
                let clone = table.symbol(id);
                let abi = linkage
                    .function_linkage_abi(clone)
                    .expect("private clone linkage");
                let body_digest = CheckedProvider::body_digest(wire.as_ref());
                let entry =
                    CheckedProvider::entry_digest(&target, &origin, clone, &body_digest, abi);
                let provider = CheckedProvider {
                    origin,
                    body: body_digest,
                    entry,
                };
                if linkage.function_linkage_abi(&provider.symbol()).is_some() {
                    return Err("private physical symbol conflicts with a source provider".into());
                }
                checked.insert(id, provider);
            }
            let mut declaration = externs[id.index()].clone();
            declaration.is_extern = false;
            bodies[id.index()] = Some(TerminalBody {
                references: dependencies.references,
                literal_cell_providers: dependencies
                    .literal_cells
                    .into_iter()
                    .filter(|&id| table.defines(id))
                    .collect(),
                wire,
            });
            definitions.push(TerminalObjectRow {
                id,
                entry,
                declaration,
                operations,
            });
        }
        if timing {
            eprintln!(
                "MOLT_BACKEND_TIMING: archive parent retained reference-bearing terminal wires bodies={retained_referenced} bytes={retained_referenced_bytes}"
            );
        }
        Ok(NativeTerminalArchive {
            target,
            checked,
            externs,
            bodies,
            definitions,
            linkage,
            callables: program.app_callable_manifest,
            late_tir: program
                .late_tir
                .expect("a prepared program reports its late TIR"),
        })
    }

    pub fn compile_terminal_object(
        mut self,
        object: NativeTerminalObject,
    ) -> Result<CompileOutput, String> {
        if self.terminal_object_target() != object.target {
            return Err("terminal object target differs from the compiling worker".into());
        }
        let backend: NativeCodegenBackend = self.selected_object_backend();
        let context = self
            .module_context
            .as_mut()
            .ok_or("terminal object has no provider linkage")?;
        let mut bindings = BTreeMap::new();
        let mut claims = BTreeSet::new();
        for (id, provider) in object.checked {
            let header = object
                .declarations
                .get(id.index())
                .ok_or("private provider row is absent")?;
            let abi = context
                .function_linkage_abi(&header.name)
                .ok_or("missing private provider ABI")?;
            let wire = object
                .bodies
                .get(id.index())
                .ok_or("private provider body row is absent")?;
            if abi.return_availability != ReturnAvailability::SuccessOnly
                || provider.origin == header.name
                || self
                    .app_callable_manifest
                    .as_ref()
                    .is_some_and(|manifest| manifest.compiled_bodies.contains(&header.name))
                || wire.as_ref().is_some_and(|wire| {
                    CheckedProvider::body_digest(wire.as_ref()) != provider.body
                })
                || CheckedProvider::entry_digest(
                    &object.target,
                    &provider.origin,
                    &header.name,
                    &provider.body,
                    abi,
                ) != provider.entry
            {
                return Err(format!(
                    "invalid private provider commitment for {}",
                    header.name
                ));
            }
            let symbol = provider.symbol();
            if context.function_linkage_abi(&symbol).is_some()
                || !claims.insert(header.name.clone())
            {
                return Err("private provider collides with another declaration".into());
            }
            bindings.insert(id, (symbol, abi.clone()));
        }
        if context
            .function_linkage_abis
            .iter()
            .any(|(name, abi)| abi.checked_raw_return() && !claims.contains(name))
        {
            return Err("terminal object has an uncertified checked entry".into());
        }
        let mut final_functions = NativeFinalFunctions::from_terminal_wire(
            &self.environment,
            SimpleIR {
                functions: object.declarations,
                profile: None,
            },
            object.bodies,
        )?;
        final_functions.bind_checked_providers(&bindings)?;
        for (_, (symbol, mut abi)) in bindings {
            abi.return_availability = ReturnAvailability::CertifiedProgramEntry;
            context.function_linkage_abis.insert(symbol, abi);
        }
        for name in claims {
            context.function_linkage_abis.remove(&name);
        }
        context.validate_function_linkage_abis(&final_functions.ir().functions)?;
        final_functions.validate_extern_calls()?;
        if let Some(bindings) = &self.code_slots {
            bindings
                .validate_functions(&final_functions.ir().functions)
                .map_err(|error| error.to_string())?;
        }
        if self.emit_app_callable_resolver || self.module_registry.is_some() {
            molt_ir::ir::validate_module_slots(
                self.module_registry.as_ref(),
                &final_functions.ir().functions,
            )
            .map_err(|error| error.to_string())?;
        }
        let program = NativeCodegenProgram {
            emit_resolver_here: self.emit_app_callable_resolver,
            app_callable_manifest: self.app_callable_manifest.take().unwrap_or_default(),
            final_functions,
            late_tir: None,
            phases: None,
        };
        let timing = backend_timing_enabled(&self.environment);
        self.emit_prepared_object(program, backend, timing, std::time::Instant::now())
            .map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_leaf_edit_reuses_only_unchanged_worker_wire_and_matches_fresh() {
        let root =
            std::env::temp_dir().join(format!("molt-terminal-leaf-plan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let fixture = |value: i64| -> SimpleIR {
            serde_json::from_value(serde_json::json!({"functions": [
                {"name": "edited", "params": [], "return_abi": "value", "ops": [
                    {"kind": "const", "out": "value", "value": value},
                    {"kind": "ret", "args": ["value"]},
                ]},
                {"name": "preserved", "params": [], "return_abi": "value", "ops": [
                    {"kind": "const", "out": "value", "value": 17},
                    {"kind": "ret", "args": ["value"]},
                ]},
            ]}))
            .unwrap()
        };
        let prepare = |value, directory: &std::path::Path, frozen_linkage: bool| {
            let mut ir = fixture(value);
            let linkage = if frozen_linkage {
                SimpleBackend::prepare_module_context(
                    &Default::default(),
                    &Default::default(),
                    &Default::default(),
                    &mut ir.functions,
                )
            } else {
                NativeBackendModuleContext::default()
            };
            let mut backend = SimpleBackend::new(None, Default::default());
            backend.tir_cache =
                crate::tir::pipeline_cache::TirCacheLocation::Directory(directory.to_path_buf());
            let mut archive = backend.prepare_terminal_archive(ir, linkage, None).unwrap();
            let retained = archive
                .bodies
                .iter()
                .enumerate()
                .filter_map(|(index, body)| match &body.as_ref()?.wire {
                    TerminalWire::Cached(leaf) => {
                        Some((archive.externs[index].name.clone(), leaf.origin()))
                    }
                    TerminalWire::Encoded(_) => None,
                })
                .collect::<Vec<_>>();
            let definitions = std::mem::take(&mut archive.definitions);
            let source_wires: Vec<_> = definitions
                .iter()
                .map(|row| {
                    archive.bodies[row.id.index()]
                        .as_ref()
                        .unwrap()
                        .wire
                        .as_ref()
                        .as_ptr()
                })
                .collect();
            let object = archive.project(definitions).unwrap();
            for (body, source) in object.bodies.iter().zip(source_wires) {
                assert_eq!(body.as_ref().unwrap().as_ref().as_ptr(), source);
            }
            let encoded = rmp_serde::to_vec_named(&object).unwrap();
            let worker_object: NativeTerminalObject = rmp_serde::from_slice(&encoded).unwrap();
            assert_eq!(rmp_serde::to_vec_named(&worker_object).unwrap(), encoded);
            (retained, encoded)
        };
        use TerminalWireOrigin::{Published, Restored};
        let (retained, cold) = prepare(3, &root, true);
        let both_published = [
            ("edited".to_owned(), Published),
            ("preserved".to_owned(), Published),
        ];
        assert_eq!(retained, both_published);
        let (retained, warm) = prepare(3, &root, true);
        assert_eq!(
            retained,
            [
                ("edited".to_owned(), Restored),
                ("preserved".to_owned(), Restored)
            ]
        );
        assert_eq!(cold, warm);
        let (retained, unbound) = prepare(3, &root, false);
        assert!(retained.is_empty());
        assert_eq!(cold, unbound);
        let (retained, edited) = prepare(5, &root, true);
        assert_eq!(
            retained,
            [
                ("edited".to_owned(), Published),
                ("preserved".to_owned(), Restored)
            ]
        );
        let (retained, fresh) = prepare(5, &root.join("fresh"), true);
        assert_eq!(retained, both_published);
        assert_ne!(cold, edited);
        assert_eq!(edited, fresh);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn literal_cell_affinity_keeps_transitive_providers_with_their_guard() {
        let externs: Vec<_> = ["caller", "wrapper", "leaf", "ordinary"]
            .into_iter()
            .map(|name| FunctionIR {
                name: name.into(),
                is_extern: true,
                ..FunctionIR::default()
            })
            .collect();
        let definitions = externs
            .iter()
            .enumerate()
            .map(|(index, declaration)| TerminalObjectRow {
                id: FunctionId::from_index(index),
                entry: CompiledExecutionEntry::from_logical(&declaration.name),
                declaration: declaration.clone(),
                operations: 1,
            })
            .collect();
        let [caller, wrapper, leaf] = [0, 1, 2].map(FunctionId::from_index);
        let bodies = [
            (Some(wrapper), Some(wrapper)),
            (Some(leaf), Some(leaf)),
            (None, None),
            (Some(caller), None),
        ]
        .into_iter()
        .map(|(reference, literal)| {
            Some(TerminalBody {
                references: reference.into_iter().collect(),
                literal_cell_providers: literal.into_iter().collect(),
                wire: TerminalWire::Encoded(Vec::new()),
            })
        })
        .collect();
        let mut archive = NativeTerminalArchive {
            target: Vec::new(),
            externs,
            checked: BTreeMap::new(),
            bodies,
            definitions,
            linkage: NativeBackendModuleContext::default(),
            callables: Default::default(),
            late_tir: crate::tir::pipeline_cache::LateTirFacts {
                digest: [0; 32],
                passes_fired: Default::default(),
            },
        };
        let mispartitioned = TerminalObjectRow {
            id: caller,
            entry: None,
            declaration: archive.externs[caller.index()].clone(),
            operations: 1,
        };
        assert!(
            archive
                .project(vec![mispartitioned])
                .err()
                .is_some_and(|error| error.contains("must share literal storage"))
        );
        let [group]: [_; 1] = archive
            .take_literal_cell_partitions()
            .try_into()
            .ok()
            .unwrap();
        assert_eq!(
            group.iter().map(|row| row.id).collect::<Vec<_>>(),
            [caller, wrapper, leaf]
        );
        assert!(archive.project(group).is_ok());
        assert_eq!(archive.definitions.len(), 1);
        assert_eq!(archive.definitions[0].declaration.name, "ordinary");
    }
}
