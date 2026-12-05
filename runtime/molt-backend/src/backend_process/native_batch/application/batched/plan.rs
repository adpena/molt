use molt_backend::{SimpleBackend, SimpleIR};

use super::super::super::stable_native_batches;

pub(super) struct NativeApplicationBatchPlan {
    pub(super) archive: molt_backend::NativeTerminalArchive,
    pub(super) batches: Vec<Vec<molt_backend::TerminalObjectRow>>,
    #[cfg(any(test, molt_backend_daemon))]
    pub(super) ordinary_batches: usize,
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
        let linkage = module_context
            .unwrap_or_else(|| SimpleBackend::prepare_module_context(&mut ir.functions));
        backend.app_callable_manifest = app_callable_manifest;
        backend.program_scope = molt_backend::NativeProgramScope::ApplicationArchive;
        backend.skip_shared_stdlib_partition = true;
        let mut archive = backend
            .prepare_terminal_archive(ir, linkage, source_facts)
            .map_err(std::io::Error::other)?;
        let literal_cell_partitions = archive.take_literal_cell_partitions();
        let mut batches = if archive.definitions.is_empty() && !literal_cell_partitions.is_empty() {
            Vec::new()
        } else {
            stable_native_batches(
                std::mem::take(&mut archive.definitions),
                batch_size,
                batch_ops_budget,
            )
        };
        #[cfg(any(test, molt_backend_daemon))]
        let ordinary_batches = batches.len();
        batches.extend(literal_cell_partitions);
        Ok(Self {
            archive,
            batches,
            #[cfg(any(test, molt_backend_daemon))]
            ordinary_batches,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
                &mut projected,
                Some(&registry),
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
            let mut carriers = CompilationCache::open(directory.join("carriers"));
            let (context, facts) = SimpleBackend::prepare_module_context_with_source_facts(
                &mut ir.functions,
                Some(&mut carriers),
            );
            let mut backend = SimpleBackend::new();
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
            let definitions: std::collections::BTreeSet<_> = plan
                .batches
                .iter()
                .flatten()
                .map(|row| row.declaration.name.as_str())
                .collect();
            assert!(definitions.contains("molt_main") && definitions.contains("square"));
            let certificates = plan
                .batches
                .iter()
                .enumerate()
                .map(|(index, rows)| {
                    (index > 0 && index < plan.ordinary_batches).then(|| {
                        let input = ordinary_terminal_batch_input(
                            &plan.archive,
                            rows,
                            None,
                            worker_environment,
                        )
                        .unwrap();
                        rmp_serde::to_vec_named(&input).unwrap()
                    })
                })
                .collect::<Vec<_>>();
            let mut options = NativeApplicationArtifactOptions {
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
            &mut SimpleBackend::new(),
        )
        .unwrap();
        let mut seen = Vec::new();
        for batch in plan.batches {
            let terminal = plan.archive.project(batch).unwrap();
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
            let mut backend = SimpleBackend::new();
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
        let manifest = molt_backend::compute_app_callable_manifest_checked(&full.functions);
        assert!(manifest.compiled_bodies.contains("shared_buffer_get"));
        let context = SimpleBackend::prepare_module_context(&mut full.functions);
        full.functions.retain(|function| function.name == "app");
        let plan = NativeApplicationBatchPlan::from_ir(
            full,
            1,
            100,
            Some(context),
            None,
            Some(manifest),
            &mut SimpleBackend::new(),
        )
        .unwrap();
        assert!(
            plan.archive
                .callables
                .compiled_bodies
                .contains("shared_buffer_get")
        );
        assert_eq!(plan.batches.len(), 1);
        assert_eq!(plan.batches[0][0].declaration.name, "app");
    }
}
