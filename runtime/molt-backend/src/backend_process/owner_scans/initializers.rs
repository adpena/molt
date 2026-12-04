//! Complete source initializers for the ordinary module-body publisher.

use super::{OwnerSession, wire};
use crate::backend_process::syntax_facts::{is_sha256, text_key, write_record_bytes};
use molt_backend::source_bodies::{
    ImportHook, ModuleImportPolicy, ModuleInitializerInput, ModuleInvocation, NamedEntry,
    SourceOperationFacts, lower_module_initializer,
};
use molt_discovery::TargetMinor;
use molt_discovery::module_names::InitializerShape;
use molt_ir::addressed_program::{AddressedProgram, FunctionDigest};
use molt_ir::call_binding::PythonSignature;
use molt_ir::content_digest::bytes_to_lower_hex;
use molt_ir::deterministic_hash::HashMap;
use molt_ir::ir::validate_function_transport_execution;
use molt_ir::tir::dominators::SimpleExecutionDominance;
use molt_ir::{FunctionIR, OpIR, OpKind};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

mod symbols;

#[derive(Serialize)]
struct InitializerStore<'a> {
    index: usize,
    name: &'a str,
    value: &'a str,
    source_line: Option<i64>,
    unconditional: bool,
    producer: Option<&'a OpIR>,
}

#[derive(Serialize)]
struct InitializerDeclaration<'a> {
    signature: &'a PythonSignature,
    class_cell: bool,
}

#[derive(Serialize)]
struct InitializerAssembly<'a> {
    module_object_index: usize,
    stores: Vec<InitializerStore<'a>>,
    declarations: BTreeMap<&'a str, InitializerDeclaration<'a>>,
}

/// This destination consumes the initializer's original body, so these
/// coordinates never name a different CFG or post-assembly body.
fn initializer_assembly<'a>(
    function: &'a FunctionIR,
    namespace: &str,
    dominance: &SimpleExecutionDominance,
) -> Result<(SourceOperationFacts, InitializerAssembly<'a>), String> {
    let ops = &function.ops;
    let module_object_index = ops
        .iter()
        .position(|op| op.kind == OpKind::ModuleNew && op.out.as_deref() == Some(namespace))
        .ok_or("initializer lost its owning module object")?;
    let normal_returns: Vec<_> = ops
        .iter()
        .enumerate()
        .filter(|(index, op)| {
            op.kind == OpKind::RetVoid && !op.unwind && dominance.operation_is_reachable(*index)
        })
        .map(|(index, _)| index)
        .collect();
    let mut assembly = InitializerAssembly {
        module_object_index,
        stores: Vec::new(),
        declarations: BTreeMap::new(),
    };
    let mut facts = SourceOperationFacts::default();
    let mut definitions: HashMap<&str, &OpIR> = HashMap::default();
    for (index, op) in ops.iter().enumerate() {
        facts.observe(index, op);
        if let Some(out) = op.out.as_deref() {
            definitions.insert(out, op);
        }
        if matches!(op.kind, OpKind::FuncNew | OpKind::FuncNewClosure)
            && let Some((symbol, signature)) = op
                .s_value
                .as_deref()
                .zip(op.cold().python_signature.as_ref())
            && assembly
                .declarations
                .insert(
                    symbol,
                    InitializerDeclaration {
                        signature,
                        // Source initializer closures are admitted only for
                        // the single settled lexical __class__ cell.
                        class_cell: op.kind == OpKind::FuncNewClosure,
                    },
                )
                .is_some()
        {
            return Err(format!("initializer declares {symbol} multiple times"));
        }
        if op.kind == OpKind::ModuleSetAttr
            && let Some([receiver, name, value]) = op.args.as_deref()
            && receiver == namespace
        {
            let name = definitions
                .get(name.as_str())
                .filter(|name| name.kind == OpKind::ConstStr)
                .and_then(|name| name.s_value.as_deref())
                .ok_or("initializer store lost its canonical name")?;
            let unconditional = !normal_returns.is_empty()
                && normal_returns
                    .iter()
                    .all(|ret| dominance.operation_dominates(index, *ret));
            assembly.stores.push(InitializerStore {
                index,
                name,
                value,
                source_line: op.source_line,
                unconditional,
                producer: definitions.get(value.as_str()).copied(),
            });
        }
    }
    Ok((facts, assembly))
}

pub(super) struct HeldInitializer {
    pub(super) program: AddressedProgram,
    pub(super) authority: wire::ProgramInitializerReceipt,
}

fn publish_body(store: &Path, digest: FunctionDigest, bytes: &[u8]) -> Result<u64, String> {
    let name = digest.to_string();
    let path = store
        .join("module-bodies")
        .join(&name[..2])
        .join(format!("{name}.msgpack"));
    write_record_bytes(&path, bytes)
        .map_err(|error| format!("initializer body publication: {error}"))?;
    Ok(bytes.len() as u64)
}

/// Record the existing assembly projection over each admitted operation array.
fn project_body(
    function: &FunctionIR,
    digest: FunctionDigest,
    initializer: Option<(&str, &SimpleExecutionDominance)>,
    header: Option<serde_json::Value>,
) -> Result<wire::ProgramInitializerBody, String> {
    let count = function.ops.len();
    let encoded = if let Some((namespace, dominance)) = initializer {
        let (facts, assembly) = initializer_assembly(function, namespace, dominance)?;
        rmp_serde::to_vec_named(&(
            (0_i64, count, facts.kinds, facts.string_operands, assembly),
            header,
        ))
    } else {
        let mut facts = SourceOperationFacts::default();
        for (index, operation) in function.ops.iter().enumerate() {
            facts.observe(index, operation);
        }
        rmp_serde::to_vec_named(&((0_i64, count, facts.kinds, facts.string_operands), header))
    }
    .map_err(|error| error.to_string())?;
    Ok(wire::ProgramInitializerBody {
        digest: digest.to_string(),
        assembly: bytes_to_lower_hex(&encoded),
        wire_size: None,
    })
}

fn function_headers(
    document: &mut molt_ir::ir::BackendIrDocument,
) -> Result<Vec<serde_json::Value>, String> {
    document
        .ir
        .functions
        .iter_mut()
        .map(|function| {
            let ops = std::mem::take(&mut function.ops);
            let header = serde_json::to_value(&*function);
            function.ops = ops;
            header.map_err(|error| error.to_string())
        })
        .collect()
}

impl OwnerSession {
    pub(super) fn publish_initializers(
        &mut self,
        target: TargetMinor,
        platform: Option<&str>,
        request: Option<&wire::ProgramInitializers>,
    ) -> Result<Vec<wire::ProgramInitializerResult>, String> {
        let Some(request) = request else {
            return Ok(Vec::new());
        };
        if request.hold_for_link && !cfg!(feature = "native-backend") {
            return Err("this compiler cannot hold an initializer for linking".into());
        }
        let store = Path::new(&request.store);
        if !store.is_absolute() {
            return Err("initializer store requires an absolute path".into());
        }
        let materialize = if let Some(text) = request.materialize.as_deref() {
            let digests = FunctionDigest::parse_concatenated_hex(text)?;
            let [digest] = digests.as_slice() else {
                return Err("materialization requires one exact body digest".into());
            };
            Some(*digest)
        } else {
            None
        };
        if materialize.is_some() && (request.hold_for_link || request.modules.len() != 1) {
            return Err("materialization requires one initializer source and no link hold".into());
        }
        let mut names = BTreeSet::new();
        let mut results = Vec::with_capacity(request.modules.len());
        let mut candidates = Vec::new();
        let fixed_rows = BTreeMap::new();
        for row in &request.modules {
            let module = &row.context;
            let input = &row.source;
            if !names.insert(module.module.clone())
                || !is_sha256(&input.key)
                || !input.support_roots.is_empty()
                || input
                    .text
                    .as_ref()
                    .is_some_and(|text| text_key(text) != input.key)
            {
                return Err(format!("invalid initializer source for {}", module.module));
            }
            let Some((revision, source_parsed)) = self
                .revisions
                .acquire(target, input)
                .map_err(|error| format!("initializer source for {}: {error:?}", module.module))?
            else {
                return Err(format!("initializer source changed: {}", module.module));
            };
            let shape = revision.source.initializer_shape();
            if shape == InitializerShape::Unsupported {
                continue;
            }
            let authority = wire::ProgramInitializerReceipt {
                source_key: input.key.clone(),
                context: module.clone(),
                target_minor: target.minor(),
                target_sys_platform: platform.map(str::to_owned),
            };
            if let Some(digest) = materialize
                && let Some(held) = self.held_initializers.get(&module.module)
                && held.authority == authority
                && held.program.ships(&digest)
            {
                let bytes = held.program.encode_compiler_body(&digest)?;
                results.push(wire::ProgramInitializerResult {
                    publication: authority,
                    bodies: vec![wire::ProgramInitializerBody {
                        digest: digest.to_string(),
                        assembly: String::new(),
                        wire_size: Some(publish_body(store, digest, &bytes)?),
                    }],
                    source_parsed,
                });
                continue;
            }
            let invocation = match module.mode {
                wire::ProgramInitializerMode::Script => ModuleInvocation::Script,
                mode => ModuleInvocation::Named {
                    spec_name: &module.module,
                    package_directory: module.package_directory.as_deref(),
                    entry: match mode {
                        wire::ProgramInitializerMode::Imported => NamedEntry::Imported,
                        wire::ProgramInitializerMode::Main => NamedEntry::Main,
                        wire::ProgramInitializerMode::MainUnlessSpawning => {
                            NamedEntry::MainUnlessSpawning
                        }
                        wire::ProgramInitializerMode::Script => unreachable!(),
                    },
                },
            };
            let Some(symbols) = symbols::reserve(revision.source.tree(), &module.function_prefix)
            else {
                continue;
            };
            let code_symbols = symbols
                .iter()
                .map(|(site, symbol)| (*site, symbol.as_str()))
                .collect();
            // Ordered source can run arbitrary import hooks and frame writers
            // before reaching the next statement. Use the live protocol until
            // the corresponding program proof is available to this owner.
            let imports = ModuleImportPolicy {
                fixed_rows: &fixed_rows,
                hook: ImportHook::ObserveFrame,
            };
            let frame_locals_may_be_written = shape == InitializerShape::Ordered;
            let Ok(initializer) = lower_module_initializer(
                &revision.source,
                ModuleInitializerInput {
                    module: &module.module,
                    symbol: &module.symbol,
                    filename: &module.filename,
                    invocation,
                    code_symbols: &code_symbols,
                    imports,
                    global_layout: &module.global_layout,
                    frame_locals_may_be_written,
                },
            ) else {
                continue;
            };
            let namespace = initializer.namespace.clone();
            let mut document = initializer
                .into_document(imports, &module.global_layout, frame_locals_may_be_written)
                .map_err(|error| {
                    format!("initializer publication for {}: {error:?}", module.module)
                })?;
            let mut headers = if request.hold_for_link {
                function_headers(&mut document)?
            } else {
                Vec::new()
            }
            .into_iter();
            let project = |function: &FunctionIR,
                           digest: FunctionDigest,
                           dominance: Option<&SimpleExecutionDominance>,
                           header| {
                let initializer = if function.name == module.symbol {
                    Some((
                        namespace.as_str(),
                        dominance.ok_or("initializer lost its local execution frame")?,
                    ))
                } else {
                    None
                };
                project_body(function, digest, initializer, header)
            };
            let (program, bodies) = if request.hold_for_link {
                let (program, bodies) =
                    AddressedProgram::from_compiler_document_projected(document, |f, d, dom| {
                        project(f, d, dom, headers.next())
                    })?;
                (Some(program), bodies)
            } else {
                let mut bodies = Vec::with_capacity(document.ir.functions.len());
                for function in &document.ir.functions {
                    let dominance = validate_function_transport_execution(function)?;
                    let bytes =
                        rmp_serde::to_vec_named(function).map_err(|error| error.to_string())?;
                    let digest = FunctionDigest::of_body(&bytes);
                    let body = if let Some(required) = materialize {
                        if required != digest {
                            continue;
                        }
                        wire::ProgramInitializerBody {
                            digest: digest.to_string(),
                            assembly: String::new(),
                            wire_size: None,
                        }
                    } else {
                        project(function, digest, dominance.as_ref(), None)?
                    };
                    bodies.push(wire::ProgramInitializerBody {
                        wire_size: Some(publish_body(store, digest, &bytes)?),
                        ..body
                    });
                }
                if materialize.is_some() && bodies.is_empty() {
                    return Err("requested body no longer belongs to the exact module".into());
                }
                (None, bodies)
            };
            if let Some(program) = program {
                candidates.push(HeldInitializer {
                    program,
                    authority: authority.clone(),
                });
            }
            results.push(wire::ProgramInitializerResult {
                publication: authority,
                bodies,
                source_parsed,
            });
        }
        if request.hold_for_link {
            self.replace_initializers(&names, candidates)?;
        }
        Ok(results)
    }
}

#[cfg(all(test, feature = "native-backend"))]
mod tests {
    use super::*;

    fn initializer(module: &str, source: &str) -> wire::ProgramInitializer {
        wire::ProgramInitializer {
            source: wire::SyntaxFactsSource {
                key: text_key(source),
                path: None,
                text: Some(source.to_owned()),
                package: None,
                support_roots: Vec::new(),
            },
            context: wire::ProgramInitializerContext {
                module: module.to_owned(),
                symbol: format!("pyinit.{module}"),
                function_prefix: format!("py.{module}."),
                filename: format!("{module}.py"),
                mode: wire::ProgramInitializerMode::Imported,
                package_directory: None,
                global_layout: vec!["value".to_owned()],
            },
        }
    }

    #[test]
    fn a_rejected_initializer_batch_leaves_the_published_revision_available() {
        let mut owners = OwnerSession::default();
        let mut request = wire::ProgramRevisionRequest {
            operation: 1,
            revision: 1,
            previous: None,
            target_minor: 15,
            target_sys_platform: None,
            changed: Vec::new(),
            withdrawn: Vec::new(),
            entries: Vec::new(),
            projections: None,
            splices: None,
            initializers: Some(wire::ProgramInitializers {
                store: std::env::temp_dir().to_str().unwrap().to_owned(),
                modules: vec![initializer("provider", "value = 7\n")],
                hold_for_link: true,
                materialize: None,
            }),
        };
        let prior = owners.settle_program(&request).unwrap();
        let previous_digest =
            FunctionDigest::parse_concatenated_hex(&prior.initializers[0].bodies[0].digest)
                .unwrap()[0];

        let mut invalid = initializer("invalid", "value = 9\n");
        invalid.source.key.clear();
        request.revision = 2;
        request.previous = Some(1);
        request.initializers.as_mut().unwrap().modules =
            vec![initializer("provider", "value = 8\n"), invalid];
        assert!(matches!(
            owners.settle_program(&request),
            Err(error) if error == "invalid initializer source for invalid"
        ));
        assert!(owners.holds_initializer(&previous_digest));

        request.initializers.as_mut().unwrap().modules.pop();
        let replacement = owners.settle_program(&request).unwrap();
        let replaced_digest =
            FunctionDigest::parse_concatenated_hex(&replacement.initializers[0].bodies[0].digest)
                .unwrap()[0];
        assert_ne!(previous_digest, replaced_digest);
        assert!(!owners.holds_initializer(&previous_digest));
        assert!(owners.holds_initializer(&replaced_digest));

        request.revision = 3;
        request.previous = Some(2);
        request.initializers.as_mut().unwrap().modules =
            vec![initializer("provider", "if False:\n    pass\n")];
        let withdrawal = owners.settle_program(&request).unwrap();
        assert!(withdrawal.initializers.is_empty());
        assert!(!owners.holds_initializer(&replaced_digest));
    }
}
