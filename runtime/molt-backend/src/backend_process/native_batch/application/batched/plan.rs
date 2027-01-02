use std::io;

use molt_backend::{CodegenTarget, SimpleBackend, SimpleIR, TerminalObjectRow};
use molt_ir::runtime_callable_abi_generated::CompiledExecutionEntry;

use super::super::super::stable_native_batches;

pub(super) struct NativeApplicationBatchPlan {
    pub(super) archive: molt_backend::NativeTerminalArchive,
    pub(super) batches: Vec<NativeApplicationBatch>,
}

pub(super) struct NativeApplicationBatch {
    pub(super) role: NativeApplicationBatchRole,
    pub(super) rows: Vec<TerminalObjectRow>,
}

pub(super) enum NativeApplicationBatchRole {
    Metadata(Vec<CompiledExecutionEntry>),
    Ordinary,
    LiteralAffinity,
}

impl NativeApplicationBatchRole {
    pub(super) fn owns_metadata(&self) -> bool {
        matches!(self, Self::Metadata(_))
    }

    #[cfg(any(test, molt_backend_daemon))]
    pub(super) fn can_reuse_terminal_object(&self) -> bool {
        matches!(self, Self::Ordinary)
    }

    pub(super) fn validate_definitions(
        &self,
        defines: impl Fn(CompiledExecutionEntry) -> bool,
    ) -> io::Result<()> {
        if let Self::Metadata(entries) = self {
            for &entry in entries {
                if !defines(entry) {
                    let name = entry.logical_symbol();
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("Wasm application metadata must define `{name}` locally"),
                    ));
                }
            }
        }
        Ok(())
    }
}

impl NativeApplicationBatchPlan {
    pub(super) fn from_ir(
        mut ir: SimpleIR,
        batch_size: usize,
        batch_ops_budget: usize,
        module_context: Option<molt_backend::NativeBackendModuleContext>,
        source_facts: Option<Vec<molt_backend::NativeSourceFunction>>,
        app_callable_manifest: Option<molt_backend::passes::AppCallableManifest>,
        backend: &mut SimpleBackend,
    ) -> std::io::Result<Self> {
        let (linkage, source_facts) = match module_context {
            Some(linkage) => (linkage, source_facts),
            None => {
                let mut cache = molt_backend::tir::cache::CompilationCache::open_backend_namespace(
                    &backend.environment,
                    &backend.product,
                );
                let (linkage, prepared) = SimpleBackend::prepare_module_context_with_source_facts(
                    &backend.environment,
                    &backend.compile_threads,
                    &mut ir.functions,
                    cache.as_mut(),
                );
                (linkage, source_facts.or(prepared))
            }
        };
        backend.app_callable_manifest = app_callable_manifest;
        let mut archive = backend
            .prepare_terminal_archive(ir, linkage, source_facts)
            .map_err(std::io::Error::other)?;
        let affinity = archive.take_literal_cell_partitions();
        let batches = application_batches(
            backend.codegen_target(),
            std::mem::take(&mut archive.definitions),
            affinity,
            batch_size,
            batch_ops_budget,
        )?;
        Ok(Self { archive, batches })
    }
}

fn application_batches(
    target: CodegenTarget,
    mut ordinary: Vec<TerminalObjectRow>,
    mut affinity: Vec<Vec<TerminalObjectRow>>,
    batch_size: usize,
    batch_ops_budget: usize,
) -> io::Result<Vec<NativeApplicationBatch>> {
    let mut batches = Vec::new();
    let wrappers = target.wrapped_application_entries();
    if !wrappers.is_empty() {
        let owns_wrapped_entry = |row: &TerminalObjectRow| {
            row.entry()
                .is_some_and(|entry| wrappers.iter().any(|&(wrapped, _)| wrapped == entry))
        };
        let mut rows: Vec<_> = ordinary
            .extract_if(.., |row| owns_wrapped_entry(row))
            .collect();
        // The wrapped bodies and resolver link locally. If an entry touches a
        // private literal cell, its entire affinity component moves with it.
        for component in affinity.extract_if(.., |group| group.iter().any(owns_wrapped_entry)) {
            rows.extend(component);
        }
        let mut entries = Vec::new();
        for &(entry, required) in wrappers {
            if rows.iter().any(|row| row.entry() == Some(entry)) {
                entries.push(entry);
            } else if required {
                let name = entry.logical_symbol();
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("Wasm application lacks the definition of required entry `{name}`"),
                ));
            }
        }
        batches.push(NativeApplicationBatch {
            role: NativeApplicationBatchRole::Metadata(entries),
            rows,
        });
    }

    let ordinary = if ordinary.is_empty() && (!affinity.is_empty() || !batches.is_empty()) {
        Vec::new()
    } else {
        stable_native_batches(ordinary, batch_size, batch_ops_budget)
    };
    let needs_metadata = batches.is_empty();
    batches.extend(
        ordinary
            .into_iter()
            .map(|rows| (NativeApplicationBatchRole::Ordinary, rows))
            .chain(
                affinity
                    .into_iter()
                    .map(|rows| (NativeApplicationBatchRole::LiteralAffinity, rows)),
            )
            .enumerate()
            .map(|(index, (role, rows))| NativeApplicationBatch {
                role: if needs_metadata && index == 0 {
                    NativeApplicationBatchRole::Metadata(Vec::new())
                } else {
                    role
                },
                rows,
            }),
    );
    Ok(batches)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry_definitions(admit_source_facts: bool) -> Vec<TerminalObjectRow> {
        use molt_ir::{FunctionIR, FunctionReturnAbi, OpIR, OpKind};

        let mut ir = SimpleIR {
            functions: [
                molt_ir::PROGRAM_ENTRY_SYMBOL,
                molt_ir::HOST_INIT_SYMBOL,
                "small",
                "unrelated",
            ]
            .map(|name| FunctionIR {
                name: name.into(),
                return_abi: FunctionReturnAbi::Void,
                ops: vec![OpIR::new(OpKind::RetVoid)],
                ..Default::default()
            })
            .into(),
            profile: Some(molt_ir::PgoProfileIR {
                hot_functions: vec!["small".into()],
                ..Default::default()
            }),
        };
        ir.resolve_function_references().unwrap();
        let (linkage, source_facts) = if admit_source_facts {
            let (linkage, facts) = SimpleBackend::prepare_module_context_with_source_facts(
                &Default::default(),
                &Default::default(),
                &mut ir.functions,
                None,
            );
            assert!(
                facts.is_some(),
                "the fixture must exercise carried entry roles"
            );
            (linkage, facts)
        } else {
            (
                SimpleBackend::prepare_module_context(
                    &Default::default(),
                    &Default::default(),
                    &Default::default(),
                    &mut ir.functions,
                ),
                None,
            )
        };
        let mut backend = SimpleBackend::new(None, Default::default());
        backend
            .prepare_terminal_archive(ir, linkage, source_facts)
            .unwrap()
            .definitions
    }

    #[test]
    fn wasm_archive_balances_after_assigning_local_entry_definitions() {
        let routes = [CodegenTarget::Wasm32Wasip1, CodegenTarget::Wasm32Unknown]
            .into_iter()
            .flat_map(|target| {
                [false, true].map(|admit_source_facts| (target, admit_source_facts))
            });
        for (target, admit_source_facts) in routes {
            let mut functions = entry_definitions(admit_source_facts);
            let small = functions
                .iter()
                .position(|row| row.declaration.name == "small")
                .unwrap();
            let host = functions
                .iter()
                .position(|row| row.declaration.name == molt_ir::HOST_INIT_SYMBOL)
                .unwrap();
            assert!(small < host);
            assert_eq!(functions[small].entry(), None);
            assert_eq!(
                functions[host].entry(),
                Some(CompiledExecutionEntry::MoltHostInit)
            );
            let affinity = functions
                .extract_if(.., |row| {
                    matches!(row.declaration.name.as_str(), "molt_host_init" | "small")
                })
                .collect();
            let plan = application_batches(target, functions, vec![affinity], 1, 1_000).unwrap();
            let [metadata, ordinary] = plan.as_slice() else {
                panic!("the wrapped entries and literal cell must share one job");
            };
            assert!(metadata.role.owns_metadata());
            assert!(!metadata.role.can_reuse_terminal_object());
            assert!(ordinary.role.can_reuse_terminal_object());
            let declarations: Vec<_> = metadata
                .rows
                .iter()
                .map(|row| row.declaration.clone())
                .collect();
            metadata
                .role
                .validate_definitions(|entry| {
                    metadata.rows.iter().any(|row| row.entry() == Some(entry))
                })
                .unwrap();
            assert_eq!(declarations.len(), 3);
            assert!(declarations.iter().any(|row| row.name == "small"));
            assert_eq!(ordinary.rows[0].declaration.name, "unrelated");
            assert!(
                metadata
                    .role
                    .validate_definitions(|entry| {
                        metadata
                            .rows
                            .iter()
                            .filter(|row| row.entry() != Some(CompiledExecutionEntry::MoltHostInit))
                            .any(|row| row.entry() == Some(entry))
                    })
                    .is_err()
            );
        }
    }

    #[test]
    fn wasm_archive_refuses_a_missing_required_entry_before_worker_projection() {
        let mut functions = entry_definitions(false);
        functions.retain(|row| row.declaration.name != molt_ir::PROGRAM_ENTRY_SYMBOL);
        assert!(matches!(
            application_batches(CodegenTarget::Wasm32Wasip1, functions, vec![], 1, 1_000),
            Err(error) if error.to_string().contains("required entry `molt_main`"),
        ));
    }

    #[test]
    fn projected_application_and_source_worker_preserve_whole_program_cell_proof() {
        use crate::backend_process::native_batch::NativeBatchInput;
        use molt_ir::function_table::project_document;
        use molt_ir::{FunctionId, ModuleRegistryIR};
        use serde_json::json;

        let read_slot = json!({"module":"m", "index":0, "cell":true, "init_once":true});
        let write_slot = json!({"module":"m", "index":0, "cell":true});
        let registry = ModuleRegistryIR {
            blob: vec![0; 8],
            relocs: vec![(0, "initialize".into())],
            rows: vec![molt_ir::ir::ModuleRegistryRowIR {
                name: "m".into(),
                extension: false,
                init_symbol: Some("initialize".into()),
                static_cells: Some(1),
                builtins: [0; 4],
            }],
            ..Default::default()
        };
        for ambiguous in [true, false] {
            let mut rows = vec![
                json!({"name":"reader", "params":["base"], "return_abi":"value", "ops":[
                    {"kind":"static_cell_load", "args":["base"], "out":"loaded", "global_slot":read_slot},
                    {"kind":"ret", "args":["loaded"]}
                ]}),
                json!({"name":"initialize", "params":["base"], "return_abi":"void", "ops":[
                    {"kind":"func_new", "s_value":"provider", "value":0, "out":"created",
                     "python_signature":{"positional":[], "positional_only":0, "keyword_only":[],
                         "positional_defaults":0,"keyword_only_defaults":[],"var_positional":false,"var_keyword":false}},
                    {"kind":"static_cell_set", "args":["base","created"], "global_slot":write_slot},
                    {"kind":"ret_void"}
                ]}),
                json!({"name":"provider", "params":[], "return_abi":"void", "ops":[{"kind":"ret_void"}]}),
            ];
            if ambiguous {
                rows.push(json!({"name":"detached_writer", "params":["base","other"], "return_abi":"void", "ops":[
                    {"kind":"static_cell_set", "args":["base","other"], "global_slot":write_slot},
                    {"kind":"ret_void"}
                ]}));
            }

            let full: SimpleIR = serde_json::from_value(json!({"functions":rows})).unwrap();
            assert_eq!(
                full.functions[0].ops[0].callee,
                (!ambiguous).then_some(FunctionId(2))
            );
            let mut projected = SimpleIR {
                functions: project_document(
                    full.functions
                        .into_iter()
                        .take(3)
                        .enumerate()
                        .map(|(index, row)| (FunctionId::from_index(index), row))
                        .collect(),
                    |_| panic!("fixture definitions all remain in the projected document"),
                ),
                profile: None,
            };
            let document_wire = rmp_serde::to_vec_named(&projected).unwrap();
            let unsafe_oracle: SimpleIR = rmp_serde::from_slice(&document_wire).unwrap();
            assert_eq!(
                unsafe_oracle.functions[0].ops[0].callee,
                Some(FunctionId(2)),
                "republishing on the partial document must change the ambiguous case"
            );

            molt_backend::prepare_native_application_ir(
                &Default::default(),
                &mut projected,
                Some(&registry),
                None,
                &Default::default(),
                true,
            )
            .unwrap();
            let wire = rmp_serde::to_vec_named(&NativeBatchInput::Source(projected)).unwrap();
            let NativeBatchInput::Source(admitted) = rmp_serde::from_slice(&wire).unwrap() else {
                panic!("expected a source worker document")
            };
            let read = &admitted.functions[0].ops[0];
            assert_eq!(read.callee, (!ambiguous).then_some(FunctionId(2)));
            assert_eq!(read.cold().python_signature.is_some(), !ambiguous);
        }
    }

    #[test]
    fn archive_provider_edit_matches_fresh_terminal_jobs() {
        use molt_backend::tir::cache::CompilationCache;
        use molt_backend::tir::pipeline_cache::TirCacheLocation;
        use molt_ir::backend_environment::{BackendEnv, NativeCodegenEnvironment};

        use super::super::jobs::{
            materialize_native_application_batch_jobs, ordinary_terminal_batch_input,
        };
        use super::super::run::ApplicationBatchJob;
        use crate::backend_process::NativeArtifactKind;
        use crate::backend_process::native_batch::NativeApplicationArtifactOptions;

        let cache_dir = std::env::temp_dir().join(format!(
            "molt-native-archive-provider-edit-{}",
            std::process::id(),
        ));
        let _ = std::fs::remove_dir_all(&cache_dir);
        let baseline: SimpleIR = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/checked_provider.json"
        )))
        .unwrap();
        let environment = NativeCodegenEnvironment::from_lookup(|_| Ok(None)).unwrap();
        let changed_environment = NativeCodegenEnvironment::from_lookup(|key| {
            Ok((key == BackendEnv::MOLT_LLVM_OPT_LEVEL).then(|| "O1".to_owned()))
        })
        .unwrap();
        let run = |mut ir: SimpleIR,
                   directory: &std::path::Path,
                   worker_environment: &NativeCodegenEnvironment| {
            ir.resolve_function_references().unwrap();
            let mut carriers =
                CompilationCache::open(&Default::default(), directory.join("carriers"));
            let (context, facts) = SimpleBackend::prepare_module_context_with_source_facts(
                &Default::default(),
                &Default::default(),
                &mut ir.functions,
                Some(&mut carriers),
            );
            let mut backend = SimpleBackend::new(None, Default::default());
            backend.tir_cache = TirCacheLocation::Directory(directory.join("tir"));
            let mut plan = NativeApplicationBatchPlan::from_ir(
                ir,
                1,
                100,
                Some(context),
                facts,
                None,
                &mut backend,
            )
            .unwrap();
            let definitions: std::collections::BTreeMap<_, _> = plan
                .batches
                .iter()
                .flat_map(|batch| &batch.rows)
                .map(|row| (row.declaration.name.as_str(), row.entry()))
                .collect();
            assert_eq!(
                definitions.get("molt_main"),
                Some(&Some(CompiledExecutionEntry::MoltMain)),
            );
            assert_eq!(definitions.get("square"), Some(&None));
            let certificates = plan
                .batches
                .iter()
                .map(|batch| {
                    batch.role.can_reuse_terminal_object().then(|| {
                        let input = ordinary_terminal_batch_input(
                            &plan.archive,
                            &batch.rows,
                            None,
                            worker_environment,
                        )
                        .unwrap();
                        rmp_serde::to_vec_named(&input).unwrap()
                    })
                })
                .collect::<Vec<_>>();
            let resources = crate::backend_process::BackendResources::default();
            let mut options = NativeApplicationArtifactOptions {
                environment: &resources.environment,
                resources: &resources,
                #[cfg(molt_backend_daemon)]
                terminal_batch_cache: None,
                object_cache: None,
                code_slots: backend.code_slots.take().unwrap_or_default(),
                native_output_kind: NativeArtifactKind::Archive,
                target_triple: None,
                stdlib_split_enabled: true,
                app_callable_manifest: Some(std::mem::take(&mut plan.archive.callables)),
                log_prefix: "test",
                module_registry: backend.module_registry.take(),
                module_context: None,
                source_facts: None,
                final_program: Default::default(),
            };
            let prepared = materialize_native_application_batch_jobs(
                directory,
                plan,
                &mut options,
                worker_environment,
                100,
            )
            .unwrap();
            let envelopes = prepared
                .batches
                .into_iter()
                .enumerate()
                .map(|(index, batch)| match batch {
                    ApplicationBatchJob::Build(spec) => {
                        assert_eq!(spec.job.emit_app_callable_resolver, index == 0);
                        if certificates[index].is_some() {
                            assert!(spec.job.code_slots.is_none());
                            assert!(spec.job.app_callable_manifest.is_none());
                            assert!(spec.job.module_registry.is_none());
                        }
                        spec.job.encode().unwrap()
                    }
                    #[cfg(molt_backend_daemon)]
                    ApplicationBatchJob::Retained { .. } => {
                        unreachable!("no native object cache exists in this fixture")
                    }
                })
                .collect::<Vec<_>>();
            (certificates, envelopes)
        };

        let cold = run(baseline.clone(), &cache_dir, &environment);
        assert_eq!(run(baseline.clone(), &cache_dir, &environment), cold);
        let other_env = run(baseline.clone(), &cache_dir, &changed_environment);
        assert!(cold.0.iter().any(Option::is_some));
        for (old, new) in cold.0.iter().zip(&other_env.0) {
            if old.is_some() {
                assert_ne!(
                    old, new,
                    "worker environment must invalidate its certificate"
                );
            }
        }
        assert!(cold.1.iter().zip(&other_env.1).all(|(old, new)| old != new));
        let mut edited = baseline.clone();
        let provider = &mut edited.functions[1];
        let multiply = provider
            .ops
            .iter_mut()
            .find(|op| op.kind == molt_ir::OpKind::Mul)
            .unwrap();
        multiply.kind = molt_ir::OpKind::Add;
        let warm = run(edited.clone(), &cache_dir, &environment);
        assert_eq!(cold.0.len(), warm.0.len());
        let mut changed_ordinary_envelopes = 0;
        for (((old_input, new_input), old_job), new_job) in
            cold.0.iter().zip(&warm.0).zip(&cold.1).zip(&warm.1)
        {
            if old_input.is_some() && new_input.is_some() && old_job != new_job {
                changed_ordinary_envelopes += 1;
                assert_ne!(
                    old_input, new_input,
                    "changed worker job must invalidate its terminal certificate"
                );
            }
        }
        assert!(changed_ordinary_envelopes > 0);
        assert_eq!(run(edited, &cache_dir.join("fresh"), &environment), warm);
        assert_eq!(run(baseline, &cache_dir, &environment), cold);
        let _ = std::fs::remove_dir_all(cache_dir);
    }

    #[test]
    fn private_provider_is_bound_to_its_body_and_target_in_both_objects() {
        use crate::backend_process::native_batch::NativeBatchInput;
        let ir: SimpleIR = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/checked_provider.json"
        )))
        .unwrap();
        let mut plan = NativeApplicationBatchPlan::from_ir(
            ir,
            1,
            100,
            None,
            None,
            None,
            &mut SimpleBackend::new(None, Default::default()),
        )
        .unwrap();
        let mut seen = Vec::new();
        for batch in plan.batches {
            let terminal = plan.archive.project(batch.rows).unwrap();
            let names = molt_backend::NativeBackendModuleContext::object_dependencies(
                &terminal.declarations,
            );
            let context = plan.archive.linkage.project_object_dependencies(&names);
            // Use the actual worker's enum. Its untagged source alternative must
            // round trip compact typed function references on the worker transport.
            let bytes = rmp_serde::to_vec_named(&NativeBatchInput::Terminal { terminal }).unwrap();
            let NativeBatchInput::Terminal { terminal } = rmp_serde::from_slice(&bytes).unwrap()
            else {
                panic!("application source was re-lifted")
            };
            let mut wire = serde_json::to_value(terminal).unwrap();
            let Some(checked) = wire["checked"].as_array().unwrap().first() else {
                continue;
            };
            let id = checked[0].as_u64().unwrap() as usize;
            let is_import = wire["declarations"][id]["is_extern"] == true;
            seen.push(is_import);
            if is_import {
                wire["checked"][0][1]["origin"] = serde_json::json!("forged origin");
            } else {
                let byte = wire["bodies"][id][0].as_u64().unwrap();
                wire["bodies"][id][0] = serde_json::json!(byte ^ 1);
            }
            let mut backend = SimpleBackend::new(None, Default::default());
            backend.set_module_context(context);
            assert!(
                backend
                    .compile_terminal_object(serde_json::from_value(wire).unwrap())
                    .err()
                    .expect("forged provider accepted")
                    .contains("invalid private provider commitment")
            );
        }
        seen.sort();
        assert_eq!(seen, [false, true], "one definition and one import");
    }

    #[test]
    fn shared_stdlib_body_manifest_survives_application_partition() {
        let mut full: SimpleIR = serde_json::from_value(serde_json::json!({
            "functions": [
                {"return_abi": "void", "name": "app", "params": ["kernel"], "ops": [
                    {"kind": "const_str", "out": "descriptor", "s_value":
                        "{\"python_bodies\":{\"buffer_get\":{\"symbol\":\"shared_buffer_get\"}}}"},
                    {"kind": "call", "s_value": "molt_gpu_kernel_descriptor_set",
                        "args": ["kernel", "descriptor"]},
                    {"kind": "ret_void"}
                ]},
                {"return_abi": "void", "name": "shared_buffer_get", "params": [],
                    "ops": [{"kind": "ret_void"}]}
            ]
        }))
        .expect("valid full-program IR");
        let manifest = molt_backend::compute_app_callable_manifest_checked(
            &full.functions,
            &Default::default(),
        );
        assert!(manifest.compiled_bodies.contains("shared_buffer_get"));
        let context = SimpleBackend::prepare_module_context(
            &Default::default(),
            &Default::default(),
            &Default::default(),
            &mut full.functions,
        );
        full.functions.retain(|function| function.name == "app");
        let plan = NativeApplicationBatchPlan::from_ir(
            full,
            1,
            100,
            Some(context),
            None,
            Some(manifest),
            &mut SimpleBackend::new(None, Default::default()),
        )
        .unwrap();
        assert!(
            plan.archive
                .callables
                .compiled_bodies
                .contains("shared_buffer_get")
        );
        assert_eq!(plan.batches.len(), 1);
        assert_eq!(plan.batches[0].rows[0].declaration.name, "app");
    }
}
