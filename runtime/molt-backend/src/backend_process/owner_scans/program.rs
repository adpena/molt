//! One admitted source revision and its held program for all requested outputs.
use super::*;
use crate::backend_process::syntax_facts::source_key;
use molt_discovery::closed_world::program::{
    DemandOwner, ModuleId, ProgramModule, ProgramScanCache,
};
use molt_discovery::namespace_graph::NamespacePremise;
use std::sync::Arc;

#[derive(PartialEq, Eq)]
struct SourceAnalysis {
    context: Option<String>,
    canonical_imports: bool,
    native_class_preparation: bool,
    premise: Arc<wire::OwnerScanPremise>,
}

struct Input {
    id: ModuleId,
    name: String,
    key: String,
    source: Arc<ProgramSource>,
    resolver_context: Option<String>,
    package: bool,
    analysis: SourceAnalysis,
    callback: CallbackWritable,
    premise: NamespacePremise,
    normal_none_intrinsics: Bits<4>,
    namespace: Arc<OwnerNamespace>,
}

#[cfg(all(feature = "filesystem-discovery", any(unix, windows)))]
mod filesystem;
#[cfg(all(feature = "filesystem-discovery", any(unix, windows)))]
pub(super) use filesystem::FilesystemState;

impl Input {
    fn builtin_inputs(&self) -> builtin_bindings::ModuleInputs<'_> {
        builtin_bindings::ModuleInputs {
            name: &self.name,
            table: self.source.table(),
            own_writes: self.namespace.own_writes.as_deref(),
            foreign_writes: self.premise.foreign_writes.as_deref(),
            code_rebinding: self.premise.code_rebinding,
            members: self.premise.member_writes,
            initializer_builtin_writes: self.namespace.initializer_builtin_writes,
            writes: &self.namespace.builtin_writes,
        }
    }

    fn module<'a>(&'a self, policy: &'a UnitPolicy<'a>) -> ProgramModule<'a, 'a> {
        ProgramModule {
            name: &self.name,
            source: &self.source,
            context: ModuleContext {
                module_name: self.analysis.context.as_deref(),
                is_package: self.package,
            },
            policy,
            opaque_activation_sources: self.premise.opaque_activation_sources.as_deref(),
        }
    }

    fn policy<'a>(&'a self, target: TargetMinor, platform: Option<&'a str>) -> UnitPolicy<'a> {
        UnitPolicy {
            callback: &self.callback,
            canonical_imports: self.analysis.canonical_imports,
            noncanonical_imports: &self.premise.noncanonical_imports,
            callback_member_writes: self.premise.member_writes,
            entry_invalid_members: self.premise.entry_member_writes,
            normal_none_intrinsics: self.normal_none_intrinsics,
            foreign_writes_builtins: self.premise.foreign_writes.as_ref().is_some_and(|names| {
                names
                    .iter()
                    .any(|name| name.as_ref() == molt_discovery::module_names::MODULE_BUILTINS)
            }),
            target_minor: target.minor(),
            target_sys_platform: platform,
            native_class_preparation: self.analysis.native_class_preparation,
            activation_arguments: &[],
            code_rebinding: if self.premise.code_rebinding {
                CodeRebinding::Possible {
                    opaque_activation_sources: self.premise.opaque_activation_sources.as_deref(),
                }
            } else {
                CodeRebinding::Closed
            },
        }
    }
}

#[derive(Default)]
pub(super) struct ProgramState {
    revision: Option<u64>,
    target: Option<(TargetMinor, Option<String>)>,
    cache: ProgramScanCache,
    #[cfg(all(feature = "filesystem-discovery", any(unix, windows)))]
    staged_filesystem: Option<filesystem::StagedFilesystemRevision>,
}

enum SourceInputError {
    Unavailable(String),
    Refused(ProgramSourceRefusal),
}

struct ProgramBinding<'a> {
    name: &'a str,
    resolver_context: Option<&'a str>,
    package: Option<&'a str>,
    is_package: bool,
    analysis: SourceAnalysis,
}

impl From<String> for SourceInputError {
    fn from(message: String) -> Self {
        Self::Unavailable(message)
    }
}

impl From<&str> for SourceInputError {
    fn from(message: &str) -> Self {
        Self::Unavailable(message.into())
    }
}

impl SourceInputError {
    fn into_message(self, name: &str) -> String {
        match self {
            Self::Refused(error) => format!("source admission for {name}: {error:?}"),
            Self::Unavailable(message) => message,
        }
    }
}

impl OwnerSession {
    /// The output writer calls this to write a program's output. For a held
    /// filesystem revision, every source and provider is checked to be
    /// current before `write` runs, and the graph becomes the accepted one
    /// only after `write` succeeds.
    #[cfg(feature = "native-backend")]
    pub(in crate::backend_process) fn publish_program_output<T>(
        &mut self,
        write: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        #[cfg(all(feature = "filesystem-discovery", any(unix, windows)))]
        if let Some(staged) = self.program.staged_filesystem.take() {
            return self.publish_filesystem_revision(staged, |fence| fence.commit(write));
        }
        write()
    }

    /// Body production for a filesystem revision reads its held source. A
    /// compatibility client cannot substitute text or a different revision.
    pub(super) fn held_filesystem_source(
        &self,
        module: &str,
        input: &wire::SyntaxFactsSource,
        target: TargetMinor,
    ) -> Result<Option<super::LoweringSource>, String> {
        #[cfg(all(feature = "filesystem-discovery", any(unix, windows)))]
        {
            if let Some(graph) = &self.program.staged_filesystem {
                return graph
                    .sources
                    .source_for_lowering(module, input, target)
                    .map(Some);
            }
        }
        let _ = (module, input, target);
        Ok(None)
    }

    fn bind_program_input(
        binding: ProgramBinding<'_>,
        target: TargetMinor,
        id: ModuleId,
        revision: &mut SourceRevision,
    ) -> Result<Arc<Input>, SourceInputError> {
        let namespace = revision.namespace(binding.package, target);
        let names = |xs: &[String]| {
            xs.iter()
                .map(|s| Box::<str>::from(s.as_str()))
                .collect::<Vec<_>>()
        };
        let premise = &binding.analysis.premise;
        let members = |xs: &[u64]| {
            xs.try_into()
                .map(Bits::<3>)
                .map_err(|_| "invalid member mask in source revision")
        };
        let foreign = premise.foreign_writes.as_deref().map(names);
        let callback = CallbackWritable::from_spelled_premise(
            &revision.source.table().names,
            foreign.as_deref(),
            premise.foreign_universe.as_deref().map(names).as_deref(),
            namespace.own_writes.as_deref(),
        );
        let opaque = premise
            .opaque_activation_sources
            .as_ref()
            .map(|rows| {
                rows.iter()
                    .map(|k| activation_key(k).ok_or("invalid activation source kind"))
                    .collect::<Result<Vec<_>, _>>()
            })
            .transpose()?;
        Ok(Arc::new(Input {
            id,
            name: binding.name.to_owned(),
            key: revision.digest.clone(),
            source: Arc::clone(&revision.source),
            resolver_context: binding.resolver_context.map(str::to_owned),
            package: binding.is_package,
            callback,
            normal_none_intrinsics: normal_none_intrinsics(premise)?,
            premise: NamespacePremise {
                foreign_writes: foreign,
                noncanonical_imports: premise.noncanonical_imports.clone(),
                code_rebinding: premise.code_rebinding,
                opaque_activation_sources: opaque,
                entry_member_writes: members(&premise.entry_member_writes)?,
                member_writes: members(&premise.member_writes)?,
                namespace_reflected: false,
                escape_writes: Vec::new(),
                instance_class_writer: None,
                cell_writer: None,
                frame_locals_writer: None,
            },
            analysis: binding.analysis,
            namespace,
        }))
    }

    pub(in crate::backend_process) fn settle_program(
        &mut self,
        request: &wire::ProgramRevisionRequest,
    ) -> Result<wire::ProgramRevisionResponse, String> {
        let target =
            TargetMinor::from_minor(request.target_minor).ok_or("unsupported discovery target")?;
        if let Some(input) = &request.filesystem {
            #[cfg(all(feature = "filesystem-discovery", any(unix, windows)))]
            return self.stage_filesystem_input(request, input, target);
            #[cfg(not(all(feature = "filesystem-discovery", any(unix, windows))))]
            {
                let _ = input;
                return Err("this compiler does not provide filesystem discovery".into());
            }
        }
        #[cfg(all(feature = "filesystem-discovery", any(unix, windows)))]
        self.check_filesystem_consumer(request)?;
        if self.operation != Some(request.operation) {
            if request.previous.is_some() {
                return Err("unknown program operation".into());
            }
            let mut fresh = Self::default();
            fresh.begin(request.operation);
            let response = fresh.settle_program(request)?;
            *self = fresh;
            return Ok(response);
        }
        let policy = (target, request.target_sys_platform.clone());
        if self
            .program
            .target
            .as_ref()
            .is_some_and(|prior| *prior != policy)
        {
            return Err("target changed within a program operation".into());
        }
        let current = self.program.revision;
        if request.previous != current
            || current.is_some_and(|old| request.revision < old)
            || request.revision == 0
        {
            return Err("stale program revision".into());
        }
        if request.initializers.is_none()
            && request.callables.is_none()
            && request.application_entries.is_none()
        {
            return Err("missing program publication".into());
        }
        if request.callables.is_some()
            && (request.initializers.is_some() || request.application_entries.is_some())
        {
            return Err("callable publication follows initializer selection".into());
        }
        if request.application_entries.is_some() && request.initializers.is_some() {
            return Err(
                "application entries require the completed source initializer request".into(),
            );
        }
        let callables = self.publish_callables(target, request.callables.as_ref())?;
        let initializers = self.publish_initializers(
            target,
            request.target_sys_platform.as_deref(),
            request.initializers.as_ref(),
        )?;
        let application_entries =
            self.publish_application_entries(request.application_entries.as_ref(), target)?;
        self.program.target = Some(policy);
        self.program.revision = Some(request.revision);
        Ok(wire::ProgramRevisionResponse {
            revision: request.revision,
            initializers,
            callables,
            application_entries,
            lowering: None,
            filesystem: None,
        })
    }
}

fn reached_bodies<'a>(
    module: &'a molt_discovery::closed_world::program::ModuleDiscovery,
    input: &'a Input,
) -> impl Iterator<Item = DemandOwner> + 'a {
    let tree = input.source.tree();
    module.demanded.keys().cloned().chain(
        module
            .owners
            .keys()
            .copied()
            .chain(module.contextual_calls.values().map(|c| c.definition))
            .map(move |node| DemandOwner {
                source: tree.source_key(node),
                arguments: Vec::new(),
            }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn syntax_admission_keeps_native_support_separate_from_the_full_source() {
        let mut owners = OwnerSession::default();
        let text = concat!(
            "import kept\nimport dropped\nimport ns.extension\n",
            "def keep(): return kept.value, ns.extension.value\n",
            "def discard(): return dropped.value\n",
        );
        let full = wire::SyntaxFactsSource {
            key: text_key(text),
            path: None,
            text: Some(text.into()),
            package: None,
            support_roots: Vec::new(),
        };
        let mut sliced = full.clone();
        sliced.support_roots = vec!["keep".into()];
        crate::backend_process::syntax_facts::serve_syntax_facts(
            &wire::SyntaxFactsRequest {
                operation: Some(1),
                target_minor: 15,
                store: None,
                sources: vec![sliced.clone()],
            },
            &mut owners,
        )
        .unwrap();
        let (resident, parsed) = owners
            .revisions
            .acquire(TargetMinor::Py315, &sliced)
            .unwrap()
            .unwrap();
        assert!(
            !parsed,
            "the syntax wave already admitted this support selection"
        );
        let sliced_program = Arc::clone(&resident.source);
        let (resident, parsed) = owners
            .revisions
            .acquire(TargetMinor::Py315, &full)
            .unwrap()
            .unwrap();
        assert!(
            parsed,
            "a support selection cannot answer for the complete module"
        );
        assert!(!Arc::ptr_eq(&sliced_program, &resident.source));
    }
}
