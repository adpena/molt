use super::backend_selection::NativeCodegenBackend;
use super::compile_driver::{NativeCodegenProgram, backend_timing_enabled};
use super::*;
use molt_ir::backend_environment::{BackendEnv, BackendEnvironment};
use molt_ir::ir::ResolvedFunctionIrContract;
use molt_ir::runtime_callable_abi_generated::CompiledExecutionEntry;
use molt_ir::{FunctionId, OpKind};
pub(super) use molt_tir::tir::pipeline_cache::preprocess_native_tir_input as preprocess_backend_tir_input;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;

struct NativeSourceInputs<'a> {
    contracts: Option<&'a [Option<ResolvedFunctionIrContract>]>,
    addressed_bodies: &'a BTreeMap<FunctionId, Arc<molt_ir::addressed_program::ResolvedBody>>,
    entries: Option<&'a [Option<CompiledExecutionEntry>]>,
}

#[cfg(feature = "native-backend")]
impl SimpleBackend {
    fn take_app_callable_manifest(&mut self, ir: &SimpleIR) -> crate::passes::AppCallableManifest {
        if self.emit_app_callable_resolver {
            self.app_callable_manifest.take().unwrap_or_else(|| {
                crate::passes::compute_app_callable_manifest_checked(
                    &ir.functions,
                    &self.environment,
                )
            })
        } else {
            self.app_callable_manifest.take().unwrap_or_default()
        }
    }

    /// Only the compilation that emits the application's cell storage may grow it.
    pub(super) fn mutable_cell_layout(
        &mut self,
        owns_cell_layout: bool,
    ) -> Option<&mut ModuleRegistryIR> {
        if owns_cell_layout && self.emit_app_callable_resolver && !self.external_program_storage {
            self.module_registry.as_mut()
        } else {
            None
        }
    }

    /// Consume transported operations into the terminal TIR used by every code
    /// owner. Also return the passes that fired and the target plan's key.
    fn prepare_final_tir(
        &mut self,
        ir: &mut SimpleIR,
        sources: NativeSourceInputs<'_>,
        backend: NativeCodegenBackend,
        owns_cell_layout: bool,
        mark: &mut impl FnMut(&str, usize),
    ) -> (NativeFinalFunctions, molt_tir::tir::PassSet, String) {
        use crate::tir::pipeline_cache::{
            TirOwnedModulePipelineMode, TirOwnedModulePipelineOptions, TirPipelineCacheFlavor,
            TirPipelineRunOptions, partition_cached_functions_before_drops,
            run_cached_addressed_native_archive_tir_pipeline, run_cached_tir_pipeline,
            run_owned_module_pipeline_from_cached_tir, tir_optimization_resource_plan,
            tir_pipeline_target_fingerprint,
        };
        use crate::tir::target_info::TargetInfo;

        let (target, cache_flavor, progress, module_name) = match backend {
            NativeCodegenBackend::Cranelift => (
                TargetInfo::native_release_fast(),
                TirPipelineCacheFlavor::Native,
                "MOLT_BACKEND",
                "native_module",
            ),
            #[cfg(feature = "llvm")]
            NativeCodegenBackend::Llvm => (
                TargetInfo::llvm_release_fast(),
                TirPipelineCacheFlavor::Llvm,
                "MOLT_BACKEND(llvm)",
                "llvm_module",
            ),
        };
        let target_contract = tir_pipeline_target_fingerprint(&target);
        let application_archive = self.program_scope == NativeProgramScope::ApplicationArchive;
        let options = TirPipelineRunOptions {
            environment: std::sync::Arc::clone(&self.environment),
            thread_pools: Arc::clone(&self.compile_threads),
            product: Arc::clone(&self.product),
            source_contracts: sources.contracts,
            target_info: target,
            cache_flavor,
            cache: self.tir_cache.clone(),
            retain_archive_local_inputs: application_archive,
            process_externs: false,
            tir_dump: env_setting(&self.environment, BackendEnv::TIR_DUMP).as_deref() == Some("1"),
            tir_stats: env_setting(&self.environment, BackendEnv::TIR_OPT_STATS).as_deref()
                == Some("1"),
            progress_prefix: Some(progress),
            resource_plan: tir_optimization_resource_plan(&self.environment),
        };
        let run = if application_archive {
            run_cached_addressed_native_archive_tir_pipeline(
                &ir.functions,
                options,
                sources.addressed_bodies,
            )
        } else {
            run_cached_tir_pipeline(&ir.functions, options, |function| {
                preprocess_backend_tir_input(&self.environment, function)
            })
        };
        if application_archive && backend_timing_enabled(&self.environment) {
            eprintln!(
                "MOLT_BACKEND_TIMING: native source preparation skipped for {} local TIR hits",
                run.skipped_native_preparations
            );
            if !sources.addressed_bodies.is_empty() {
                eprintln!(
                    "MOLT_BACKEND_TIMING: addressed application local TIR retained={} source_fallback_opens={}",
                    sources.addressed_bodies.len() - run.opened_addressed_bodies,
                    run.opened_addressed_bodies,
                );
            }
        }
        let mut cached = run.cached_tir;
        cached.retain_archive_local_inputs(|id| {
            self.module_context.as_ref().is_some_and(|context| {
                context
                    .function_linkage_abi(&ir.functions[id.index()].name)
                    .is_some()
            })
        });
        mark("cached TIR pipeline", ir.functions.len());

        // Cranelift caps the size of bodies after mid-end expansion and thus
        // needs to build new transport chunks before terminal ownership runs.
        // LLVM's extern declarations have already lost their source bodies.
        let non_inlinable = if backend.uses_llvm() {
            for source in ir.functions.iter_mut().filter(|source| !source.is_extern) {
                source.ops = Vec::new();
            }
            HashSet::default()
        } else {
            partition_cached_functions_before_drops(
                ir,
                &mut cached,
                molt_tir::passes::max_function_ops(&self.environment),
                sources.entries,
            );
            if self.skip_shared_stdlib_partition {
                HashSet::default()
            } else {
                shared_stdlib_external_symbols(&self.environment, ir)
                    .into_iter()
                    .collect()
            }
        };
        mark("partition before drops", ir.functions.len());
        let signatures = molt_ir::linkage_abi::document_signatures(&ir.functions);
        let typed = run_owned_module_pipeline_from_cached_tir(
            &ir.functions,
            &mut cached,
            TirOwnedModulePipelineOptions {
                module_name,
                non_inlinable: &non_inlinable,
                missing_tir_context: "final TIR preparation",
                mode: if self.program_scope == NativeProgramScope::ObjectConstituent {
                    TirOwnedModulePipelineMode::ObjectConstituent
                } else {
                    TirOwnedModulePipelineMode::ModulePhase
                },
                linkage: Some(&signatures),
                cell_registry: self.mutable_cell_layout(owns_cell_layout),
            },
        );
        mark("module pipeline", ir.functions.len());
        typed.append_clone_rows(&mut ir.functions);
        let mut finalized = NativeFinalFunctions::from_final_tir_with_archive_bodies(
            SimpleIR {
                functions: std::mem::take(&mut ir.functions),
                profile: ir.profile.take(),
            },
            typed.functions,
            typed.archive_bodies,
            sources.entries,
        );
        finalized.admit_checked_clone_returns(&self.environment, &typed.clones);
        (finalized, typed.passes_fired, target_contract)
    }

    pub(in crate::native_backend::simple_backend) fn prepare_program_for_codegen(
        &mut self,
        ir: &mut SimpleIR,
        mut source_facts: Option<Vec<NativeSourceFunction>>,
        backend: NativeCodegenBackend,
        owns_cell_layout: bool,
        timing: bool,
        compile_start: &std::time::Instant,
    ) -> Result<NativeCodegenProgram, molt_ir::function_table::FunctionReferenceError> {
        let use_llvm = backend.uses_llvm();
        assert!(
            source_facts.is_none()
                || (self.program_scope == NativeProgramScope::ApplicationArchive
                    && self.skip_shared_stdlib_partition)
        );
        crate::passes::apply_profile_order_with(ir, |order, callee_ids| {
            if let Some(rows) = source_facts.as_mut() {
                let mut original = std::mem::take(rows);
                *rows = order
                    .iter()
                    .map(|&old| {
                        let mut row = std::mem::take(&mut original[old]);
                        if let Some(body) = &mut row.addressed_body {
                            Arc::make_mut(body).remap_callees(|id| {
                                callee_ids[id.index()].expect("profile order preserves every row")
                            });
                        }
                        row
                    })
                    .collect();
            }
        });
        // Import bedrock: module init bodies are reachable only through the
        // registry blob's MODULE_INIT_TABLE relocations (no call edges), so
        // the registry's init symbols are dead-function-elimination roots.
        let mut module_registry_roots = {
            let ids = molt_ir::function_table::function_ids_by_symbol(&ir.functions);
            let mut roots = self
                .module_registry
                .as_ref()
                .map(|registry| registry.initializer_roots(|symbol| ids.get(symbol).copied()))
                .unwrap_or_default();
            if let Some(manifest) = &self.app_callable_manifest {
                for id in manifest
                    .compiled_bodies
                    .iter()
                    .filter_map(|symbol| ids.get(symbol.as_str()))
                {
                    roots.insert(*id);
                }
            }
            roots
        };
        // Whole-program reachability is the first backend custody boundary for
        // app objects. The frontend/stdlib transport may carry the full
        // importable stdlib graph, but TIR optimization and codegen must only
        // see functions reachable from declared roots. A second DFE after the
        // module inliner below catches functions made unreachable by inlining.
        // Per-step timing under MOLT_BACKEND_TIMING: where an edit's IR passes go.
        let mut step = std::time::Instant::now();
        let mut mark = |label: &str, functions: usize| {
            if timing {
                eprintln!(
                    "MOLT_BACKEND_TIMING:   {label} took {:.2?} ({functions} functions)",
                    step.elapsed()
                );
            }
            step = std::time::Instant::now();
        };
        if self.program_scope == NativeProgramScope::WholeProgram {
            let map =
                eliminate_dead_functions_with_roots(&self.environment, ir, &module_registry_roots);
            module_registry_roots = module_registry_roots
                .iter()
                .filter_map(|id| map[id.index()])
                .collect();
        }
        mark("dead-function elimination", ir.functions.len());
        // Validate source constructor agreement before any partition can hide a conflict.
        use molt_tir::trampolines::CallableMetadata;
        let mut addressed_bodies = BTreeMap::new();
        if let Some(rows) = &source_facts {
            let mut callables = CallableMetadata::default();
            let table = molt_ir::FunctionTable::of(&ir.functions);
            for (index, (row, function)) in rows.iter().zip(&ir.functions).enumerate() {
                if let Some(owned) = &row.callables {
                    callables.merge(owned.as_ref().clone());
                } else if !function.is_extern {
                    callables.extend_function(function, &table);
                }
                if let Some(body) = &row.addressed_body {
                    addressed_bodies.insert(FunctionId::from_index(index), Arc::clone(body));
                }
            }
        } else {
            CallableMetadata::from_functions(&ir.functions);
        }
        // Inlining may erase a descriptor's publisher or move a lookup into
        // another body. Capture app resolver and embedded GPU identities on
        // the reachable source graph, where their transport is authoritative.
        let native_manifest = (!use_llvm).then(|| {
            let manifest = self.take_app_callable_manifest(ir);
            let ids = molt_ir::function_table::function_ids_by_symbol(&ir.functions);
            let mut bind = |symbol: &str| {
                if let Some(&id) = ids.get(symbol) {
                    module_registry_roots.insert(id);
                }
            };
            if self.emit_app_callable_resolver {
                for symbol in &manifest.compiled_bodies {
                    bind(symbol);
                }
            } else {
                for function in &ir.functions {
                    molt_tir::passes::visit_gpu_descriptor_body_symbols(function, &mut bind);
                }
            }
            manifest
        });
        // Capture task/closure custody from the unsplit body exactly once.
        // The first TIR lift must see bounded bodies, including the LLVM lane.
        mark("callable metadata", ir.functions.len());
        let mut entries =
            (self.program_scope == NativeProgramScope::ApplicationArchive).then(|| {
                if let Some(rows) = &source_facts {
                    rows.iter()
                        .map(|row| row.compiled_entry)
                        .collect::<Vec<_>>()
                } else {
                    ir.functions
                        .iter()
                        .map(|function| CompiledExecutionEntry::from_logical(&function.name))
                        .collect()
                }
            });
        let max_ops = crate::passes::max_function_ops(&self.environment);
        let source_contracts = if let Some(rows) = source_facts {
            assert_eq!(rows.len(), ir.functions.len(), "source preparation rows");
            let mut contracts: Vec<_> = rows.iter().map(|row| row.contract).collect();
            crate::passes::split_megafunctions_with_custody(
                ir,
                max_ops,
                entries.as_deref(),
                |id, _| rows[id.index()].unsplittable_at != Some(max_ops),
                |id, outcome| {
                    if outcome == crate::passes::SourceSplitOutcome::Replaced {
                        contracts[id.index()] = None;
                    }
                },
            );
            contracts.resize(ir.functions.len(), None);
            Some(contracts)
        } else {
            crate::passes::split_megafunctions_with_custody(
                ir,
                max_ops,
                entries.as_deref(),
                |_, _| true,
                |_, _| {},
            );
            None
        };
        if let Some(entries) = entries.as_mut() {
            entries.resize(ir.functions.len(), None);
        }
        mark("megafunction split", ir.functions.len());

        detect_gpu_kernels(&ir.functions);
        dump_raw_ir_if_requested(&self.environment, &ir.functions);

        // LLVM consumes the shared image's external declarations before its
        // target-specific module phase. Cranelift retains those bodies for
        // type flow until its terminal rows have been assembled.
        if use_llvm && self.program_scope == NativeProgramScope::WholeProgram {
            let map =
                eliminate_dead_functions_with_roots(&self.environment, ir, &module_registry_roots);
            module_registry_roots = module_registry_roots
                .iter()
                .filter_map(|id| map[id.index()])
                .collect();
        }
        let emit_resolver_here = self.emit_app_callable_resolver;
        let app_callable_manifest =
            native_manifest.unwrap_or_else(|| self.take_app_callable_manifest(ir));
        if use_llvm && !self.skip_shared_stdlib_partition {
            externalize_shared_stdlib_partition(&self.environment, ir, &module_registry_roots)?;
        }
        let (mut final_functions, passes_fired, target_contract) = self.prepare_final_tir(
            ir,
            NativeSourceInputs {
                contracts: source_contracts.as_deref(),
                addressed_bodies: &addressed_bodies,
                entries: entries.as_deref(),
            },
            backend,
            owns_cell_layout,
            &mut mark,
        );
        if !use_llvm && self.program_scope == NativeProgramScope::WholeProgram {
            final_functions.retain_reachable(&self.environment, &module_registry_roots);
        }
        mark("final functions", final_functions.ir().functions.len());
        dump_rewritten_tir_if_requested(&self.environment, final_functions.bodies());
        if !use_llvm && !self.skip_shared_stdlib_partition {
            final_functions.externalize_partition(
                &self.environment,
                self.program_scope != NativeProgramScope::WholeProgram,
                &module_registry_roots,
            );
        }
        mark("manifest and partition", 0);
        let late_tir = Some(crate::tir::pipeline_cache::LateTirFacts {
            digest: final_functions.late_tir_digest(self.late_tir_context(&target_contract)),
            passes_fired,
        });
        mark("late TIR digest", final_functions.ir().functions.len());
        if timing {
            let passes_elapsed = compile_start.elapsed();
            eprintln!("MOLT_BACKEND_TIMING: IR passes took {passes_elapsed:.2?}");
        }

        Ok(NativeCodegenProgram {
            emit_resolver_here,
            app_callable_manifest,
            final_functions,
            late_tir,
        })
    }

    /// The program facts the late-TIR digest binds outside the bodies: the
    /// target plan, the module registry (initialization order and slot
    /// tables) and the program-slot bindings. Runtime-function identity is in
    /// the bodies as typed ids; the runtime ABI revision is a link input.
    fn late_tir_context(
        &self,
        target_contract: &str,
    ) -> molt_ir::content_digest::CompilationCacheKey {
        let mut context = molt_ir::content_digest::CompilationCacheKey::new(b"molt-late-tir-v1");
        context.field(b"target-plan", target_contract.as_bytes());
        for (label, facts) in [
            (
                &b"module-registry"[..],
                self.module_registry.as_ref().map(serde_json::to_vec),
            ),
            (
                &b"code-slots"[..],
                self.code_slots.as_ref().map(serde_json::to_vec),
            ),
        ] {
            if let Some(facts) = facts {
                context.field(label, &facts.expect("serializable program facts"));
            }
        }
        context
    }
}

fn detect_gpu_kernels(functions: &[FunctionIR]) {
    let mut gpu_kernel_names: Vec<String> = Vec::new();
    for func_ir in functions {
        let is_gpu = func_ir.ops.iter().any(|op| {
            matches!(
                op.kind,
                OpKind::GpuThreadId
                    | OpKind::GpuBlockId
                    | OpKind::GpuBlockDim
                    | OpKind::GpuGridDim
                    | OpKind::GpuBarrier
            )
        });
        if is_gpu {
            gpu_kernel_names.push(func_ir.name.clone());
        }
    }
    if !gpu_kernel_names.is_empty() {
        eprintln!(
            "[molt-gpu] Detected {} GPU kernel function(s): {:?}",
            gpu_kernel_names.len(),
            gpu_kernel_names
        );
    }
}

fn dump_raw_ir_if_requested(environment: &BackendEnvironment, functions: &[FunctionIR]) {
    let Some(pattern) = environment.var(BackendEnv::MOLT_DUMP_FUNC_IR).ok() else {
        return;
    };
    for func_ir in functions
        .iter()
        .filter(|func_ir| !func_ir.is_extern && func_ir.name.contains(pattern.as_str()))
    {
        let sanitized: String = func_ir
            .name
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let mut dump = String::new();
        dump.push_str(&format!(
            "// func: {} ({} ops)\n",
            func_ir.name,
            func_ir.ops.len()
        ));
        dump.push_str(&format!("// params: {:?}\n", func_ir.params));
        dump.push_str(&format!("// param_types: {:?}\n", func_ir.param_types));
        for (idx, op) in func_ir.ops.iter().enumerate() {
            dump.push_str(&format!(
                "{:4}: kind={:30} out={:20} var={:20} args={:40} val={:?} sval={:?}\n",
                idx,
                op.kind,
                op.out.as_deref().unwrap_or(""),
                op.var.as_deref().unwrap_or(""),
                op.args.as_ref().map(|a| a.join(",")).unwrap_or_default(),
                op.value,
                op.s_value
            ));
        }
        let _ = environment
            .debug_artifacts()
            .write(format!("ir/{sanitized}.txt"), dump);
    }
}

pub(super) fn dump_rewritten_tir_if_requested<'a>(
    environment: &BackendEnvironment,
    mut bodies: impl Iterator<Item = &'a crate::tir::TirFunction>,
) {
    let Ok(requested) = environment.var(BackendEnv::MOLT_DUMP_REWRITTEN_FUNC) else {
        return;
    };
    if let Some(function) = bodies.find(|function| function.name == requested) {
        let _ = std::fs::write(
            "tmp/rewritten_func_ir.txt",
            rewritten_ir_text(environment, function),
        );
    }
}

pub(super) fn rewritten_ir_text(
    environment: &BackendEnvironment,
    function: &crate::tir::TirFunction,
) -> String {
    use molt_ir::tir::op_kinds_generated::opcode_canonical_kind_table;
    if function
        .blocks()
        .flat_map(|block| &block.ops)
        .any(|op| opcode_canonical_kind_table(op.opcode).is_none())
    {
        return crate::tir::printer::print_function(function);
    }
    let ops = crate::tir::lower_to_simple::lower_to_simple_ir(environment, function);
    let mut dump = String::new();
    for (idx, op) in ops.iter().enumerate() {
        let _ = writeln!(dump, "{idx:04}: {:?}", op);
    }
    dump
}

#[cfg(test)]
mod preparation_tests {
    use super::*;
    use std::borrow::Cow;

    #[test]
    fn preparation_borrows_ordinary_bodies_and_copies_only_phi_rewrites() {
        let source = FunctionIR {
            name: "unchanged".into(),
            ops: vec![OpIR::new(OpKind::RetVoid)],
            ..FunctionIR::default()
        };
        let mut prepared = Cow::Borrowed(&source);
        preprocess_backend_tir_input(&Default::default(), &mut prepared);
        assert!(std::ptr::eq(prepared.as_ref(), &source));

        let source = FunctionIR {
            ops: serde_json::from_value(serde_json::json!([
                {"kind":"if", "args":["condition"]},
                {"kind":"else"},
                {"kind":"end_if"},
                {"kind":"phi", "args":["left", "right"], "out":"merged"},
                {"kind":"ret", "args":["merged"]}
            ]))
            .unwrap(),
            ..source
        };
        let source_bytes = serde_json::to_vec(&source).unwrap();
        let mut prepared = Cow::Borrowed(&source);
        preprocess_backend_tir_input(&Default::default(), &mut prepared);
        assert!(matches!(prepared, Cow::Owned(_)));
        assert!(prepared.ops.iter().all(|op| op.kind != OpKind::Phi));
        assert_eq!(
            prepared
                .ops
                .iter()
                .filter(|op| op.kind == OpKind::StoreVar)
                .count(),
            2
        );
        assert_eq!(serde_json::to_vec(&source).unwrap(), source_bytes);
    }
}
