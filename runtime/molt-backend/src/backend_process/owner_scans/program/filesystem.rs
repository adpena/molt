//! Resident execution discovery stages, using the hosted filesystem resolver.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::marker::PhantomData;
mod namespace;
mod native_support;
use molt_discovery::closed_world::scan::LoweringImportRequirement;
use molt_discovery::namespace_graph::ImportRedirects;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use molt_discovery::TargetMinor;
use molt_discovery::closed_world::program::{
    CodegenRefusal, LoweringPlan, LoweringStage, ModuleId, ProgramCatalog, ProgramLeafKind,
    ProgramProviderReads, SettledProgram, SourceAdmission, import_ancestors,
};
use molt_discovery::filesystem::{
    FileEntry, FilesystemProvider, FilesystemResolver, ModuleEntry, ModuleName, PlannedSearch,
    SearchExtent, SearchPlan,
};
use molt_ir::content_digest::{CompilationCacheKey, bytes_to_lower_hex};
use molt_ir::deterministic_hash::HashSet;
use molt_source_capture::SourceCapture;

use crate::backend_process::syntax_facts::CapturedSource;

use super::{
    Input, OwnerSession, ProgramBinding, ProgramSourceRefusal, SourceAnalysis, SourceInputError,
    SourceView, builtin_bindings, reached_bodies, source_key, wire,
};

/// The provider reads and byte observations that gave the settled program
/// its imports. Keep this staged until the build-input owner admits them.
pub(super) struct DiscoveredSources {
    program: Arc<SettledProgram>,
    redirects: ImportRedirects,
    lowering: Option<Arc<LoweringPlan>>,
    sources: BTreeMap<String, AdmittedSource>,
    refused: BTreeMap<String, RefusedProvider>,
    namespaces: BTreeMap<String, (ModuleId, Vec<PathBuf>)>,
    native_artifacts: BTreeMap<String, (ModuleId, Option<[u8; 32]>)>,
    support_roots: BTreeMap<SupportRole, BTreeSet<ModuleId>>,
    providers: ProgramProviderReads,
    resolved: BTreeMap<Box<str>, ProviderSelection>,
    sdk_root: Option<PathBuf>,
    stdlib_source_root: Option<PathBuf>,
    cwd: PathBuf,
    target: TargetMinor,
    diagnostic_authority: [u8; 32],
    search: SearchPlan,
    entry_names: Vec<String>,
    entry_modules: Vec<(ModuleName, ModuleEntry)>,
    entry_files: Vec<(PathBuf, FileEntry)>,
    context: String,
    next_slot: usize,
    #[cfg(test)]
    settling_passes: usize,
    #[cfg(test)]
    lowering_plans: usize,
}

impl DiscoveredSources {
    pub(super) fn source_for_lowering(
        &self,
        module: &str,
        input: &wire::SyntaxFactsSource,
        target: TargetMinor,
    ) -> Result<super::super::LoweringSource, String> {
        let selected = self
            .sources
            .get(module)
            .ok_or_else(|| format!("body request names an unadmitted module: {module}"))?;
        if target != self.target
            || selected.input.key != input.key
            || input.text.is_some()
            || !self
                .lowering
                .as_ref()
                .is_some_and(|plan| plan.dependencies.contains_key(&selected.input.id))
            || input
                .path
                .as_deref()
                .is_some_and(|path| selected.capture.path() != Path::new(path))
            || input.package.as_deref()
                != if selected.input.package {
                    Some(module)
                } else {
                    module.rsplit_once('.').map(|(package, _)| package)
                }
        {
            return Err(format!(
                "body request does not match held source for {module}"
            ));
        }
        Ok(super::super::LoweringSource {
            source: selected.input.source.clone(),
            namespace: selected.input.namespace.clone(),
            parsed: false,
        })
    }

    /// Project the held graph for the caller: one wire slot per module, in
    /// name order, with locations against the request's root table.
    fn selection(
        &self,
        roots: &RootTable,
        selectors: &[wire::ProgramEntrySelector],
    ) -> Result<wire::ProgramFilesystemResult, String> {
        let plan = self
            .lowering
            .as_deref()
            .ok_or("filesystem revision did not settle a lowering plan")?;
        let mut rows = BTreeMap::new();
        for source in self
            .sources
            .values()
            .filter(|source| plan.dependencies.contains_key(&source.input.id))
        {
            let mut row = roots.source_location(source.capture.path(), source.input.package)?;
            row.raw_sha256 = Some(source.capture.sha256().to_vec());
            row.syntax_sha256 = Some(hex_digest(&source.input.key)?.to_vec());
            row.premise = Some(namespace::wire_premise(
                &source.input.premise,
                self.program.demand().receivers.get(&source.input.id),
            ));
            rows.insert(source.input.name.as_str(), row);
        }
        for (name, (_, portions)) in &self.namespaces {
            rows.insert(name.as_str(), roots.namespace_location(portions)?);
        }
        for (name, (_, digest)) in &self.native_artifacts {
            rows.insert(name.as_str(), native_location(*digest));
        }
        for (name, provider) in &self.refused {
            let (diagnostic, codegen_refusal) = match provider.diagnostic.as_ref() {
                SourceDiagnostic::Syntax(error) => (Some(error.into()), None),
                SourceDiagnostic::Codegen(error) => (None, Some(error.into())),
            };
            rows.insert(
                name.as_str(),
                wire::ProgramFilesystemModule {
                    diagnostic,
                    codegen_refusal,
                    kind: wire::ProgramModuleKind::Source,
                    location: Some(roots.locate(provider.capture.path())?),
                    raw_sha256: Some(provider.capture.sha256().to_vec()),
                    syntax_sha256: None,
                    portions: Vec::new(),
                    premise: None,
                    provider: Some(wire::ProgramProviderKind::RefusedSource),
                },
            );
        }
        let slot = |name: &str| -> Result<u32, String> {
            rows.keys()
                .position(|row| *row == name)
                .and_then(|index| u32::try_from(index).ok())
                .ok_or_else(|| format!("entry {name} has no module row"))
        };
        if selectors.len() != self.entry_names.len() {
            return Err("filesystem entries do not match their selectors".into());
        }
        let entries = selectors
            .iter()
            .zip(&self.entry_names)
            .map(|(selector, name)| {
                // CPython puts the script's directory first on sys.path for a
                // file, and the working directory for a module.
                let first = match selector.kind {
                    wire::ProgramEntrySelectorKind::File => self
                        .sources
                        .get(name)
                        .and_then(|source| source.capture.path().parent())
                        .map(Path::to_path_buf),
                    wire::ProgramEntrySelectorKind::Module => self.cwd.canonicalize().ok(),
                    wire::ProgramEntrySelectorKind::Provider => {
                        return Err("a provider lookup cannot publish an entry".into());
                    }
                };
                Ok(wire::ProgramEntryResolution {
                    module: Some(slot(name)?),
                    path_root: first.and_then(|directory| roots.index_of(&directory)),
                    refusal: None,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let names: BTreeMap<ModuleId, &str> = self
            .sources
            .iter()
            .map(|(name, source)| (source.input.id, name.as_str()))
            .collect();
        let support = self
            .support_roots
            .iter()
            .map(|(&role, slots)| {
                Ok(wire::ProgramSupportRoots {
                    role: role.into(),
                    modules: slots
                        .iter()
                        .map(|slot| {
                            names
                                .get(slot)
                                .map(|name| (*name).to_owned())
                                .ok_or("support root without an admitted source")
                        })
                        .collect::<Result<_, _>>()?,
                })
            })
            .collect::<Result<_, String>>()?;
        Ok(wire::ProgramFilesystemResult {
            support,
            rejected_entry: None,
            undiagnosed: Vec::new(),
            module_names: rows.keys().map(|name| (*name).to_owned()).collect(),
            modules: rows.into_values().collect(),
            import_redirects: namespace::wire_redirects(&self.redirects),
            entries,
            refusals: Vec::new(),
        })
    }

    /// Fence this generation's sources and providers before publication, for
    /// cold and edited builds alike. A previous build record only proves a
    /// reusable input and cannot validate a changed source as current.
    pub(super) fn validate(&self) -> Result<(), String> {
        self.validate_providers()?;
        if let Some(root) = &self.sdk_root {
            for (_, portions) in self.namespaces.values() {
                for path in portions.iter().filter(|path| path.starts_with(root)) {
                    validate_sdk_directory(root, path)?;
                }
            }
        }
        for source in self
            .sources
            .values()
            .map(|source| &source.capture)
            .chain(self.refused.values().map(|provider| &provider.capture))
        {
            if !source.is_current() {
                return Err(format!(
                    "source changed during build: {}",
                    source.path().display()
                ));
            }
        }
        Ok(())
    }

    /// Project only for a caller that still consumes names and wire source
    /// keys. Native lowering can read the held typed plan directly.
    pub(super) fn lowering_projection(&self) -> Option<wire::ProgramLoweringPlan> {
        let plan = self.lowering.as_deref()?;
        let names = self
            .sources
            .iter()
            .map(|(name, source)| (source.input.id, name.as_str()))
            .chain(
                self.refused
                    .iter()
                    .map(|(name, provider)| (provider.id, name.as_str())),
            )
            .chain(
                self.namespaces
                    .iter()
                    .map(|(name, (id, _))| (*id, name.as_str())),
            )
            .chain(
                self.native_artifacts
                    .iter()
                    .map(|(name, (id, _))| (*id, name.as_str())),
            )
            .collect::<BTreeMap<_, _>>();
        // A writer can be outside the set selected for lowering.
        let admitted = self
            .sources
            .values()
            .map(|source| source.input.builtin_inputs())
            .collect::<Vec<_>>();
        let name = |id| names[&id];
        let mut read = BTreeMap::<ModuleId, BTreeSet<_>>::new();
        let demand = self.program.demand();
        for &(provider, key) in &demand.read_callables {
            read.entry(provider).or_default().insert(key);
        }
        let mut closure_names = Vec::new();
        let mut closures = Vec::new();
        let mut closure_of = BTreeMap::new();
        let schedule = plan.schedule();
        {
            let mut slots = BTreeMap::new();
            for stage in schedule.stages() {
                let (members, width) = match stage {
                    LoweringStage::Independent(members) => (members, 1),
                    LoweringStage::Cycle(members) => (members, members.len()),
                };
                for component in members.chunks(width) {
                    let slot = u32::try_from(closures.len()).expect("wire closure capacity");
                    closure_of.extend(component.iter().map(|&id| (id, slot)));
                    let modules = schedule
                        .closure(component[0])
                        .expect("scheduled component")
                        .iter()
                        .map(|&id| {
                            *slots.entry(id).or_insert_with(|| {
                                let slot = u32::try_from(closure_names.len())
                                    .expect("wire module capacity");
                                closure_names.push(name(id).to_owned());
                                slot
                            })
                        })
                        .collect();
                    closures.push(wire::ProgramLoweringClosure { modules });
                }
            }
        }
        let mut modules: Vec<_> = plan
            .dependencies
            .iter()
            .map(|(&id, providers)| {
                let module = name(id);
                let admitted_source = &self.sources[module];
                let source = &admitted_source.input;
                let mut keys = read.remove(&id).unwrap_or_default();
                if let Some(found) = demand.modules.get(&id) {
                    keys.extend(reached_bodies(found, source).map(|owner| owner.source));
                }
                let mut dependencies: Vec<_> = providers
                    .iter()
                    .map(|&provider| name(provider).to_owned())
                    .collect();
                dependencies.sort_unstable();
                let (builtins, builtin_refusals) =
                    builtin_bindings::lowering_fields(&source.builtin_inputs(), &admitted);
                wire::ProgramLoweringModule {
                    name: module.into(),
                    own_names: source
                        .namespace
                        .own_writes
                        .as_ref()
                        .map(|writes| writes.iter().map(ToString::to_string).collect()),
                    own_namespace_line: source.namespace.own_namespace_line,
                    support_roots: admitted_source.view.support_roots.clone(),
                    demanded_callables: keys.into_iter().map(source_key).collect(),
                    source_key: source.key.clone(),
                    resolver_context: source.resolver_context.clone(),
                    dependencies,
                    closure: closure_of.get(&id).copied(),
                    open_imports: plan
                        .open_imports
                        .get(&id)
                        .into_iter()
                        .flatten()
                        .map(|obligation| wire::ProgramLoweringImport {
                            source: source_key(obligation.source),
                            requirement: match obligation.requirement {
                                LoweringImportRequirement::ResolveAtRuntime => {
                                    wire::ProgramLoweringImportRequirement::ResolveAtRuntime
                                }
                                LoweringImportRequirement::ExecuteRuntimeProtocol => {
                                    wire::ProgramLoweringImportRequirement::ExecuteRuntimeProtocol
                                }
                                LoweringImportRequirement::ReadStarExports => {
                                    wire::ProgramLoweringImportRequirement::ReadStarExports
                                }
                            },
                            candidates: obligation.candidates.clone(),
                        })
                        .collect(),
                    provider_queries: plan
                        .provider_queries
                        .get(&id)
                        .into_iter()
                        .flatten()
                        .map(|candidate| candidate.to_string())
                        .collect(),
                    builtins,
                    builtin_refusals,
                }
            })
            .collect();
        modules.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        let stages = schedule
            .stages()
            .iter()
            .map(|stage| {
                let (members, cycle) = match stage {
                    LoweringStage::Cycle(members) => (members, true),
                    LoweringStage::Independent(members) => (members, false),
                };
                wire::ProgramLoweringStage {
                    modules: members
                        .iter()
                        .map(|&module| name(module).to_owned())
                        .collect(),
                    cycle,
                }
            })
            .collect();
        Some(wire::ProgramLoweringPlan {
            modules,
            stages,
            closure_names,
            closures,
        })
    }

    fn validate_providers(&self) -> Result<(), String> {
        let mut fresh =
            FilesystemResolver::new(&self.cwd, self.target).map_err(|error| error.to_string())?;
        let search = fresh.search_plan(&self.search);
        validate_module_entries(&search, &self.entry_modules)?;
        for (selector, admitted) in &self.entry_files {
            validate_file_entry(
                &self.search,
                &self.cwd,
                self.stdlib_source_root.as_deref(),
                selector,
                admitted,
            )?;
        }
        for (name, before) in &self.resolved {
            if matches!(
                before,
                ProviderSelection::Catalog(
                    SourceAdmission::RuntimeOnly
                        | SourceAdmission::PolicyExcluded
                        | SourceAdmission::Leaf(_, ProgramLeafKind::NativeArtifact)
                )
            ) {
                continue; // Their authority is already admitted as a build input.
            }
            let now = search.resolve(name).map_err(|error| error.to_string())?;
            let same = match (before, now) {
                (
                    ProviderSelection::Catalog(SourceAdmission::ObservedAbsent),
                    FilesystemProvider::Absent,
                ) => true,
                (
                    ProviderSelection::ExcludedSource {
                        file: selected,
                        is_package: was_package,
                        ..
                    },
                    FilesystemProvider::Source { file, is_package },
                ) => *selected == file && *was_package == is_package,
                (
                    ProviderSelection::Catalog(SourceAdmission::Leaf(
                        _,
                        ProgramLeafKind::Namespace,
                    )),
                    FilesystemProvider::Namespace(paths),
                ) => self
                    .namespaces
                    .get(name.as_ref())
                    .is_some_and(|(_, before)| *before == paths),
                (
                    ProviderSelection::Catalog(SourceAdmission::Leaf(
                        _,
                        ProgramLeafKind::RefusedSource,
                    )),
                    FilesystemProvider::Source { file, is_package },
                ) => self.refused.get(name.as_ref()).is_some_and(|provider| {
                    provider.is_package == is_package && provider.capture.path() == file
                }),
                (
                    ProviderSelection::Catalog(SourceAdmission::Admitted(_)),
                    FilesystemProvider::Source { file, is_package },
                ) => self.sources.get(name.as_ref()).is_some_and(|source| {
                    source.input.package == is_package && source.capture.path() == file
                }),
                _ => false,
            };
            if !same {
                return Err(format!("filesystem provider changed during build: {name}"));
            }
        }
        Ok(())
    }
}

fn validate_file_entry(
    search: &SearchPlan,
    cwd: &Path,
    stdlib_root: Option<&Path>,
    selector: &Path,
    admitted: &FileEntry,
) -> Result<(), String> {
    let current = search
        .file_entry(cwd, selector, stdlib_root)
        .map_err(|error| error.to_string())?;
    if current != *admitted {
        return Err(format!(
            "entry file changed during build: {}",
            selector.display()
        ));
    }
    Ok(())
}

fn validate_module_entries(
    search: &PlannedSearch<'_>,
    entries: &[(ModuleName, ModuleEntry)],
) -> Result<(), String> {
    for (request, admitted) in entries {
        let current = search
            .module_entry(request)
            .map_err(|error| error.to_string())?;
        if current.as_ref() != Some(admitted) {
            return Err(format!("entry module changed during build: {request}"));
        }
    }
    Ok(())
}

struct AdmittedSource {
    input: Arc<Input>,
    capture: Arc<SourceCapture>,
    view: SourceAcquisition,
    codec_authority: Option<[u8; 32]>,
}

#[derive(Clone, PartialEq, Eq)]
struct SourceAcquisition {
    logical_filename: Option<PathBuf>,
    support_roots: Vec<String>,
}

#[derive(Clone)]
struct RefusedProvider {
    id: ModuleId,
    is_package: bool,
    capture: Arc<SourceCapture>,
    view: SourceAcquisition,
    diagnostic: Arc<SourceDiagnostic>,
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum SourceDiagnostic {
    Syntax(SyntaxDiagnostic),
    Codegen(CodegenRefusal),
}

/// The driver names a refused generation by its physical file; the path its
/// code reports is the driver's projection of that path.
fn refused_row(
    module: &str,
    capture: &SourceCapture,
    diagnostic: &SourceDiagnostic,
) -> Result<wire::ProgramRefusedSource, String> {
    let (diagnostic, codegen_refusal) = match diagnostic {
        SourceDiagnostic::Syntax(diagnostic) => (Some(diagnostic.into()), None),
        SourceDiagnostic::Codegen(refusal) => (None, Some(refusal.into())),
    };
    Ok(wire::ProgramRefusedSource {
        module: module.to_owned(),
        path: capture
            .path()
            .to_str()
            .ok_or("non-UTF-8 refused source path")?
            .to_owned(),
        raw_digest: bytes_to_lower_hex(capture.sha256()),
        diagnostic,
        codegen_refusal,
    })
}

impl From<&SyntaxDiagnostic> for wire::ProgramSyntaxDiagnostic {
    fn from(diagnostic: &SyntaxDiagnostic) -> Self {
        use wire::ProgramSyntaxAttribute as A;
        let (message, location) = match &diagnostic.args {
            SyntaxErrorArgs::Message(message) => (message, None),
            SyntaxErrorArgs::Located {
                message,
                location,
                end,
            } => (
                message,
                Some(wire::ProgramSyntaxLocation {
                    filename: location.filename.clone(),
                    lineno: location.lineno,
                    offset: location.offset,
                    text: location.text.clone(),
                    end: end.is_some(),
                    end_lineno: end.and_then(|(line, _)| line),
                    end_offset: end.and_then(|(_, offset)| offset),
                }),
            ),
        };
        let row = |attribute, text: &Option<String>, number| wire::ProgramSyntaxOverride {
            attribute,
            text: text.clone(),
            number,
        };
        Self {
            kind: match diagnostic.kind {
                SyntaxErrorKind::Syntax => wire::ProgramSyntaxErrorKind::Syntax,
                SyntaxErrorKind::Indentation => wire::ProgramSyntaxErrorKind::Indentation,
                SyntaxErrorKind::Tab => wire::ProgramSyntaxErrorKind::Tab,
            },
            message: message.to_string(),
            location,
            overrides: diagnostic
                .overrides
                .iter()
                .map(|value| match value {
                    SyntaxOverride::Message(text) => row(A::Msg, text, None),
                    SyntaxOverride::Filename(text) => row(A::Filename, text, None),
                    SyntaxOverride::Text(text) => row(A::Text, text, None),
                    SyntaxOverride::Line(number) => row(A::Lineno, &None, *number),
                    SyntaxOverride::Offset(number) => row(A::Offset, &None, *number),
                    SyntaxOverride::EndLine(number) => row(A::EndLineno, &None, *number),
                    SyntaxOverride::EndOffset(number) => row(A::EndOffset, &None, *number),
                    SyntaxOverride::PrintFileAndLine(number) => {
                        row(A::PrintFileAndLine, &None, *number)
                    }
                })
                .collect(),
        }
    }
}

impl TryFrom<&wire::ProgramSyntaxDiagnostic> for SyntaxDiagnostic {
    type Error = String;

    fn try_from(wire: &wire::ProgramSyntaxDiagnostic) -> Result<Self, String> {
        use wire::ProgramSyntaxAttribute as A;
        let args = match &wire.location {
            None => SyntaxErrorArgs::Message(wire.message.as_str().into()),
            Some(location) => {
                if !location.end && (location.end_lineno, location.end_offset) != (None, None) {
                    return Err("a four-item SyntaxError location has an end".into());
                }
                SyntaxErrorArgs::Located {
                    message: wire.message.as_str().into(),
                    location: SyntaxLocation {
                        filename: location.filename.clone(),
                        lineno: location.lineno,
                        offset: location.offset,
                        text: location.text.clone(),
                    },
                    end: location
                        .end
                        .then_some((location.end_lineno, location.end_offset)),
                }
            }
        };
        let overrides = wire
            .overrides
            .iter()
            .map(|row| {
                let text = matches!(row.attribute, A::Msg | A::Filename | A::Text);
                if (text && row.number.is_some()) || (!text && row.text.is_some()) {
                    return Err(format!("mistyped SyntaxError override {:?}", row.attribute));
                }
                let (text, number) = (row.text.clone(), row.number);
                Ok(match row.attribute {
                    A::Msg => SyntaxOverride::Message(text),
                    A::Filename => SyntaxOverride::Filename(text),
                    A::Text => SyntaxOverride::Text(text),
                    A::Lineno => SyntaxOverride::Line(number),
                    A::Offset => SyntaxOverride::Offset(number),
                    A::EndLineno => SyntaxOverride::EndLine(number),
                    A::EndOffset => SyntaxOverride::EndOffset(number),
                    A::PrintFileAndLine => SyntaxOverride::PrintFileAndLine(number),
                })
            })
            .collect::<Result<_, String>>()?;
        Ok(Self {
            kind: match wire.kind {
                wire::ProgramSyntaxErrorKind::Syntax => SyntaxErrorKind::Syntax,
                wire::ProgramSyntaxErrorKind::Indentation => SyntaxErrorKind::Indentation,
                wire::ProgramSyntaxErrorKind::Tab => SyntaxErrorKind::Tab,
            },
            args,
            overrides,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum SyntaxErrorKind {
    Syntax,
    Indentation,
    Tab,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct SyntaxLocation {
    pub(super) filename: Option<String>,
    pub(super) lineno: Option<i64>,
    pub(super) offset: Option<i64>,
    pub(super) text: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum SyntaxErrorArgs {
    Message(Box<str>),
    Located {
        message: Box<str>,
        location: SyntaxLocation,
        /// None denotes a four-item location tuple. Some retains both
        /// positional values, including explicit Python None.
        end: Option<(Option<i64>, Option<i64>)>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum SyntaxOverride {
    Message(Option<String>),
    Filename(Option<String>),
    Line(Option<i64>),
    Offset(Option<i64>),
    Text(Option<String>),
    EndLine(Option<i64>),
    EndOffset(Option<i64>),
    PrintFileAndLine(Option<i64>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct SyntaxDiagnostic {
    pub(super) kind: SyntaxErrorKind,
    pub(super) args: SyntaxErrorArgs,
    pub(super) overrides: Box<[SyntaxOverride]>,
}

pub(super) enum SyntaxRejection<'a> {
    Decode {
        bytes: &'a [u8],
        cause: &'a std::io::Error,
    },
    Parse {
        text: &'a str,
        cause: &'a ProgramSourceRefusal,
    },
}

/// Invoked only after verifying the physical generation and detecting a
/// source rejection. An unsupported codec or an uncertain parser result can
/// be declined. Neither an I/O error nor a failed premise can enter here.
pub(super) struct RejectedSource<'a> {
    pub(super) capture: &'a SourceCapture,
    pub(super) logical_filename: &'a Path,
    pub(super) target: TargetMinor,
    pub(super) rejection: SyntaxRejection<'a>,
}

#[derive(Clone)]
pub(super) enum SourceAssessment {
    Refused(SyntaxDiagnostic),
    /// Text decoded from the held bytes by the selected codec authority.
    Decoded(String),
}

/// Policy for a selected file. The resolver owns its identity, package
/// status, physical path and resolver generation.
pub(super) struct SourceBinding {
    logical_filename: Option<PathBuf>,
    support_roots: Vec<String>,
    /// The digest a native artifact's manifest pins for this file.
    pinned: Option<[u8; 32]>,
    analysis: SourceAnalysis,
}

/// File entries can have a non-importable execution name.
struct SelectedSource {
    name: String,
    path: PathBuf,
    is_package: bool,
}

/// Borrow the SDK's already admitted member digests for the whole revision.
/// A provider's execution policy cannot admit an unlisted SDK source.
#[derive(Clone, Copy)]
pub(super) enum SdkSources<'a> {
    Checkout(Option<&'a Path>),
    Installed {
        root: &'a Path,
        members: &'a BTreeMap<PathBuf, [u8; 32]>,
    },
}

impl SdkSources<'_> {
    fn root(&self) -> Option<&Path> {
        match self {
            Self::Checkout(_) => None,
            Self::Installed { root, .. } => Some(root),
        }
    }

    fn source_root(&self) -> Option<&Path> {
        match self {
            Self::Checkout(root) => *root,
            Self::Installed { root, .. } => Some(root),
        }
    }

    fn expected_digest(&self, path: &Path) -> Result<Option<&[u8; 32]>, String> {
        let Self::Installed { root, members } = self else {
            return Ok(None);
        };
        let Ok(member) = path.strip_prefix(root) else {
            return Ok(None);
        };
        members
            .get(member)
            .map(Some)
            .ok_or_else(|| format!("unlisted SDK source: {}", path.display()))
    }

    fn admit_namespace(&self, path: &Path) -> Result<(), String> {
        if let Self::Installed { root, members } = self
            && let Ok(member) = path.strip_prefix(root)
        {
            let listed = members
                .range(member.to_path_buf()..)
                .next()
                .is_some_and(|(file, _)| file != member && file.starts_with(member));
            if !listed {
                return Err(format!("unlisted SDK namespace: {}", path.display()));
            }
            validate_sdk_directory(root, path)?;
        }
        Ok(())
    }
}

fn validate_sdk_directory(root: &Path, path: &Path) -> Result<(), String> {
    SourceCapture::rooted_directory(root, path)
        .map_err(|error| format!("cannot capture SDK namespace {}: {error}", path.display()))
}

fn verify_source_digest(
    capture: &SourceCapture,
    expected: Option<&[u8; 32]>,
) -> Result<(), String> {
    if expected.is_some_and(|expected| expected != capture.sha256()) {
        return Err(format!(
            "SDK source differs from its manifest: {}",
            capture.path().display()
        ));
    }
    Ok(())
}

/// A target-qualified provider from the existing build input authority.
/// Its choice precedes the filesystem finder.
#[derive(Clone)]
pub(super) enum FixedProvider {
    RuntimeOnly,
    PolicyExcluded,
    /// An admitted artifact carries its digest. A refused one has none and
    /// still owns its name: the driver fails the build if the program
    /// reaches it.
    NativeArtifact {
        digest: Option<[u8; 32]>,
        runtime_imports: Arc<[ModuleName]>,
        /// The Python support sources the artifact's manifest pins.
        support: Arc<[ModuleName]>,
    },
}

enum ProviderSelection {
    Catalog(SourceAdmission),
    /// The policy excluded a located source without reading its bytes.
    ExcludedSource {
        file: PathBuf,
        is_package: bool,
        external: bool,
    },
}

/// Search determines the physical provider. Admission determines whether
/// this program may compile that provider's source.
#[derive(Default)]
struct SourceAdmissionPolicy {
    program_roots: Vec<PathBuf>,
    external_roots: Vec<PathBuf>,
    external_packages: Vec<ModuleName>,
}

impl SourceAdmissionPolicy {
    fn from_input(
        roots: &RootTable,
        input: &wire::ProgramFilesystemInputs,
    ) -> Result<Self, String> {
        Ok(Self {
            program_roots: roots.physical_of(wire::ProgramRootKind::Program),
            external_roots: roots.physical_of(wire::ProgramRootKind::External),
            external_packages: module_names(&input.external_packages)?,
        })
    }

    fn requires_entry_import(
        &self,
        name: &str,
        path: &Path,
        entry_packages: &BTreeSet<PathBuf>,
    ) -> bool {
        let deepest = |roots: &[PathBuf]| {
            roots
                .iter()
                .filter(|root| path.starts_with(root))
                .map(|root| root.components().count())
                .max()
        };
        let Some(external) = deepest(&self.external_roots) else {
            return false;
        };
        deepest(&self.program_roots).is_none_or(|program| program < external)
            && !entry_packages
                .iter()
                .any(|root| path.starts_with(root) && root.components().count() >= external)
            && !self.external_packages.iter().any(|package| {
                let package = package.as_str();
                name == package
                    || name
                        .strip_prefix(package)
                        .is_some_and(|suffix| suffix.starts_with('.'))
            })
    }
}

/// One import request's importer, and whether the importer's executed code
/// reaches the import.
#[derive(Clone, Copy)]
struct ImportSite {
    importer: ModuleId,
    reached: bool,
}

#[derive(Clone, Copy)]
enum ProviderUse {
    Entry,
    Import { importer: ModuleId, reached: bool },
    NativeRuntime,
    Support,
}

impl ProviderSelection {
    fn admission(&self) -> SourceAdmission {
        match self {
            Self::Catalog(admission) => *admission,
            Self::ExcludedSource { .. } => SourceAdmission::PolicyExcluded,
        }
    }
}

struct DiscoveryStage<'prior> {
    sources: BTreeMap<String, AdmittedSource>,
    refused: BTreeMap<String, RefusedProvider>,
    namespaces: BTreeMap<String, (ModuleId, Vec<PathBuf>)>,
    native_artifacts: BTreeMap<String, (ModuleId, Option<[u8; 32]>)>,
    providers: ProgramProviderReads,
    resolved: BTreeMap<Box<str>, ProviderSelection>,
    work: VecDeque<Arc<Input>>,
    scheduled: BTreeSet<ModuleId>,
    entry_slots: BTreeSet<ModuleId>,
    entry_packages: BTreeSet<PathBuf>,
    closed_native_imports: BTreeSet<ModuleId>,
    context: String,
    next_slot: usize,
    prior: Option<&'prior DiscoveredSources>,
    fixed: &'prior BTreeMap<String, FixedProvider>,
    sdk_sources: SdkSources<'prior>,
    admission: &'prior SourceAdmissionPolicy,
    diagnostic_authority: [u8; 32],
    diagnose: &'prior mut dyn FnMut(RejectedSource<'_>) -> Option<SourceAssessment>,
}

impl DiscoveryStage<'_> {
    fn with_catalog<T>(
        &mut self,
        target: TargetMinor,
        platform: Option<&str>,
        read: impl FnOnce(&ProgramCatalog<'_, '_, '_>) -> Result<T, String>,
    ) -> Result<T, String> {
        let policies = self
            .sources
            .values()
            .map(|source| (&source.input, source.input.policy(target, platform)))
            .collect::<Vec<_>>();
        let modules = policies
            .iter()
            .map(|(input, policy)| (input.id, input.module(policy)))
            .collect::<Vec<_>>();
        let leaves =
            self.namespaces
                .iter()
                .map(|(name, (slot, _))| (*slot, name.as_str(), ProgramLeafKind::Namespace))
                .chain(self.native_artifacts.iter().map(|(name, (slot, _))| {
                    (*slot, name.as_str(), ProgramLeafKind::NativeArtifact)
                }))
                .chain(self.refused.iter().map(|(name, provider)| {
                    (provider.id, name.as_str(), ProgramLeafKind::RefusedSource)
                }));
        let catalog = ProgramCatalog::with_slots(modules.iter().map(|(id, row)| (*id, row)))
            .and_then(|catalog| catalog.with_leaves(leaves))
            .and_then(|catalog| catalog.with_provider_reads(std::mem::take(&mut self.providers)))
            .map_err(|error| format!("invalid filesystem source catalog: {error:?}"))?
            .require_provider_reads();
        let result = read(&catalog);
        self.providers = catalog.into_provider_reads();
        result
    }

    fn allocate_slot(next_slot: &mut usize) -> Result<ModuleId, String> {
        let slot = *next_slot;
        *next_slot = slot
            .checked_add(1)
            .ok_or("source slot capacity exhausted")?;
        Ok(ModuleId(slot))
    }

    fn admit_source(
        &mut self,
        session: &mut OwnerSession,
        target: TargetMinor,
        selected: SelectedSource,
        binding: SourceBinding,
    ) -> Result<SourceAdmission, String> {
        let SelectedSource {
            name,
            path,
            is_package,
        } = selected;
        let package = if is_package {
            Some(name.as_str())
        } else {
            name.rsplit_once('.').map(|(package, _)| package)
        };
        let path_text = path
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 source path {}", path.display()))?;
        let policy = ProgramBinding {
            name: &name,
            resolver_context: Some(&self.context),
            package,
            is_package,
            analysis: binding.analysis,
        };
        let view = SourceAcquisition {
            logical_filename: binding
                .logical_filename
                .filter(|filename| *filename != path),
            support_roots: binding.support_roots,
        };
        let source_view =
            |digest| SourceView::new(Some(path_text), digest, target, &view.support_roots);
        let sdk_expected = self.sdk_sources.expected_digest(&path)?;
        let sdk_root = sdk_expected.and(self.sdk_sources.root());
        let expected = sdk_expected.or(binding.pinned.as_ref());
        let leaf = |id| SourceAdmission::Leaf(id, ProgramLeafKind::RefusedSource);
        let logical_filename = view.logical_filename.as_deref().unwrap_or(&path);
        if self.namespaces.contains_key(&name) || self.fixed.contains_key(&name) {
            return Err(format!("conflicting provider kinds for {}", name));
        }
        let conflict = || format!("conflicting providers for {}", name);
        if let Some(provider) = self.refused.get(&name) {
            if provider.capture.path() != path
                || provider.is_package != is_package
                || provider.view != view
            {
                return Err(conflict());
            }
            verify_source_digest(&provider.capture, expected)?;
            return Ok(leaf(provider.id));
        }
        if let Some(prior) = self.sources.get(&name) {
            if prior.capture.path() == path
                && prior.input.package == is_package
                && prior.view == view
                && prior.input.analysis == policy.analysis
            {
                verify_source_digest(&prior.capture, expected)?;
                return Ok(SourceAdmission::Admitted(prior.input.id));
            }
            return Err(conflict());
        }
        let prior_refusal = self
            .prior
            .filter(|prior| prior.diagnostic_authority == self.diagnostic_authority)
            .and_then(|prior| prior.refused.get(&name));
        if let Some(prior) = prior_refusal
            && prior.is_package == is_package
            && prior.view == view
            && prior.capture.path() == path
            && prior.capture.root() == sdk_root
            && prior.capture.is_current()
        {
            verify_source_digest(&prior.capture, expected)?;
            self.refused.insert(name.clone(), prior.clone());
            return Ok(leaf(prior.id));
        }
        let prior = self.prior.and_then(|prior| prior.sources.get(&name));
        if let Some(prior) = prior
            && prior.capture.path() == path
            && prior.capture.root() == sdk_root
            && prior.capture.is_current()
            && prior
                .codec_authority
                .is_none_or(|authority| authority == self.diagnostic_authority)
        {
            verify_source_digest(&prior.capture, expected)?;
            let revision = session
                .revisions
                .acquire_with(source_view(&prior.input.key), &prior.input.key, || None)
                .map_err(|error| SourceInputError::Refused(error).into_message(&name))?;
            if let Some((revision, _)) = revision {
                let id = prior.input.id;
                let input = OwnerSession::bind_program_input(policy, target, id, revision)
                    .map_err(|error| error.into_message(&name))?;
                self.sources.insert(
                    name,
                    AdmittedSource {
                        input,
                        capture: Arc::clone(&prior.capture),
                        view,
                        codec_authority: prior.codec_authority,
                    },
                );
                return Ok(SourceAdmission::Admitted(id));
            }
        }

        let (capture, mut bytes) = match sdk_root {
            Some(root) => SourceCapture::read_rooted(root, &path),
            None => SourceCapture::read(&path),
        }
        .map_err(|error| format!("cannot capture source {}: {error}", path.display()))?;
        verify_source_digest(&capture, expected)?;
        let id = match prior {
            Some(prior) => prior.input.id,
            None => Self::allocate_slot(&mut self.next_slot)?,
        };
        let decoded = match CapturedSource::decode(&mut bytes, capture.sha256()) {
            Ok(source) => Ok((source, None)),
            Err(cause) => match (self.diagnose)(RejectedSource {
                capture: &capture,
                logical_filename,
                target,
                rejection: SyntaxRejection::Decode {
                    bytes: &bytes,
                    cause: &cause,
                },
            }) {
                Some(SourceAssessment::Refused(diagnostic)) => Err(diagnostic),
                Some(SourceAssessment::Decoded(text))
                    if cause.kind() == std::io::ErrorKind::Unsupported =>
                {
                    Ok((
                        CapturedSource::normalized(text, false, capture.sha256()),
                        Some(self.diagnostic_authority),
                    ))
                }
                Some(SourceAssessment::Decoded(_)) => {
                    return Err(format!(
                        "codec authority cannot replace invalid bytes: {}",
                        path.display()
                    ));
                }
                None => return Err(format!("{}:1: {cause}", path.display())),
            },
        };
        let diagnostic = match decoded {
            Ok((captured, codec_authority)) => {
                let digest = &captured.syntax_key;
                let input = session
                    .revisions
                    .acquire_with(source_view(digest), digest, || {
                        Some(captured.text.as_str().into())
                    })
                    .map_err(SourceInputError::Refused)
                    .and_then(|revision| {
                        let (revision, _) = revision
                            .ok_or_else(|| format!("source snapshot unavailable: {name}"))?;
                        OwnerSession::bind_program_input(policy, target, id, revision)
                    });
                match input {
                    Ok(input) => {
                        self.sources.insert(
                            name,
                            AdmittedSource {
                                input,
                                capture: Arc::new(capture),
                                view,
                                codec_authority,
                            },
                        );
                        return Ok(SourceAdmission::Admitted(id));
                    }
                    Err(SourceInputError::Refused(ProgramSourceRefusal::Codegen(refusal))) => {
                        SourceDiagnostic::Codegen(refusal)
                    }
                    Err(SourceInputError::Refused(
                        cause @ (ProgramSourceRefusal::Parse(_)
                        | ProgramSourceRefusal::SymbolTable(_)),
                    )) => match (self.diagnose)(RejectedSource {
                        capture: &capture,
                        logical_filename,
                        target,
                        rejection: SyntaxRejection::Parse {
                            text: &captured.text,
                            cause: &cause,
                        },
                    }) {
                        Some(SourceAssessment::Refused(diagnostic)) => {
                            SourceDiagnostic::Syntax(diagnostic)
                        }
                        Some(SourceAssessment::Decoded(_)) => {
                            return Err(format!(
                                "codec authority cannot replace parsed source: {}",
                                path.display()
                            ));
                        }
                        None => {
                            return Err(SourceInputError::Refused(cause).into_message(&name));
                        }
                    },
                    Err(error) => return Err(error.into_message(&name)),
                }
            }
            Err(diagnostic) => SourceDiagnostic::Syntax(diagnostic),
        };
        if !capture.is_current() {
            return Err(format!(
                "source changed during diagnosis: {}",
                path.display()
            ));
        }
        // A refused provider is a different fact from an admitted source.
        let id = if prior.is_some() {
            Self::allocate_slot(&mut self.next_slot)?
        } else {
            id
        };
        self.refused.insert(
            name,
            RefusedProvider {
                id,
                is_package,
                view,
                capture: Arc::new(capture),
                diagnostic: Arc::new(diagnostic),
            },
        );
        Ok(leaf(id))
    }

    fn admit_namespace(&mut self, name: &str, paths: Vec<PathBuf>) -> Result<ModuleId, String> {
        for path in &paths {
            self.sdk_sources.admit_namespace(path)?;
        }
        if let Some((id, old)) = self.namespaces.get(name)
            && *old == paths
        {
            return Ok(*id);
        }
        if self.sources.contains_key(name)
            || self.refused.contains_key(name)
            || self.namespaces.contains_key(name)
        {
            return Err(format!("conflicting providers for {name}"));
        }
        let id = match self.prior.and_then(|prior| prior.namespaces.get(name)) {
            Some((id, old)) if *old == paths => *id,
            _ => Self::allocate_slot(&mut self.next_slot)?,
        };
        self.namespaces.insert(name.into(), (id, paths));
        Ok(id)
    }

    fn admit_fixed(
        &mut self,
        name: &str,
        provider: &FixedProvider,
    ) -> Result<SourceAdmission, String> {
        Ok(match provider {
            FixedProvider::RuntimeOnly => SourceAdmission::RuntimeOnly,
            FixedProvider::PolicyExcluded => SourceAdmission::PolicyExcluded,
            FixedProvider::NativeArtifact {
                digest,
                runtime_imports,
                support,
            } => {
                let id = match self
                    .prior
                    .and_then(|prior| prior.native_artifacts.get(name))
                {
                    Some((id, old)) if old == digest => *id,
                    _ => Self::allocate_slot(&mut self.next_slot)?,
                };
                self.native_artifacts.insert(name.into(), (id, *digest));
                if runtime_imports.is_empty() && support.is_empty() {
                    self.closed_native_imports.insert(id);
                }
                SourceAdmission::Leaf(id, ProgramLeafKind::NativeArtifact)
            }
        })
    }

    fn resolve(
        &mut self,
        session: &mut OwnerSession,
        search: &PlannedSearch<'_>,
        target: TargetMinor,
        source_policy: &mut impl FnMut(&str, &Path, bool) -> Result<Option<SourceBinding>, String>,
        name: &str,
        site: ImportSite,
    ) -> Result<SourceAdmission, String> {
        let ImportSite { importer, reached } = site;
        let answer = self.resolve_provider(
            session,
            search,
            target,
            source_policy,
            name,
            ProviderUse::Import { importer, reached },
        )?;
        self.providers
            .entry(importer)
            .or_default()
            .insert(name.into(), answer);
        Ok(answer)
    }

    fn resolve_provider(
        &mut self,
        session: &mut OwnerSession,
        search: &PlannedSearch<'_>,
        target: TargetMinor,
        source_policy: &mut impl FnMut(&str, &Path, bool) -> Result<Option<SourceBinding>, String>,
        name: &str,
        usage: ProviderUse,
    ) -> Result<SourceAdmission, String> {
        // The filesystem search has one immutable ordered context for this
        // stage. A later direct entry import can admit a source already
        // located by another importer without asking the filesystem again.
        let may_admit_external = match usage {
            ProviderUse::Entry | ProviderUse::NativeRuntime => true,
            ProviderUse::Import { importer, reached } => {
                reached && self.entry_slots.contains(&importer)
            }
            ProviderUse::Support => false,
        };
        let previous = match self.resolved.get(name) {
            Some(ProviderSelection::ExcludedSource { external: true, .. })
                if may_admit_external =>
            {
                self.resolved.remove(name)
            }
            Some(selection) => return Ok(selection.admission()),
            None => None,
        };
        let upgraded = previous.is_some();
        let selection = if let Some(provider) = self.fixed.get(name) {
            ProviderSelection::Catalog(self.admit_fixed(name, provider)?)
        } else {
            let provider = match previous {
                Some(ProviderSelection::ExcludedSource {
                    file, is_package, ..
                }) => FilesystemProvider::Source { file, is_package },
                _ => search
                    .resolve(name)
                    .map_err(|error| format!("filesystem provider {name}: {error}"))?,
            };
            match provider {
                FilesystemProvider::Absent => {
                    ProviderSelection::Catalog(SourceAdmission::ObservedAbsent)
                }
                FilesystemProvider::Namespace(paths) => {
                    ProviderSelection::Catalog(SourceAdmission::Leaf(
                        self.admit_namespace(name, paths)?,
                        ProgramLeafKind::Namespace,
                    ))
                }
                FilesystemProvider::Source { file, is_package } => {
                    if !may_admit_external
                        && self
                            .admission
                            .requires_entry_import(name, &file, &self.entry_packages)
                    {
                        ProviderSelection::ExcludedSource {
                            file,
                            is_package,
                            external: true,
                        }
                    } else if let Some(binding) = source_policy(name, &file, is_package)? {
                        let selected = SelectedSource {
                            name: name.to_owned(),
                            path: file,
                            is_package,
                        };
                        ProviderSelection::Catalog(
                            self.admit_source(session, target, selected, binding)?,
                        )
                    } else {
                        if self.sources.contains_key(name) || self.refused.contains_key(name) {
                            return Err(format!(
                                "source policy conflicts with an admitted provider for {name}"
                            ));
                        }
                        ProviderSelection::ExcludedSource {
                            file,
                            is_package,
                            external: false,
                        }
                    }
                }
            }
        };
        let answer = selection.admission();
        if upgraded {
            for old in self
                .providers
                .values_mut()
                .filter_map(|reads| reads.get_mut(name))
            {
                *old = answer;
            }
        }
        self.resolved.insert(name.into(), selection);
        Ok(answer)
    }

    fn validate_import_admission(&self, program: &SettledProgram) -> Result<(), String> {
        if self.admission.external_roots.is_empty() {
            return Ok(());
        }
        let mut diagnostics = Vec::new();
        for (importer, name, admission) in program.reached_providers() {
            if admission != SourceAdmission::PolicyExcluded {
                continue;
            }
            let Some(ProviderSelection::ExcludedSource {
                file,
                external: true,
                ..
            }) = self.resolved.get(name)
            else {
                continue;
            };
            let module = program
                .source(importer)
                .ok_or("excluded import lost its source owner")?;
            diagnostics.push(format!(
                "module {:?} imports {name:?} ({}), which resolves under an external root outside every admitted external package; admit its package {:?} as an external static package or move it under a program root",
                module.name(), file.display(), name.split('.').next().unwrap_or(name),
            ));
        }
        if diagnostics.is_empty() {
            Ok(())
        } else {
            Err(diagnostics.join("\n"))
        }
    }

    fn schedule_initializer(&mut self, name: &str, id: ModuleId) {
        if self.scheduled.insert(id) {
            self.work.push_back(Arc::clone(&self.sources[name].input));
        }
    }

    fn pending_native_imports<'a>(
        &self,
        requests: &'a SettledProgram,
    ) -> VecDeque<(&'a str, ModuleId)> {
        if self.closed_native_imports.len() == self.native_artifacts.len() {
            return VecDeque::new();
        }
        requests
            .reached_providers()
            .filter_map(|(_, name, answer)| match answer {
                SourceAdmission::Leaf(id, ProgramLeafKind::NativeArtifact)
                    if !self.closed_native_imports.contains(&id) =>
                {
                    Some((name, id))
                }
                _ => None,
            })
            .collect()
    }

    fn close_native_imports<'a>(
        &'a mut self,
        session: &mut OwnerSession,
        search: &PlannedSearch<'_>,
        target: TargetMinor,
        source_policy: &mut impl FnMut(&str, &Path, bool) -> Result<Option<SourceBinding>, String>,
        mut pending: VecDeque<(&'a str, ModuleId)>,
        roots: &mut BTreeSet<ModuleId>,
    ) -> Result<(), String> {
        let fixed = self.fixed;
        while let Some((name, id)) = pending.pop_front() {
            if !self.closed_native_imports.insert(id) {
                continue;
            }
            let Some(FixedProvider::NativeArtifact {
                runtime_imports,
                support,
                ..
            }) = fixed.get(name)
            else {
                return Err(format!("native provider {name} lost its admitted manifest"));
            };
            // A support source runs under its artifact's package, which
            // native code may provide: its source parents are optional.
            for source in support.iter() {
                let source = source.as_str();
                for parent in import_ancestors(source) {
                    if let SourceAdmission::Admitted(id) = self.resolve_provider(
                        session,
                        search,
                        target,
                        source_policy,
                        parent,
                        ProviderUse::NativeRuntime,
                    )? {
                        roots.insert(id);
                        self.schedule_initializer(parent, id);
                    }
                }
                match self.resolve_provider(
                    session,
                    search,
                    target,
                    source_policy,
                    source,
                    ProviderUse::NativeRuntime,
                )? {
                    SourceAdmission::Admitted(id) => {
                        roots.insert(id);
                        self.schedule_initializer(source, id);
                    }
                    SourceAdmission::Leaf(_, ProgramLeafKind::RefusedSource) => {}
                    _ => {
                        return Err(format!(
                            "native provider {name} has no support source {source}"
                        ));
                    }
                }
            }
            for request in runtime_imports.iter() {
                let name = request.as_str();
                for candidate in import_ancestors(name).chain(std::iter::once(name)) {
                    match self.resolve_provider(
                        session,
                        search,
                        target,
                        source_policy,
                        candidate,
                        ProviderUse::NativeRuntime,
                    )? {
                        SourceAdmission::Admitted(id) => {
                            roots.insert(id);
                            self.schedule_initializer(candidate, id);
                        }
                        SourceAdmission::Leaf(_, ProgramLeafKind::Namespace) => {}
                        SourceAdmission::Leaf(id, ProgramLeafKind::NativeArtifact) => {
                            pending.push_back((candidate, id));
                        }
                        _ => break,
                    }
                }
            }
        }
        Ok(())
    }

    fn add_support_root(
        &mut self,
        session: &mut OwnerSession,
        search: &PlannedSearch<'_>,
        target: TargetMinor,
        source_policy: &mut impl FnMut(&str, &Path, bool) -> Result<Option<SourceBinding>, String>,
        root_slots: &mut Vec<ModuleId>,
        root: &ModuleName,
    ) -> Result<ModuleId, String> {
        for parent in import_ancestors(root.as_str()) {
            match self.resolve_provider(
                session,
                search,
                target,
                source_policy,
                parent,
                ProviderUse::Support,
            )? {
                SourceAdmission::Admitted(id) => {
                    if !root_slots.contains(&id) {
                        root_slots.push(id);
                    }
                    self.schedule_initializer(parent, id);
                }
                SourceAdmission::Leaf(_, ProgramLeafKind::Namespace) => {}
                _ => {
                    return Err(format!(
                        "required support module {root} has no source parent {parent}"
                    ));
                }
            }
        }
        let name = root.as_str();
        match self.resolve_provider(
            session,
            search,
            target,
            source_policy,
            name,
            ProviderUse::Support,
        )? {
            SourceAdmission::Admitted(id) => {
                if !root_slots.contains(&id) {
                    root_slots.push(id);
                }
                self.schedule_initializer(name, id);
                Ok(id)
            }
            SourceAdmission::Leaf(id, ProgramLeafKind::RefusedSource) => Ok(id),
            _ => Err(format!("required support module has no source: {root}")),
        }
    }

    /// Expand only reached initializer imports. The call solver consumes the
    /// same cached scans when it projects cross-module callable effects.
    fn close_initializers(
        &mut self,
        session: &mut OwnerSession,
        search: &PlannedSearch<'_>,
        target: TargetMinor,
        platform: Option<&str>,
        source_policy: &mut impl FnMut(&str, &Path, bool) -> Result<Option<SourceBinding>, String>,
    ) -> Result<(), String> {
        while let Some(importer) = self.work.pop_front() {
            let policy = importer.policy(target, platform);
            for unit in session
                .program
                .cache
                .initializer_units(&importer.module(&policy))
            {
                for name in &unit.imports {
                    for candidate in import_ancestors(name).chain(std::iter::once(name.as_str())) {
                        match self.resolve(
                            session,
                            search,
                            target,
                            source_policy,
                            candidate,
                            ImportSite {
                                importer: importer.id,
                                reached: true,
                            },
                        )? {
                            SourceAdmission::Admitted(id) => {
                                self.schedule_initializer(candidate, id)
                            }
                            SourceAdmission::Leaf(_, ProgramLeafKind::RefusedSource) => break,
                            SourceAdmission::Leaf(..) => {}
                            _ => break,
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

/// The compiler sets the program's target, search policy and each source's
/// execution premises. The lookup engine issues no assumptions about them.
#[derive(Clone)]
pub(super) enum DiscoveryEntry {
    File(PathBuf),
    Module(ModuleName),
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum SupportRole {
    Explicit,
    Core,
    NativeRuntime,
    Spawn,
    ImportMachinery,
}

impl From<SupportRole> for wire::ProgramSupportRole {
    fn from(role: SupportRole) -> Self {
        match role {
            SupportRole::Explicit => Self::Explicit,
            SupportRole::Core => Self::Core,
            SupportRole::NativeRuntime => Self::NativeRuntime,
            SupportRole::Spawn => Self::Spawn,
            SupportRole::ImportMachinery => Self::ImportMachinery,
        }
    }
}

/// The build supplies names from its admitted target and stdlib profile.
/// Compiling a support initializer does not schedule a runtime import.
#[derive(Clone, Copy, Default)]
pub(super) struct SupportRoots<'a> {
    explicit: &'a [ModuleName],
    core: &'a [ModuleName],
    spawn: Option<&'a ModuleName>,
    /// Admitted when reached code may run the import protocol; empty when
    /// the target's registry serves every import.
    machinery: &'a [ModuleName],
    /// Protocol implementations whose own bodies demand no machinery.
    machinery_implementation: &'a [ModuleName],
}

fn needs_spawn(program: &SettledProgram) -> bool {
    fn is_spawn_family(name: &str) -> bool {
        name.split('.').next() == Some("multiprocessing")
    }

    program.demand().modules.iter().any(|(&id, module)| {
        program
            .source(id)
            .is_some_and(|source| is_spawn_family(source.name()))
            || module
                .reached_units()
                .any(|unit| unit.candidates().any(|(name, _)| is_spawn_family(name)))
    })
}

/// The last graph a connection's output writer accepted. Every revision
/// indexes the filesystem afresh: no input names the paths that changed.
#[derive(Default)]
pub(in crate::backend_process::owner_scans) struct FilesystemState {
    admitted: Option<Arc<DiscoveredSources>>,
}

pub(super) struct FilesystemRevisionRequest<'a> {
    operation: u64,
    cwd: &'a Path,
    graph: DiscoveryRequest<'a>,
}

pub(super) struct StagedFilesystemRevision {
    operation: u64,
    base: Option<Arc<DiscoveredSources>>,
    pub(super) sources: Arc<DiscoveredSources>,
}

/// The output owner consumes this after obtaining publication custody.
pub(super) struct FilesystemOutputFence<'a>(&'a DiscoveredSources);

/// The result of an output attempt after its source generation was validated.
/// The borrow prevents it from escaping and admitting another revision.
pub(super) struct ValidatedFilesystemOutput<'a, T>(
    Result<T, String>,
    PhantomData<&'a DiscoveredSources>,
);

impl<'a> FilesystemOutputFence<'a> {
    pub(super) fn commit<T>(
        self,
        write: impl FnOnce() -> Result<T, String>,
    ) -> Result<ValidatedFilesystemOutput<'a, T>, String> {
        self.0.validate()?;
        Ok(ValidatedFilesystemOutput(write(), PhantomData))
    }
}

impl OwnerSession {
    pub(super) fn check_filesystem_consumer(
        &self,
        request: &wire::ProgramRevisionRequest,
    ) -> Result<(), String> {
        if self.operation == Some(request.operation)
            && self.program.staged_filesystem.is_some()
            && (Some(request.revision) != self.program.revision
                || request.previous != self.program.revision)
        {
            return Err(
                "cannot replace the sources or schedule of a held filesystem revision".into(),
            );
        }
        Ok(())
    }

    pub(super) fn stage_filesystem_input(
        &mut self,
        request: &wire::ProgramRevisionRequest,
        input: &wire::ProgramFilesystemInputs,
        target: TargetMinor,
    ) -> Result<wire::ProgramRevisionResponse, String> {
        if request.previous.is_some()
            || request.revision == 0
            || (self.operation == Some(request.operation) && self.program.revision.is_some())
            || request.initializers.is_some()
            || request.application_entries.is_some()
            || request.callables.is_some()
        {
            return Err("filesystem discovery requires an exclusive new source revision".into());
        }
        let cwd = absolute_path(&input.cwd)?;
        let roots = RootTable::new(&input.roots)?;
        let mut search = SearchPlan::new(roots.paths(&input.search)?);
        if let Some(policy) = &input.sdk_search {
            let root = roots
                .stdlib()
                .ok_or("SDK search requires the selected stdlib root")?;
            apply_sdk_search(&mut search, root, policy)?;
        }
        for alias in &input.aliases {
            let directory = roots.kind_path(alias.root, wire::ProgramRootKind::Alias)?;
            search
                .alias_package(&alias.package, directory.to_path_buf())
                .map_err(|error| error.to_string())?;
        }
        let explicit = module_names(&input.explicit_roots)?;
        let core = module_names(&input.core_roots)?;
        let spawn = input.spawn_root.as_deref().map(module_name).transpose()?;
        let root = roots.stdlib();
        let members = sdk_members(input.stdlib_members.as_deref())?;
        let sdk_sources = match (root, &members) {
            (Some(root), Some(members)) => SdkSources::Installed { root, members },
            (root, None) => SdkSources::Checkout(root),
            (None, Some(_)) => return Err("stdlib member inventory requires a stdlib root".into()),
        };
        let runtime_imports = input
            .providers
            .iter()
            .flat_map(|row| row.runtime_imports.iter().map(String::as_str))
            .collect();
        let native = native_support::NativeSupport::from_input(input, &runtime_imports, target)?;
        let fixed = fixed_providers(&input.providers, &native)?;
        let unheld = |result| wire::ProgramRevisionResponse {
            revision: request.revision,
            initializers: Vec::new(),
            callables: Vec::new(),
            application_entries: None,
            lowering: None,
            filesystem: Some(result),
        };
        if input
            .selectors
            .first()
            .is_some_and(|row| row.kind == wire::ProgramEntrySelectorKind::Provider)
        {
            if !input.assessments.is_empty()
                || !input.explicit_roots.is_empty()
                || !input.core_roots.is_empty()
                || input.spawn_root.is_some()
            {
                return Err(
                    "provider lookup does not admit source assessments or execution roots".into(),
                );
            }
            let mut resolver =
                FilesystemResolver::new(&cwd, target).map_err(|error| error.to_string())?;
            let plan = resolver.search_plan(&search);
            let mut names = Vec::new();
            let mut modules = Vec::new();
            for row in &input.selectors {
                if row.kind != wire::ProgramEntrySelectorKind::Provider {
                    return Err("cannot combine provider lookup with entry selection".into());
                }
                let name = module_name(&row.value)?;
                let location = match fixed.get(name.as_str()) {
                    Some(FixedProvider::RuntimeOnly | FixedProvider::PolicyExcluded) => continue,
                    Some(FixedProvider::NativeArtifact { digest, .. }) => native_location(*digest),
                    None => match plan
                        .resolve(name.as_str())
                        .map_err(|error| error.to_string())?
                    {
                        FilesystemProvider::Source { file, is_package } => {
                            roots.source_location(&file, is_package)?
                        }
                        FilesystemProvider::Namespace(portions) => {
                            roots.namespace_location(&portions)?
                        }
                        FilesystemProvider::Absent => continue,
                    },
                };
                names.push(row.value.clone());
                modules.push(location);
            }
            return Ok(unheld(wire::ProgramFilesystemResult {
                entries: Vec::new(),
                module_names: names,
                modules,
                refusals: Vec::new(),
                import_redirects: namespace::wire_redirects(&ImportRedirects::default()),
                rejected_entry: None,
                undiagnosed: Vec::new(),
                support: Vec::new(),
            }));
        }
        let selectors = input
            .selectors
            .iter()
            .map(|selector| match selector.kind {
                wire::ProgramEntrySelectorKind::File if !selector.value.is_empty() => {
                    Ok(DiscoveryEntry::File(PathBuf::from(&selector.value)))
                }
                wire::ProgramEntrySelectorKind::Module => {
                    module_name(&selector.value).map(DiscoveryEntry::Module)
                }
                _ => Err("empty filesystem entry selector".into()),
            })
            .collect::<Result<Vec<_>, String>>()?;
        if selectors.is_empty() {
            return Err("filesystem discovery requires an entry".into());
        }
        let machinery = module_names(&input.machinery_roots)?;
        let machinery_implementation = module_names(&input.machinery_implementation)?;
        let admission = SourceAdmissionPolicy::from_input(&roots, input)?;
        if input.source_premise.foreign_universe.is_some() {
            return Err("filesystem discovery requires a whole namespace premise".into());
        }
        let premise = Arc::new(input.source_premise.clone());
        // The driver's diagnostic authority answers each rejected generation
        // it was shown. An unanswered rejection is returned, not guessed.
        let mut assessments = Vec::with_capacity(input.assessments.len());
        for row in &input.assessments {
            let assessment = match (&row.diagnostic, &row.decoded_text) {
                (Some(diagnostic), None) => SourceAssessment::Refused(diagnostic.try_into()?),
                (None, Some(text)) => SourceAssessment::Decoded(text.clone()),
                _ => return Err("a source assessment needs one diagnostic or decoded text".into()),
            };
            let key = (row.path.as_str(), row.raw_digest.as_str());
            if assessments.iter().any(|(seen, _)| *seen == key) {
                return Err(format!("duplicate source assessment for {}", row.path));
            }
            assessments.push((key, assessment));
        }
        let mut undiagnosed = Vec::new();
        let staged = self.stage_filesystem_revision(
            FilesystemRevisionRequest {
                operation: request.operation,
                cwd: &cwd,
                graph: DiscoveryRequest {
                    plan: &search,
                    entries: selectors,
                    support: SupportRoots {
                        explicit: &explicit,
                        core: &core,
                        spawn: spawn.as_ref(),
                        machinery: &machinery,
                        machinery_implementation: &machinery_implementation,
                    },
                    target,
                    platform: request.target_sys_platform.as_deref(),
                    prior: None,
                    fixed: &fixed,
                    admission: &admission,
                    sdk_sources,
                    plan_lowering: true,
                    diagnostic_authority: digest(&input.diagnostic_authority)?,
                },
            },
            |name, path, _| {
                let (support_roots, pinned) = match native.binding(name, path)? {
                    native_support::NativeBinding::Ordinary => (Vec::new(), None),
                    native_support::NativeBinding::Support(source) => {
                        (source.roots().to_vec(), Some(source.digest()))
                    }
                    native_support::NativeBinding::Excluded => return Ok(None),
                };
                Ok(Some(SourceBinding {
                    logical_filename: None,
                    support_roots,
                    pinned,
                    analysis: SourceAnalysis {
                        context: Some(name.to_owned()),
                        canonical_imports: input.canonical_imports,
                        native_class_preparation: true,
                        premise: Arc::clone(&premise),
                    },
                }))
            },
            |rejected| {
                let path = rejected.capture.path().to_str()?;
                let raw_digest = bytes_to_lower_hex(rejected.capture.sha256());
                let key = (path, raw_digest.as_str());
                let answer = assessments
                    .iter()
                    .find(|(seen, _)| *seen == key)
                    .map(|(_, answer)| answer.clone());
                if answer.is_none() {
                    undiagnosed.push(wire::ProgramUndiagnosedSource {
                        path: path.to_owned(),
                        raw_digest,
                    });
                }
                answer
            },
        );
        let staged = match staged {
            Ok(staged) => staged,
            Err(DiscoveryError::RejectedEntry {
                name,
                capture,
                diagnostic,
                ..
            }) => {
                return Ok(unheld(wire::ProgramFilesystemResult {
                    entries: Vec::new(),
                    modules: Vec::new(),
                    module_names: Vec::new(),
                    refusals: Vec::new(),
                    import_redirects: namespace::wire_redirects(&ImportRedirects::default()),
                    rejected_entry: Some(refused_row(&name, &capture, &diagnostic)?),
                    undiagnosed: Vec::new(),

                    support: Vec::new(),
                }));
            }
            Err(DiscoveryError::Input(_)) if !undiagnosed.is_empty() => {
                return Ok(unheld(wire::ProgramFilesystemResult {
                    entries: Vec::new(),
                    modules: Vec::new(),
                    module_names: Vec::new(),
                    refusals: Vec::new(),
                    import_redirects: namespace::wire_redirects(&ImportRedirects::default()),
                    rejected_entry: None,
                    undiagnosed,

                    support: Vec::new(),
                }));
            }
            Err(DiscoveryError::Input(message)) => return Err(message),
        };
        let sources = &staged.sources;
        let plan = sources
            .lowering_projection()
            .ok_or("filesystem revision did not settle a lowering plan")?;
        let selection = sources.selection(&roots, &input.selectors)?;
        self.program.revision = Some(request.revision);
        self.program.target = Some((target, request.target_sys_platform.clone()));
        self.program.staged_filesystem = Some(staged);
        Ok(wire::ProgramRevisionResponse {
            revision: request.revision,
            initializers: Vec::new(),
            callables: Vec::new(),
            application_entries: None,
            lowering: Some(wire::ProgramLoweringResult {
                revision: request.revision,
                plan: Some(plan),
            }),
            filesystem: Some(selection),
        })
    }

    pub(super) fn stage_filesystem_revision(
        &mut self,
        request: FilesystemRevisionRequest<'_>,
        source_policy: impl FnMut(&str, &Path, bool) -> Result<Option<SourceBinding>, String>,
        diagnose: impl FnMut(RejectedSource<'_>) -> Option<SourceAssessment>,
    ) -> Result<StagedFilesystemRevision, DiscoveryError> {
        let FilesystemRevisionRequest {
            operation,
            cwd,
            graph,
        } = request;
        if self.operation != Some(operation) {
            // Syntax and scan entries carry their source and premise identities.
            // The graph solver checks them on use. Request-local publication
            // state still starts empty for every build.
            let same_workspace = self
                .filesystem
                .admitted
                .as_ref()
                .is_some_and(|prior| prior.cwd == cwd && prior.target == graph.target);
            let retained = same_workspace.then(|| {
                (
                    std::mem::take(&mut self.revisions),
                    std::mem::take(&mut self.program.cache),
                )
            });
            self.begin(operation);
            if let Some((revisions, scans)) = retained {
                self.revisions = revisions;
                self.program.cache = scans;
            }
        }
        let mut resolver =
            FilesystemResolver::new(cwd, graph.target).map_err(|error| error.to_string())?;
        let base = self.filesystem.admitted.clone();
        let sources = discover(
            self,
            &mut resolver,
            DiscoveryRequest {
                prior: base.as_deref(),
                ..graph
            },
            source_policy,
            diagnose,
        )?;
        Ok(StagedFilesystemRevision {
            operation,
            base,
            sources: Arc::new(sources),
        })
    }

    /// After lowering and linking, let the output owner hold its destination
    /// locks before consuming the source fence. Rejection leaves the last
    /// admitted graph in place.
    pub(super) fn publish_filesystem_revision<T>(
        &mut self,
        staged: StagedFilesystemRevision,
        publish: impl for<'a> FnOnce(
            FilesystemOutputFence<'a>,
        ) -> Result<ValidatedFilesystemOutput<'a, T>, String>,
    ) -> Result<T, String> {
        let same_base = match (&staged.base, &self.filesystem.admitted) {
            (Some(base), Some(admitted)) => Arc::ptr_eq(base, admitted),
            (None, None) => true,
            _ => false,
        };
        if self.operation != Some(staged.operation) || !same_base {
            return Err("filesystem graph has been superseded".into());
        }
        let ValidatedFilesystemOutput(product, _) =
            publish(FilesystemOutputFence(&staged.sources))?;
        let product = product?;
        // Several module names can share a parsed file. Keep the accepted
        // physical paths and parsed generations instead of counting names.
        let sources = staged
            .sources
            .sources
            .values()
            .map(|source| (source.capture.path(), Arc::as_ptr(&source.input.source)))
            .collect::<HashSet<_>>();
        self.revisions.slots.retain(|view, revision| {
            view.target == staged.sources.target
                && matches!(&view.slot, super::SourceSlot::Path(path)
                    if sources.contains(&(Path::new(path), Arc::as_ptr(&revision.source))))
        });
        self.filesystem.admitted = Some(staged.sources);
        Ok(product)
    }
}

fn absolute_path(value: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(value);
    if !path.is_absolute() {
        return Err(format!("filesystem search root must be absolute: {value}"));
    }
    Ok(path)
}

/// A request's admitted directories. A root's index is its identity on the
/// wire; its path only says where to read. Locations are matched against the
/// physical path, as the resolver and source capture report them.
struct RootTable {
    roots: Vec<(wire::ProgramRootKind, PathBuf)>,
    physical: Vec<PathBuf>,
}

fn native_location(digest: Option<[u8; 32]>) -> wire::ProgramFilesystemModule {
    wire::ProgramFilesystemModule {
        diagnostic: None,
        codegen_refusal: None,
        kind: wire::ProgramModuleKind::Extension,
        location: None,
        raw_sha256: digest.map(|bytes| bytes.to_vec()),
        syntax_sha256: None,
        portions: Vec::new(),
        premise: None,
        provider: Some(if digest.is_some() {
            wire::ProgramProviderKind::NativeArtifact
        } else {
            wire::ProgramProviderKind::RefusedNativeArtifact
        }),
    }
}

impl RootTable {
    fn source_location(
        &self,
        file: &Path,
        package: bool,
    ) -> Result<wire::ProgramFilesystemModule, String> {
        Ok(wire::ProgramFilesystemModule {
            kind: if package {
                wire::ProgramModuleKind::Package
            } else {
                wire::ProgramModuleKind::Source
            },
            location: Some(self.locate(file)?),
            diagnostic: None,
            codegen_refusal: None,
            raw_sha256: None,
            syntax_sha256: None,
            portions: Vec::new(),
            provider: None,
            premise: None,
        })
    }

    fn namespace_location(
        &self,
        paths: &[PathBuf],
    ) -> Result<wire::ProgramFilesystemModule, String> {
        let portions = paths
            .iter()
            .map(|path| self.locate(path))
            .collect::<Result<_, _>>()?;
        Ok(wire::ProgramFilesystemModule {
            diagnostic: None,
            codegen_refusal: None,
            kind: wire::ProgramModuleKind::Namespace,
            location: None,
            raw_sha256: None,
            syntax_sha256: None,
            portions,
            premise: None,
            provider: Some(wire::ProgramProviderKind::Namespace),
        })
    }

    fn new(roots: &[wire::ProgramRoot]) -> Result<Self, String> {
        let roots = roots
            .iter()
            .map(|root| Ok((root.kind, absolute_path(&root.path)?)))
            .collect::<Result<Vec<_>, String>>()?;
        if roots
            .iter()
            .filter(|(kind, _)| *kind == wire::ProgramRootKind::Stdlib)
            .count()
            > 1
        {
            return Err("filesystem discovery admits one stdlib root".into());
        }
        let physical = roots
            .iter()
            .map(|(_, root)| match root.canonicalize() {
                Ok(physical) => Ok(physical),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(root.clone()),
                Err(error) => Err(format!("source root {}: {error}", root.display())),
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(Self { roots, physical })
    }

    fn root(&self, index: u32) -> Result<&(wire::ProgramRootKind, PathBuf), String> {
        usize::try_from(index)
            .ok()
            .and_then(|index| self.roots.get(index))
            .ok_or_else(|| format!("unknown filesystem root {index}"))
    }

    fn path(&self, index: u32) -> Result<&Path, String> {
        self.root(index).map(|(_, path)| path.as_path())
    }

    fn paths(&self, indexes: &[u32]) -> Result<Vec<PathBuf>, String> {
        indexes
            .iter()
            .map(|&index| self.path(index).map(Path::to_path_buf))
            .collect()
    }

    fn kind_path(&self, index: u32, kind: wire::ProgramRootKind) -> Result<&Path, String> {
        let (root_kind, path) = self.root(index)?;
        if *root_kind != kind {
            return Err(format!("filesystem root {index} is not a {kind:?} root"));
        }
        Ok(path)
    }

    fn stdlib(&self) -> Option<&Path> {
        self.roots
            .iter()
            .find(|(kind, _)| *kind == wire::ProgramRootKind::Stdlib)
            .map(|(_, path)| path.as_path())
    }

    fn physical_of(&self, kind: wire::ProgramRootKind) -> Vec<PathBuf> {
        self.roots
            .iter()
            .zip(&self.physical)
            .filter(|((root_kind, _), _)| *root_kind == kind)
            .map(|(_, physical)| physical.clone())
            .collect()
    }

    fn index_of(&self, directory: &Path) -> Option<u32> {
        self.physical
            .iter()
            .position(|root| root == directory)
            .and_then(|index| u32::try_from(index).ok())
    }

    /// The deepest root that holds `path`, and the path below it with `/`
    /// separators.
    fn locate(&self, path: &Path) -> Result<wire::ProgramRootPath, String> {
        let (index, relative) = self
            .physical
            .iter()
            .enumerate()
            .filter_map(|(index, root)| {
                Some((
                    index,
                    root.components().count(),
                    path.strip_prefix(root).ok()?,
                ))
            })
            .max_by_key(|&(_, depth, _)| depth)
            .map(|(index, _, relative)| (index, relative))
            .ok_or_else(|| format!("{} lies under no admitted root", path.display()))?;
        let relative_path = relative
            .components()
            .map(|part| {
                part.as_os_str()
                    .to_str()
                    .ok_or_else(|| format!("non-UTF-8 source path {}", path.display()))
            })
            .collect::<Result<Vec<_>, String>>()?
            .join("/");
        Ok(wire::ProgramRootPath {
            root: u32::try_from(index).map_err(|_| "filesystem root index overflow")?,
            relative_path,
        })
    }
}

/// Derive three orders from the admitted authorities. A sealed SDK
/// package owns absent children as well. A target C provider can also
/// have an ordinary implementation. The toolchain follows the program.
fn apply_sdk_search(
    plan: &mut SearchPlan,
    sdk: &Path,
    policy: &wire::ProgramSdkSearch,
) -> Result<(), String> {
    let toolchain = module_name(&policy.toolchain_package)?;
    let tests = module_name(&policy.regression_package)?;
    let fixtures = module_name(&policy.regression_data)?;
    if fixtures == tests || !fixtures.starts_with(&tests) {
        return Err("regression data must belong to the regression package".into());
    }
    let modules: BTreeSet<_> = module_names(&policy.stdlib_modules)?.into_iter().collect();
    let mut preferred: BTreeSet<_> = module_names(&policy.extension_modules)?
        .into_iter()
        .filter(|name| {
            !name.starts_with(&toolchain)
                && !name.ancestors().any(|parent| modules.contains(&parent))
        })
        .collect();
    if modules.contains(&tests) {
        preferred.insert(fixtures.clone());
    }
    let sealed = modules
        .iter()
        .filter(|name| {
            !name.starts_with(&toolchain)
                && !(policy.use_checkout_tests && **name == tests)
                && !preferred.contains(*name)
                && !name
                    .ancestors()
                    .skip(1)
                    .any(|parent| modules.contains(&parent))
        })
        .cloned();
    let sources = sdk
        .parent()
        .and_then(Path::parent)
        .ok_or("SDK is missing its toolchain source directory")?;
    let mut sdk_first = vec![sdk.to_path_buf()];
    sdk_first.extend(
        plan.default_roots()
            .iter()
            .filter(|root| *root != sdk)
            .cloned(),
    );
    let mut program_first: Vec<_> = plan
        .default_roots()
        .iter()
        .filter(|root| *root != sources)
        .cloned()
        .collect();
    program_first.push(sources.to_path_buf());
    let subtree = |name| (name, SearchExtent::Subtree);
    let members = module_names(&policy.toolchain_members)?;
    let allowed = std::iter::once((toolchain.clone(), SearchExtent::Module))
        .chain(members.iter().map(|member| subtree(toolchain.join(member))));
    plan.restrict_packages(sealed.map(subtree), vec![sdk.to_path_buf()])
        .and_then(|()| plan.restrict_packages(preferred.into_iter().map(subtree), sdk_first))
        .and_then(|()| plan.restrict_packages(allowed, program_first))
        .map_err(|error| error.to_string())
}

fn module_name(value: &str) -> Result<ModuleName, String> {
    ModuleName::new(value).ok_or_else(|| format!("invalid filesystem module name: {value}"))
}

fn module_names(values: &[String]) -> Result<Vec<ModuleName>, String> {
    values.iter().map(|value| module_name(value)).collect()
}

fn digest(bytes: &[u8]) -> Result<[u8; 32], String> {
    bytes
        .try_into()
        .map_err(|_| "expected a SHA-256 digest".into())
}

/// A source key is the lowercase hex of its SHA-256.
fn hex_digest(text: &str) -> Result<[u8; 32], String> {
    let invalid = || format!("source key is not a SHA-256 hex digest: {text}");
    let (pairs, []) = text.as_bytes().as_chunks::<2>() else {
        return Err(invalid());
    };
    if pairs.len() != 32 {
        return Err(invalid());
    }
    let nibble = |byte: u8| match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    };
    let mut digest = [0; 32];
    for (slot, &[high, low]) in digest.iter_mut().zip(pairs) {
        *slot = (nibble(high).ok_or_else(invalid)? << 4) | nibble(low).ok_or_else(invalid)?;
    }
    Ok(digest)
}

fn sdk_members(
    members: Option<&[wire::ProgramSdkMember]>,
) -> Result<Option<BTreeMap<PathBuf, [u8; 32]>>, String> {
    use std::path::Component;
    let Some(members) = members else {
        return Ok(None);
    };
    let mut result = BTreeMap::new();
    for member in members {
        let path = PathBuf::from(&member.relative_path);
        if member.relative_path.is_empty()
            || path
                .components()
                .any(|part| !matches!(part, Component::Normal(_)))
            || result.insert(path, digest(&member.sha256)?).is_some()
        {
            return Err(format!(
                "invalid or duplicate SDK member: {}",
                member.relative_path
            ));
        }
    }
    Ok(Some(result))
}

fn fixed_providers(
    values: &[wire::ProgramFixedProvider],
    native: &native_support::NativeSupport,
) -> Result<BTreeMap<String, FixedProvider>, String> {
    use wire::ProgramProviderKind::*;
    let mut result = BTreeMap::new();
    let mut refusals = BTreeSet::new();
    for value in values {
        let name = module_name(&value.name)?;
        let mut names = BTreeSet::from([name]);
        let provider = match (
            value.kind,
            value.sha256.as_deref(),
            value.runtime_imports.as_slice(),
            value.python_exports.as_slice(),
        ) {
            (RuntimeOnly, None, [], []) => FixedProvider::RuntimeOnly,
            (PolicyExcluded, None, [], []) => FixedProvider::PolicyExcluded,
            (RefusedNativeArtifact, None, [], []) => {
                refusals.insert(value.name.as_str());
                continue;
            }
            (NativeArtifact, Some(bytes), imports, exports) => {
                let digest = digest(bytes)?;
                names.extend(
                    module_names(exports)?
                        .into_iter()
                        .filter(|name| native.provides_export(name)),
                );
                FixedProvider::NativeArtifact {
                    digest: Some(digest),
                    runtime_imports: module_names(imports)?.into(),
                    support: Arc::from(native.roots(&digest)),
                }
            }
            (Namespace | RefusedSource, _, _, _) => {
                return Err(format!("{} cannot be a fixed provider", value.name));
            }
            _ => return Err(format!("invalid fixed provider for {}", value.name)),
        };
        for name in names {
            if result
                .insert(name.as_str().to_owned(), provider.clone())
                .is_some()
            {
                return Err(format!("duplicate fixed provider {}", name.as_str()));
            }
        }
    }
    // A qualified artifact wins over a rejected candidate for the same
    // import. A name with only rejected candidates still blocks source lookup.
    for name in refusals {
        match result.get(name) {
            Some(FixedProvider::NativeArtifact { .. }) => continue,
            Some(_) => return Err(format!("duplicate fixed provider {name}")),
            None => {}
        }
        result.insert(
            name.to_owned(),
            FixedProvider::NativeArtifact {
                digest: None,
                runtime_imports: Arc::default(),
                support: Arc::default(),
            },
        );
    }
    Ok(result)
}

#[derive(Clone)]
pub(super) struct DiscoveryRequest<'a> {
    plan: &'a SearchPlan,
    entries: Vec<DiscoveryEntry>,
    support: SupportRoots<'a>,
    target: TargetMinor,
    platform: Option<&'a str>,
    prior: Option<&'a DiscoveredSources>,
    fixed: &'a BTreeMap<String, FixedProvider>,
    admission: &'a SourceAdmissionPolicy,
    sdk_sources: SdkSources<'a>,
    plan_lowering: bool,
    /// Semantic identity of the diagnostic producer, including its grammar and
    /// codec policy. An authority change invalidates refusals, not parsed bodies.
    diagnostic_authority: [u8; 32],
}

/// An entry rejection belongs to the input that does not produce a program.
#[derive(Debug, Eq, PartialEq)]
pub(super) enum DiscoveryError {
    Input(String),
    RejectedEntry {
        name: String,
        filename: PathBuf,
        diagnostic: Arc<SourceDiagnostic>,
        capture: Arc<SourceCapture>,
    },
}

impl From<String> for DiscoveryError {
    fn from(message: String) -> Self {
        Self::Input(message)
    }
}

impl From<&str> for DiscoveryError {
    fn from(message: &str) -> Self {
        Self::Input(message.into())
    }
}

impl std::fmt::Display for DiscoveryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Input(message) => f.write_str(message),
            Self::RejectedEntry {
                name,
                filename,
                diagnostic,
                ..
            } => {
                let SourceDiagnostic::Syntax(diagnostic) = diagnostic.as_ref() else {
                    return write!(
                        f,
                        "{}: source code generation refused module {name}",
                        filename.display()
                    );
                };
                let message = match &diagnostic.args {
                    SyntaxErrorArgs::Message(message)
                    | SyntaxErrorArgs::Located { message, .. } => message,
                };
                let exception = match diagnostic.kind {
                    SyntaxErrorKind::Syntax => "SyntaxError",
                    SyntaxErrorKind::Indentation => "IndentationError",
                    SyntaxErrorKind::Tab => "TabError",
                };
                write!(
                    f,
                    "{}: {exception}: {message} (module {name})",
                    filename.display()
                )
            }
        }
    }
}

impl std::error::Error for DiscoveryError {}

enum EntrySelection<'a> {
    File(&'a Path, &'a FileEntry),
    Module(&'a [(ModuleName, ModuleEntry)]),
}

impl DiscoveryStage<'_> {
    fn rejected_entry(
        &self,
        name: String,
        cwd: &Path,
        target: TargetMinor,
        plan: &SearchPlan,
        selection: EntrySelection<'_>,
    ) -> DiscoveryError {
        let rejected = &self.refused[name.as_str()];
        if let Err(error) = (|| -> Result<(), String> {
            if let EntrySelection::Module(entries) = selection {
                let mut resolver =
                    FilesystemResolver::new(cwd, target).map_err(|error| error.to_string())?;
                let search = resolver.search_plan(plan);
                validate_module_entries(&search, entries)?;
                let current = search.resolve(&name).map_err(|error| error.to_string())?;
                if !matches!(current, FilesystemProvider::Source { file, is_package }
                    if file == rejected.capture.path() && is_package == rejected.is_package)
                {
                    return Err(format!(
                        "entry source provider changed during diagnosis: {name}"
                    ));
                }
            } else if let EntrySelection::File(selector, admitted) = selection {
                validate_file_entry(
                    plan,
                    cwd,
                    self.sdk_sources.source_root(),
                    selector,
                    admitted,
                )?;
            }
            if !rejected.capture.is_current() {
                return Err(format!(
                    "source changed during diagnosis: {}",
                    rejected.capture.path().display()
                ));
            }
            Ok(())
        })() {
            return error.into();
        }
        DiscoveryError::RejectedEntry {
            name,
            filename: rejected
                .view
                .logical_filename
                .as_deref()
                .unwrap_or_else(|| rejected.capture.path())
                .to_path_buf(),
            diagnostic: Arc::clone(&rejected.diagnostic),
            capture: Arc::clone(&rejected.capture),
        }
    }
}

pub(super) fn discover(
    session: &mut OwnerSession,
    resolver: &mut FilesystemResolver,
    request: DiscoveryRequest<'_>,
    // A located source may be excluded before it is opened. An error aborts
    // the revision and never becomes a missing provider.
    mut source_policy: impl FnMut(&str, &Path, bool) -> Result<Option<SourceBinding>, String>,
    mut diagnose: impl FnMut(RejectedSource<'_>) -> Option<SourceAssessment>,
) -> Result<DiscoveredSources, DiscoveryError> {
    let DiscoveryRequest {
        plan,
        entries,
        support,
        target,
        platform,
        prior,
        fixed,
        admission,
        sdk_sources,
        plan_lowering,
        diagnostic_authority,
    } = request;
    if resolver.target() != target {
        return Err("filesystem resolver and compiler target disagree".into());
    }
    let cwd = resolver.cwd().to_path_buf();
    let mut key = CompilationCacheKey::new(b"resident-filesystem-resolver-scope");
    key.field(
        b"cwd",
        cwd.to_str()
            .ok_or("non-UTF-8 resolver working directory")?
            .as_bytes(),
    );
    key.field(b"target", &[target.minor()]);
    if let Some(platform) = platform {
        key.field(b"platform", platform.as_bytes());
    }
    for (package, extent, roots) in
        std::iter::once(("", SearchExtent::Subtree, plan.default_roots()))
            .chain(plan.package_roots())
    {
        key.field(
            match extent {
                SearchExtent::Module => b"module",
                SearchExtent::Subtree => b"package",
            },
            package.as_bytes(),
        );
        for root in roots {
            let root = root
                .to_str()
                .ok_or_else(|| format!("non-UTF-8 resolver root {}", root.display()))?;
            key.field(b"root", root.as_bytes());
        }
    }
    for (name, root) in plan.package_aliases() {
        let root = root
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 resolver alias root {}", root.display()))?;
        key.field(b"alias-name", name.as_str().as_bytes());
        key.field(b"alias-root", root.as_bytes());
    }
    let context = key.finish_hex();
    let next_slot = prior.map_or(0, |prior| prior.next_slot);
    let prior = prior.filter(|prior| prior.context == context);
    let mut stage = DiscoveryStage {
        sources: BTreeMap::new(),
        refused: BTreeMap::new(),
        namespaces: BTreeMap::new(),
        native_artifacts: BTreeMap::new(),
        providers: BTreeMap::new(),
        resolved: BTreeMap::new(),
        work: VecDeque::new(),
        scheduled: BTreeSet::new(),
        entry_slots: BTreeSet::new(),
        entry_packages: BTreeSet::new(),
        closed_native_imports: BTreeSet::new(),
        context,
        next_slot,
        prior,
        fixed,
        sdk_sources,
        admission,
        diagnostic_authority,
        diagnose: &mut diagnose,
    };
    let search = resolver.search_plan(plan);
    let mut root_slots =
        Vec::with_capacity(entries.len() + support.core.len() + support.explicit.len());
    let mut support_roots: BTreeMap<SupportRole, BTreeSet<ModuleId>> = BTreeMap::new();
    let mut entry_modules = Vec::new();
    let mut entry_files = Vec::new();
    let mut entry_names = Vec::new();
    for entry in entries {
        let mut parents = Vec::new();
        let (source, policy, selection) = match entry {
            DiscoveryEntry::File(selector) => {
                let selected = plan
                    .file_entry(&cwd, &selector, stage.sdk_sources.source_root())
                    .map_err(|error| error.to_string())?;
                let Some(binding) =
                    source_policy(&selected.name, &selected.file, selected.is_package)?
                else {
                    return Err(format!(
                        "Entry file {} is excluded by the source policy",
                        selector.display()
                    )
                    .into());
                };
                let source = SelectedSource {
                    name: selected.name.clone(),
                    path: selected.file.clone(),
                    is_package: selected.is_package,
                };
                entry_files.push((selector, selected));
                let (selector, admitted) = entry_files.last().expect("file entry was admitted");
                (source, binding, EntrySelection::File(selector, admitted))
            }
            DiscoveryEntry::Module(request) => {
                for parent in import_ancestors(request.as_str()) {
                    let answer = stage.resolve_provider(
                        session,
                        &search,
                        target,
                        &mut source_policy,
                        parent,
                        ProviderUse::Entry,
                    )?;
                    match answer {
                        SourceAdmission::Leaf(_, ProgramLeafKind::RefusedSource) => {
                            return Err(stage.rejected_entry(
                                parent.to_owned(),
                                &cwd,
                                target,
                                plan,
                                EntrySelection::Module(&[]),
                            ));
                        }
                        SourceAdmission::ObservedAbsent | SourceAdmission::PolicyExcluded => {
                            return Err(format!(
                                "Entry module {request} has no provider for {parent}"
                            )
                            .into());
                        }
                        _ => parents.push((parent.to_owned(), answer)),
                    }
                }
                let admitted = search
                    .module_entry(&request)
                    .map_err(|error| error.to_string())?
                    .ok_or_else(|| format!("Entry module not found: {request}"))?;
                let name = admitted.name.as_str();
                if name != request.as_str() {
                    let parent = request.as_str();
                    let answer = stage.resolve_provider(
                        session,
                        &search,
                        target,
                        &mut source_policy,
                        parent,
                        ProviderUse::Entry,
                    )?;
                    match answer {
                        SourceAdmission::Leaf(_, ProgramLeafKind::RefusedSource) => {
                            return Err(stage.rejected_entry(
                                parent.to_owned(),
                                &cwd,
                                target,
                                plan,
                                EntrySelection::Module(&[(request, admitted)]),
                            ));
                        }
                        SourceAdmission::ObservedAbsent | SourceAdmission::PolicyExcluded => {
                            return Err(format!(
                                "Entry module {name} has no provider for {parent}"
                            )
                            .into());
                        }
                        _ => parents.push((parent.to_owned(), answer)),
                    }
                }
                let Some(binding) = source_policy(name, &admitted.file, admitted.is_package)?
                else {
                    return Err(
                        format!("Entry module {request} is excluded by the source policy").into(),
                    );
                };
                let source = SelectedSource {
                    name: name.to_owned(),
                    path: admitted.file.clone(),
                    is_package: admitted.is_package,
                };
                entry_modules.push((request, admitted));
                let admitted = entry_modules.last().expect("module entry was admitted");
                (
                    source,
                    binding,
                    EntrySelection::Module(std::slice::from_ref(admitted)),
                )
            }
        };
        let name = source.name.clone();
        let SourceAdmission::Admitted(id) = stage.admit_source(session, target, source, policy)?
        else {
            return Err(stage.rejected_entry(name, &cwd, target, plan, selection));
        };
        if let Some(root) = match selection {
            EntrySelection::File(_, entry) => entry.package_root.as_ref(),
            EntrySelection::Module(entries) => entries
                .last()
                .and_then(|(_, entry)| entry.package_root.as_ref()),
        } {
            stage.entry_packages.insert(root.clone());
        }
        for (parent, answer) in parents {
            stage
                .providers
                .entry(id)
                .or_default()
                .entry(parent.as_str().into())
                .or_insert(answer);
            if let SourceAdmission::Admitted(parent_id) = answer {
                root_slots.push(parent_id);
                stage.schedule_initializer(&parent, parent_id);
            }
        }
        root_slots.push(id);
        stage.entry_slots.insert(id);
        entry_names.push(name.clone());
        stage.schedule_initializer(&name, id);
    }
    for (role, seeds) in [
        (SupportRole::Explicit, support.explicit),
        (SupportRole::Core, support.core),
    ] {
        for seed in seeds {
            let id = stage.add_support_root(
                session,
                &search,
                target,
                &mut source_policy,
                &mut root_slots,
                seed,
            )?;
            support_roots.entry(role).or_default().insert(id);
        }
    }
    #[cfg(test)]
    let mut settling_passes = 0;
    #[cfg(test)]
    let mut lowering_plans = 0;
    let mut reached_writes = namespace::ReachedWrites::default();
    let mut native_premise = None;
    loop {
        stage.close_initializers(session, &search, target, platform, &mut source_policy)?;
        // Extension code is opaque at admission. Include its writes before
        // solving import demands, including any newly admitted support roots.
        let scope = (stage.native_artifacts.len(), stage.sources.len());
        if scope.0 != 0 && native_premise != Some(scope) {
            namespace::close(&mut stage, &mut reached_writes, None)?;
            native_premise = Some(scope);
        }
        #[cfg(test)]
        {
            settling_passes += 1;
        }
        let answer = stage.with_catalog(target, platform, |catalog| {
            session
                .program
                .cache
                .settle_resident(catalog, &root_slots, &mut session.evaluation)
                .map_err(|error| format!("filesystem source demand: {error:?}"))
        })?;
        let mut pending = answer.pending_providers().peekable();
        let providers_pending = pending.peek().is_some();
        let spawn_root = support.spawn.filter(|_| {
            !providers_pending
                && !support_roots.contains_key(&SupportRole::Spawn)
                && needs_spawn(&answer)
        });
        let settled = !providers_pending && spawn_root.is_none();
        let native_imports = if settled {
            stage.pending_native_imports(&answer)
        } else {
            VecDeque::new()
        };
        let entry_reads =
            if settled && native_imports.is_empty() && !stage.admission.external_roots.is_empty() {
                answer
                    .reached_providers()
                    .filter_map(|(importer, name, admission)| {
                        (admission == SourceAdmission::PolicyExcluded
                            && stage.entry_slots.contains(&importer)
                            && matches!(
                                stage.resolved.get(name),
                                Some(ProviderSelection::ExcludedSource { external: true, .. })
                            ))
                        .then_some((importer, name))
                    })
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
        if let Some(spawn) = spawn_root {
            let id = stage.add_support_root(
                session,
                &search,
                target,
                &mut source_policy,
                &mut root_slots,
                spawn,
            )?;
            support_roots
                .entry(SupportRole::Spawn)
                .or_default()
                .insert(id);
            continue;
        }
        if pending.peek().is_none() {
            drop(pending);
            let mut native_roots = BTreeSet::new();
            if !native_imports.is_empty() {
                stage.close_native_imports(
                    session,
                    &search,
                    target,
                    &mut source_policy,
                    native_imports,
                    &mut native_roots,
                )?;
                for &root in &native_roots {
                    if !root_slots.contains(&root) {
                        root_slots.push(root);
                    }
                }
                support_roots
                    .entry(SupportRole::NativeRuntime)
                    .or_default()
                    .extend(native_roots);
                continue;
            }
            if !entry_reads.is_empty() {
                for (importer, name) in entry_reads {
                    if let SourceAdmission::Admitted(id) = stage.resolve(
                        session,
                        &search,
                        target,
                        &mut source_policy,
                        name,
                        ImportSite {
                            importer,
                            reached: true,
                        },
                    )? {
                        stage.schedule_initializer(name, id);
                    }
                }
                continue;
            }
            // Closure can expose new writers. Widen the held inputs and
            // let the resident solver re-evaluate just the affected reads.
            let Some(redirects) = namespace::close(&mut stage, &mut reached_writes, Some(&answer))?
            else {
                continue;
            };
            if !support.machinery.is_empty()
                && !support_roots.contains_key(&SupportRole::ImportMachinery)
                && reached_writes.needs_machinery(
                    &answer,
                    &stage.sources,
                    support.machinery_implementation,
                )
            {
                for root in support.machinery {
                    let id = stage.add_support_root(
                        session,
                        &search,
                        target,
                        &mut source_policy,
                        &mut root_slots,
                        root,
                    )?;
                    support_roots
                        .entry(SupportRole::ImportMachinery)
                        .or_default()
                        .insert(id);
                }
                continue;
            }
            let lowering = if plan_lowering {
                #[cfg(test)]
                {
                    lowering_plans += 1;
                }
                let selected = answer
                    .demand()
                    .modules
                    .iter()
                    .map(|(&id, module)| (id, module.providers()))
                    .collect();
                Some(stage.with_catalog(target, platform, |catalog| {
                    session
                        .program
                        .cache
                        .plan_lowering(catalog, &selected)
                        .map_err(|error| format!("filesystem lowering schedule: {error:?}"))
                })?)
            } else {
                None
            };
            if let Some(plan) = &lowering
                && !plan.provider_queries.is_empty()
            {
                // Lowering also reads providers from dormant definitions.
                // Admit their facts without scheduling an initializer.
                for (&importer, names) in &plan.provider_queries {
                    for name in names {
                        // Names are sorted, so this batch can establish the
                        // parent's refusal before requesting any of its children.
                        if import_ancestors(name).any(|parent| {
                            names.contains(parent) && stage.refused.contains_key(parent)
                        }) {
                            continue;
                        }
                        stage.resolve(
                            session,
                            &search,
                            target,
                            &mut source_policy,
                            name,
                            ImportSite {
                                importer,
                                reached: false,
                            },
                        )?;
                    }
                }
                continue;
            }
            stage.validate_import_admission(&answer)?;
            return Ok(DiscoveredSources {
                program: answer,
                redirects,
                lowering,
                sources: stage.sources,
                refused: stage.refused,
                namespaces: stage.namespaces,
                native_artifacts: stage.native_artifacts,
                support_roots,
                providers: stage.providers,
                resolved: stage.resolved,
                sdk_root: stage.sdk_sources.root().map(Path::to_path_buf),
                stdlib_source_root: stage.sdk_sources.source_root().map(Path::to_path_buf),
                cwd,
                target,
                diagnostic_authority,
                search: plan.clone(),
                entry_names,
                entry_modules,
                entry_files,
                context: stage.context,
                next_slot: stage.next_slot,
                #[cfg(test)]
                settling_passes,
                #[cfg(test)]
                lowering_plans,
            });
        }
        for query in pending {
            let answer = stage.resolve(
                session,
                &search,
                target,
                &mut source_policy,
                query.name,
                ImportSite {
                    importer: query.importer,
                    reached: query.reached_by_import,
                },
            )?;
            if query.reached_by_import
                && let SourceAdmission::Admitted(id) = answer
            {
                stage.schedule_initializer(query.name, id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend_process::syntax_facts::text_key;
    use sha2::{Digest, Sha256};
    use std::fs;

    fn link_directory(root: &Path, alias: &Path, target: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join(target), root.join(alias)).unwrap();
        #[cfg(windows)]
        {
            let output = std::process::Command::new("cmd.exe")
                .current_dir(root)
                .args(["/d", "/c", "mklink", "/J"])
                .arg(alias)
                .arg(target)
                .output()
                .unwrap();
            assert!(output.status.success(), "junction fixture: {output:?}");
        }
    }

    fn unlink_directory(path: &Path) {
        #[cfg(unix)]
        fs::remove_file(path).unwrap();
        #[cfg(windows)]
        fs::remove_dir(path).unwrap();
    }

    fn unsealed(name: &str) -> SourceBinding {
        SourceBinding {
            logical_filename: None,
            pinned: None,
            support_roots: Vec::new(),
            analysis: SourceAnalysis {
                context: Some(name.into()),
                canonical_imports: true,
                native_class_preparation: false,
                premise: Arc::new(wire::OwnerScanPremise {
                    foreign_writes: Some(Vec::new()),
                    foreign_universe: Some(Vec::new()),
                    noncanonical_imports: Vec::new(),
                    member_writes: vec![0; 3],
                    entry_member_writes: vec![0; 3],
                    normal_none_intrinsics: vec![0; 4],
                    code_rebinding: false,
                    opaque_activation_sources: None,
                }),
            },
        }
    }

    #[test]
    fn repeated_source_admission_requires_the_same_view_and_analysis() {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum Change {
            None,
            Filename,
            Support,
            Analysis,
        }
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let path = cwd.join("app.py");
        fs::write(&path, "def keep():\n    return 1\n").unwrap();
        let target = TargetMinor::Py315;
        let plan = SearchPlan::new(vec![cwd.clone()]);
        for change in [
            Change::None,
            Change::Filename,
            Change::Support,
            Change::Analysis,
        ] {
            let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
            let mut session = OwnerSession::default();
            let mut admissions = 0;
            let result = discover(
                &mut session,
                &mut resolver,
                DiscoveryRequest {
                    plan: &plan,
                    entries: vec![
                        DiscoveryEntry::File(path.clone()),
                        DiscoveryEntry::File(path.clone()),
                    ],
                    support: SupportRoots::default(),
                    target,
                    platform: None,
                    prior: None,
                    fixed: &BTreeMap::new(),
                    admission: &SourceAdmissionPolicy::default(),
                    sdk_sources: SdkSources::Checkout(None),
                    plan_lowering: true,
                    diagnostic_authority: [0; 32],
                },
                |name, _, _| {
                    let mut binding = unsealed(name);
                    if admissions == 1 {
                        match change {
                            Change::Filename => binding.logical_filename = Some("other.py".into()),
                            Change::Support => binding.support_roots.push("keep".into()),
                            Change::Analysis => {
                                binding.analysis.canonical_imports =
                                    !binding.analysis.canonical_imports
                            }
                            Change::None => {}
                        }
                    }
                    admissions += 1;
                    Ok(Some(binding))
                },
                |_| panic!("the source is valid for both selectors"),
            );
            assert_eq!(admissions, 2);
            if change != Change::None {
                assert!(
                    matches!(result, Err(DiscoveryError::Input(error))
                    if error == "conflicting providers for app"),
                    "{change:?}"
                );
            } else {
                assert_eq!(result.unwrap().sources.len(), 1);
            }
        }
    }

    #[test]
    fn excluded_sources_stay_unopened_and_keep_their_provider_fence() {
        let scratch = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(scratch.path()).unwrap();
        let vendor = cwd.join("vendor");
        fs::create_dir(&vendor).unwrap();
        fs::write(vendor.join("dep.py"), "def invalid(\n").unwrap();
        let entry = cwd.join("app.py");
        fs::write(&entry, "import dep\n").unwrap();
        let plan = SearchPlan::new(vec![cwd.clone(), vendor.clone()]);
        let target = TargetMinor::Py315;
        let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
        let mut session = OwnerSession::default();
        let run = |session: &mut OwnerSession,
                   resolver: &mut FilesystemResolver,
                   prior: Option<&DiscoveredSources>| {
            discover(
                session,
                resolver,
                DiscoveryRequest {
                    plan: &plan,
                    entries: vec![DiscoveryEntry::File(entry.clone())],
                    support: SupportRoots::default(),
                    target,
                    platform: None,
                    prior,
                    fixed: &BTreeMap::new(),
                    admission: &SourceAdmissionPolicy::default(),
                    sdk_sources: SdkSources::Checkout(None),
                    plan_lowering: true,
                    diagnostic_authority: [0; 32],
                },
                |name, path, _| Ok((!path.starts_with(&vendor)).then(|| unsealed(name))),
                |_| panic!("a policy-excluded source must not reach the parser"),
            )
            .unwrap()
        };
        let excluded = run(&mut session, &mut resolver, None);
        let app = excluded.sources["app"].input.id;
        assert_eq!(
            excluded.providers[&app]["dep"],
            SourceAdmission::PolicyExcluded
        );
        assert!(!excluded.sources.contains_key("dep"));
        assert!(excluded.refused.is_empty());
        excluded.validate().unwrap();

        let shadow = cwd.join("dep.py");
        fs::write(&shadow, "pass\n").unwrap();
        assert_eq!(
            excluded.validate().unwrap_err(),
            "filesystem provider changed during build: dep"
        );
        resolver.synchronize(std::slice::from_ref(&shadow)).unwrap();
        let admitted = run(&mut session, &mut resolver, Some(&excluded));
        assert_eq!(admitted.sources["dep"].capture.path(), shadow);
        assert_eq!(
            admitted.providers[&app]["dep"],
            SourceAdmission::Admitted(admitted.sources["dep"].input.id)
        );
        admitted.validate().unwrap();
    }

    #[test]
    fn profile_roots_and_reached_spawn_share_the_execution_graph() {
        let scratch = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(scratch.path()).unwrap();
        for package in ["included", "multiprocessing"] {
            fs::create_dir_all(cwd.join(package)).unwrap();
            fs::write(cwd.join(package).join("__init__.py"), "pass\n").unwrap();
        }
        for (path, source) in [
            ("included/child.py", "pass\n"),
            ("foundation.py", "import core_dependency\n"),
            ("core_dependency.py", "pass\n"),
            ("multiprocessing_extra.py", "pass\n"),
            ("multiprocessing/spawn.py", "import spawn_dependency\n"),
            ("spawn_dependency.py", "pass\n"),
        ] {
            fs::write(cwd.join(path), source).unwrap();
        }
        let path = cwd.join("app.py");
        let dormant = "import multiprocessing_extra\ndef invoke():\n    import multiprocessing\n";
        fs::write(&path, dormant).unwrap();
        let target = TargetMinor::Py315;
        let mut session = OwnerSession::default();
        let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
        let plan = SearchPlan::new(vec![cwd.clone()]);
        let name = |name| ModuleName::new_static(name).unwrap();
        let explicit = [name("included.child")];
        let core = [name("foundation")];
        let missing = [name("missing")];
        let spawn = name("multiprocessing.spawn");
        let run =
            |session: &mut OwnerSession, resolver: &mut FilesystemResolver, prior, core, spawn| {
                discover(
                    session,
                    resolver,
                    DiscoveryRequest {
                        plan: &plan,
                        entries: vec![DiscoveryEntry::File(path.clone())],
                        support: SupportRoots {
                            explicit: &explicit,
                            core,
                            spawn,
                            ..SupportRoots::default()
                        },
                        target,
                        platform: None,
                        prior,
                        fixed: &BTreeMap::new(),
                        admission: &SourceAdmissionPolicy::default(),
                        sdk_sources: SdkSources::Checkout(None),
                        plan_lowering: true,
                        diagnostic_authority: [0; 32],
                    },
                    |name, _, _| Ok(Some(unsealed(name))),
                    |_| panic!("valid sources need no diagnostic"),
                )
            };
        let cold = run(&mut session, &mut resolver, None, &core[..], Some(&spawn)).unwrap();
        let names_in_demand = |answer: &DiscoveredSources| {
            answer
                .program
                .demand()
                .modules
                .keys()
                .map(|id| answer.program.source(*id).unwrap().name().to_owned())
                .collect::<BTreeSet<_>>()
        };
        let names = names_in_demand(&cold);
        for name in [
            "included",
            "included.child",
            "foundation",
            "core_dependency",
            "multiprocessing_extra",
        ] {
            assert!(names.contains(name), "missing {name}");
        }
        assert_eq!(
            cold.support_roots[&SupportRole::Explicit],
            BTreeSet::from([cold.sources["included.child"].input.id])
        );
        assert_eq!(
            cold.support_roots[&SupportRole::Core],
            BTreeSet::from([cold.sources["foundation"].input.id])
        );
        assert!(!names.contains("multiprocessing"));
        assert!(!cold.support_roots.contains_key(&SupportRole::Spawn));
        assert!(cold.lowering_projection().is_some());

        fs::write(&path, format!("{dormant}invoke()\n")).unwrap();
        resolver.synchronize(std::slice::from_ref(&path)).unwrap();
        let activated = run(
            &mut session,
            &mut resolver,
            Some(&cold),
            &core,
            Some(&spawn),
        )
        .unwrap();
        let names = names_in_demand(&activated);
        assert!(names.contains("multiprocessing.spawn"));
        assert!(names.contains("spawn_dependency"));
        assert_eq!(
            activated.support_roots[&SupportRole::Spawn],
            BTreeSet::from([activated.sources["multiprocessing.spawn"].input.id])
        );
        activated.validate().unwrap();

        let disabled = run(&mut session, &mut resolver, Some(&activated), &core, None).unwrap();
        assert!(!disabled.support_roots.contains_key(&SupportRole::Spawn));
        assert!(!names_in_demand(&disabled).contains("spawn_dependency"));
        assert!(matches!(
            run(&mut session, &mut resolver, Some(&disabled), &missing, None),
            Err(DiscoveryError::Input(message)) if message == "required support module has no source: missing"
        ));
    }

    #[test]
    fn filesystem_refused_package_blocks_child_until_repaired() {
        assert_refused_package_blocks_child(
            "try:\n    import broken.child\nexcept SyntaxError:\n    pass\n",
            false,
        );
    }

    #[test]
    fn filesystem_lowering_stops_at_refused_package_until_repaired() {
        assert_refused_package_blocks_child("def dormant():\n    import broken.child\n", true);
    }

    fn assert_refused_package_blocks_child(entry_text: &str, plan_lowering: bool) {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let entry = cwd.join("app.py");
        let package = cwd.join("broken");
        let init = package.join("__init__.py");
        let child = package.join("child.py");
        let invalid = b"\xef\xbb\xbfvalue = '\xff'\n";
        fs::write(&entry, entry_text).unwrap();
        fs::create_dir(&package).unwrap();
        fs::write(&init, invalid).unwrap();
        fs::write(&child, "value = 19\n").unwrap();
        let logical_filename = PathBuf::from("logical/__init__.py");
        let diagnostic = || {
            SyntaxDiagnostic {
            kind: SyntaxErrorKind::Syntax,
            args: SyntaxErrorArgs::Located {
                message: "Non-UTF-8 code starting with '\\xff' on line 1, but no encoding declared; see https://peps.python.org/pep-0263/ for details".into(),
                location: SyntaxLocation {
                    filename: None,
                    lineno: Some(1),
                    offset: Some(10),
                    text: Some("value = '�'".into()),
                },
                end: Some((Some(1), Some(10))),
            },
            overrides: Box::new([SyntaxOverride::Filename(Some(
                logical_filename.to_str().unwrap().into(),
            ))]),
        }
        };
        let classifications = std::cell::Cell::new(0);
        let authority = [1; 32];
        let target = TargetMinor::Py315;
        let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
        let mut session = OwnerSession::default();
        let run = |session: &mut OwnerSession,
                   resolver: &mut FilesystemResolver,
                   prior,
                   diagnose: bool,
                   expected_sha256: Option<[u8; 32]>,
                   diagnostic_authority| {
            let members = expected_sha256
                .map(|digest| BTreeMap::from([(PathBuf::from("__init__.py"), digest)]));
            let sdk_sources = match &members {
                Some(members) => SdkSources::Installed {
                    root: &package,
                    members,
                },
                None => SdkSources::Checkout(None),
            };
            discover(
                session,
                resolver,
                DiscoveryRequest {
                    support: SupportRoots::default(),
                    plan: &SearchPlan::new(vec![cwd.clone()]),
                    entries: vec![DiscoveryEntry::File(entry.clone())],
                    target,
                    platform: None,
                    prior,
                    fixed: &BTreeMap::new(),
                    admission: &SourceAdmissionPolicy::default(),
                    sdk_sources,
                    plan_lowering,
                    diagnostic_authority,
                },
                |name, _, _| {
                    let mut source = unsealed(name);
                    if name == "broken" {
                        source.logical_filename = Some(logical_filename.clone());
                    }
                    Ok(Some(source))
                },
                |rejected| {
                    classifications.set(classifications.get() + 1);
                    assert_eq!(rejected.capture.path(), init);
                    assert_eq!(rejected.logical_filename, logical_filename);
                    assert_eq!(rejected.target, target);
                    match rejected.rejection {
                        SyntaxRejection::Decode { bytes, cause } => {
                            assert_eq!(bytes, invalid);
                            assert_eq!(cause.kind(), std::io::ErrorKind::InvalidData);
                        }
                        SyntaxRejection::Parse { .. } => panic!("invalid bytes reached the parser"),
                    }
                    diagnose.then(|| SourceAssessment::Refused(diagnostic()))
                },
            )
        };
        assert!(run(&mut session, &mut resolver, None, false, None, authority).is_err());
        assert_eq!(classifications.get(), 1);
        let mismatched = run(
            &mut session,
            &mut resolver,
            None,
            true,
            Some([0; 32]),
            authority,
        )
        .err()
        .unwrap();
        assert!(
            mismatched
                .to_string()
                .contains("SDK source differs from its manifest")
        );
        assert_eq!(classifications.get(), 1);
        let first = run(&mut session, &mut resolver, None, true, None, authority).unwrap();
        assert_eq!(classifications.get(), 2);
        first.validate().unwrap();
        let app = first.sources["app"].input.id;
        let refused = first.refused["broken"].id;
        assert_eq!(
            first.providers[&app]["broken"],
            SourceAdmission::Leaf(refused, ProgramLeafKind::RefusedSource)
        );
        assert_eq!(
            first.refused["broken"].capture.sha256(),
            &<[u8; 32]>::from(Sha256::digest(invalid))
        );
        assert_eq!(
            *first.refused["broken"].diagnostic,
            SourceDiagnostic::Syntax(diagnostic())
        );
        assert!(!first.resolved.contains_key("broken.child"));
        assert_eq!(first.program.pending_providers().count(), 0);
        if plan_lowering {
            let lowering = first.lowering.as_ref().unwrap();
            assert!(lowering.provider_queries.is_empty());
            assert_eq!(lowering.dependencies[&app], BTreeSet::from([refused]));
            assert_eq!(first.program.demand().modules.len(), 1);
            let projection = first.lowering_projection().unwrap();
            let [module] = projection.modules.as_slice() else {
                panic!("the refused package cannot gain a source lowering job");
            };
            assert_eq!(module.name, "app");
            assert_eq!(module.source_key, first.sources["app"].input.key);
            assert_eq!(module.dependencies, ["broken"]);
            assert!(module.provider_queries.is_empty());
        }

        let unchanged = run(
            &mut session,
            &mut resolver,
            Some(&first),
            false,
            None,
            authority,
        )
        .unwrap();
        assert_eq!(classifications.get(), 2);
        assert!(Arc::ptr_eq(
            &first.refused["broken"].diagnostic,
            &unchanged.refused["broken"].diagnostic
        ));
        assert!(Arc::ptr_eq(&first.program, &unchanged.program));
        assert!(Arc::ptr_eq(
            &first.refused["broken"].capture,
            &unchanged.refused["broken"].capture
        ));
        assert!(
            run(
                &mut session,
                &mut resolver,
                Some(&unchanged),
                false,
                None,
                [2; 32]
            )
            .is_err()
        );
        assert_eq!(classifications.get(), 3);

        fs::write(&init, "value = 17\n").unwrap();
        resolver.synchronize(std::slice::from_ref(&init)).unwrap();
        assert!(unchanged.validate().is_err());
        let repaired = run(
            &mut session,
            &mut resolver,
            Some(&unchanged),
            false,
            None,
            authority,
        )
        .unwrap();
        assert_eq!(classifications.get(), 3);
        repaired.validate().unwrap();
        assert!(repaired.refused.is_empty());
        assert_eq!(
            repaired.providers[&app]["broken.child"],
            SourceAdmission::Admitted(repaired.sources["broken.child"].input.id)
        );
        if plan_lowering {
            let lowering = repaired.lowering.as_ref().unwrap();
            let parent = repaired.sources["broken"].input.id;
            let child = repaired.sources["broken.child"].input.id;
            assert!(lowering.provider_queries.is_empty());
            assert_eq!(lowering.dependencies[&app], BTreeSet::from([parent, child]));
            assert_eq!(repaired.program.demand().modules.len(), 1);
            let projection = repaired.lowering_projection().unwrap();
            assert_eq!(
                projection.modules[0].dependencies,
                ["broken", "broken.child"]
            );
        }
    }

    #[test]
    fn entry_diagnostic_keeps_target_and_logical_filename() {
        assert_entry_diagnostic(DiagnosticChange::None);
    }

    #[test]
    fn entry_diagnostic_refuses_a_changed_physical_generation() {
        assert_entry_diagnostic(DiagnosticChange::Contents);
    }

    #[test]
    fn entry_diagnostic_refuses_a_changed_file_selector() {
        assert_entry_diagnostic(DiagnosticChange::Selector);
    }

    #[derive(Clone, Copy)]
    enum DiagnosticChange {
        None,
        Contents,
        Selector,
    }

    fn assert_entry_diagnostic(change: DiagnosticChange) {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let original = cwd.join("original");
        let alias = Path::new("candidate");
        let path = original.join("entry.py");
        let selector = cwd.join(alias).join("entry.py");
        let logical = PathBuf::from("logical/__init__.py");
        let code = "def f():\r\npass\r\n";
        fs::create_dir(&original).unwrap();
        fs::write(&path, code).unwrap();
        link_directory(&cwd, alias, Path::new("original"));
        let target = TargetMinor::Py315;
        let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
        let mut session = OwnerSession::default();
        let result = discover(
            &mut session,
            &mut resolver,
            DiscoveryRequest {
                support: SupportRoots::default(),
                plan: &SearchPlan::new(vec![original]),
                entries: vec![DiscoveryEntry::File(selector.clone())],
                target,
                platform: None,
                prior: None,
                fixed: &BTreeMap::new(),
                admission: &SourceAdmissionPolicy::default(),
                sdk_sources: SdkSources::Checkout(None),
                plan_lowering: true,
                diagnostic_authority: [0; 32],
            },
            |name, selected, _| {
                assert_eq!(
                    name, "entry",
                    "an invalid entry cannot discover other imports"
                );
                assert_eq!(selected, path);
                let mut binding = unsealed(name);
                binding.logical_filename = Some(logical.clone());
                Ok(Some(binding))
            },
            |request| {
                assert_eq!(request.capture.path(), path);
                assert_eq!(
                    request.capture.sha256(),
                    &<[u8; 32]>::from(Sha256::digest(code))
                );
                assert_eq!(request.logical_filename, logical);
                assert_eq!(request.target, target);
                let SyntaxRejection::Parse {
                    text,
                    cause: ProgramSourceRefusal::Parse(_),
                } = request.rejection
                else {
                    panic!("expected a grammar rejection");
                };
                assert_eq!(text, "def f():\npass\n");
                match change {
                    DiagnosticChange::None => {}
                    DiagnosticChange::Contents => fs::write(&path, "pass\n").unwrap(),
                    DiagnosticChange::Selector => {
                        let replacement = Path::new("replacement");
                        fs::create_dir(cwd.join(replacement)).unwrap();
                        fs::write(cwd.join(replacement).join("entry.py"), "pass\n").unwrap();
                        unlink_directory(&cwd.join(alias));
                        link_directory(&cwd, alias, replacement);
                    }
                }
                Some(SourceAssessment::Refused(SyntaxDiagnostic {
                    kind: SyntaxErrorKind::Indentation,
                    args: SyntaxErrorArgs::Located {
                        message: "expected an indented block after function definition on line 1"
                            .into(),
                        location: SyntaxLocation {
                            filename: Some(logical.display().to_string()),
                            lineno: Some(2),
                            offset: Some(1),
                            text: Some("pass\n".into()),
                        },
                        end: Some((Some(2), Some(5))),
                    },
                    overrides: Box::new([]),
                }))
            },
        );
        let stale_message = match change {
            DiagnosticChange::None => None,
            DiagnosticChange::Contents => Some("source changed during diagnosis"),
            DiagnosticChange::Selector => Some("entry file changed during build"),
        };
        if let Some(stale_message) = stale_message {
            assert!(matches!(result, Err(DiscoveryError::Input(message))
                if message.contains(stale_message)));
            return;
        }
        let Some(error @ DiscoveryError::RejectedEntry { .. }) = result.err() else {
            panic!("the entry must return a typed syntax diagnostic");
        };
        assert_eq!(
            error.to_string(),
            "logical/__init__.py: IndentationError: expected an indented block after function definition on line 1 (module entry)"
        );
        let DiscoveryError::RejectedEntry {
            name,
            filename,
            diagnostic,
            ..
        } = error
        else {
            unreachable!();
        };
        assert_eq!(name, "entry");
        assert_eq!(filename, logical);
        let SourceDiagnostic::Syntax(diagnostic) = diagnostic.as_ref() else {
            panic!("expected syntax diagnostic")
        };
        assert_eq!(diagnostic.kind, SyntaxErrorKind::Indentation);
        assert!(diagnostic.overrides.is_empty());
        assert!(matches!(diagnostic.args, SyntaxErrorArgs::Located {
            ref location, end: Some((Some(2), Some(5))), ..
        } if location.text.as_deref() == Some("pass\n")));
    }

    #[test]
    fn module_entry_refuses_its_parent_before_admitting_the_child() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let package = cwd.join("package");
        fs::create_dir(&package).unwrap();
        let init = package.join("__init__.py");
        let child = package.join("child.py");
        fs::write(&init, "):\n").unwrap();
        let target = TargetMinor::Py315;
        let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
        let mut session = OwnerSession::default();
        let plan = SearchPlan::new(vec![cwd]);
        for child_present in [false, true] {
            if child_present {
                fs::write(&child, "def f():\npass\n").unwrap();
                resolver.synchronize(std::slice::from_ref(&child)).unwrap();
            }
            let result = discover(
                &mut session,
                &mut resolver,
                DiscoveryRequest {
                    support: SupportRoots::default(),
                    plan: &plan,
                    entries: vec![DiscoveryEntry::Module(
                        ModuleName::new_static("package.child").unwrap(),
                    )],
                    target,
                    platform: None,
                    prior: None,
                    fixed: &BTreeMap::new(),
                    admission: &SourceAdmissionPolicy::default(),
                    sdk_sources: SdkSources::Checkout(None),
                    plan_lowering: true,
                    diagnostic_authority: [0; 32],
                },
                |name, _, _| {
                    assert_eq!(name, "package", "the child must not be admitted");
                    Ok(Some(unsealed(name)))
                },
                |rejected| {
                    assert_eq!(rejected.capture.path(), init);
                    assert!(matches!(
                        rejected.rejection,
                        SyntaxRejection::Parse { text: "):\n", .. }
                    ));
                    Some(SourceAssessment::Refused(SyntaxDiagnostic {
                        kind: SyntaxErrorKind::Syntax,
                        args: SyntaxErrorArgs::Located {
                            message: "unmatched ')'".into(),
                            location: SyntaxLocation {
                                filename: Some(init.display().to_string()),
                                lineno: Some(1),
                                offset: Some(1),
                                text: Some("):".into()),
                            },
                            end: Some((Some(1), Some(1))),
                        },
                        overrides: Box::new([]),
                    }))
                },
            );
            assert!(
                matches!(result, Err(DiscoveryError::RejectedEntry { name, filename, .. })
                if name == "package" && filename == init)
            );
        }
    }

    #[test]
    fn unavailable_codec_feeds_captured_bytes_to_the_normal_parser() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let path = cwd.join("app.py");
        let raw = b"# coding: utf-7\r\nvalue = '+AOk-'\r\n";
        fs::write(&path, raw).unwrap();
        let target = TargetMinor::Py315;
        let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
        let mut session = OwnerSession::default();
        let plan = SearchPlan::new(vec![cwd]);
        let discover_entry =
            |session: &mut OwnerSession,
             resolver: &mut FilesystemResolver,
             prior,
             diagnostic_authority,
             support_roots: Vec<String>,
             diagnose: &mut dyn FnMut(RejectedSource<'_>) -> Option<SourceAssessment>| {
                discover(
                    session,
                    resolver,
                    DiscoveryRequest {
                        support: SupportRoots::default(),
                        plan: &plan,
                        entries: vec![DiscoveryEntry::File(path.clone())],
                        target,
                        platform: None,
                        prior,
                        fixed: &BTreeMap::new(),
                        admission: &SourceAdmissionPolicy::default(),
                        sdk_sources: SdkSources::Checkout(None),
                        plan_lowering: true,
                        diagnostic_authority,
                    },
                    |name, selected, _| {
                        assert_eq!(selected, path, "the entry has no imports");
                        let mut binding = unsealed(name);
                        binding.support_roots.clone_from(&support_roots);
                        Ok(Some(binding))
                    },
                    diagnose,
                )
            };
        let mut decode = |request: RejectedSource<'_>| {
            assert_eq!(request.capture.path(), path);
            let SyntaxRejection::Decode { bytes, cause } = request.rejection else {
                panic!("expected a codec request");
            };
            assert_eq!(bytes, raw);
            assert_eq!(cause.kind(), std::io::ErrorKind::Unsupported);
            Some(SourceAssessment::Decoded(
                "# coding: utf-7\r\nvalue = 'é'\r\n".into(),
            ))
        };
        let parsed = discover_entry(
            &mut session,
            &mut resolver,
            None,
            [1; 32],
            Vec::new(),
            &mut decode,
        )
        .unwrap();
        parsed.validate().unwrap();
        let AdmittedSource { input, capture, .. } = &parsed.sources["app"];
        assert_eq!(input.key, text_key("# coding: utf-7\nvalue = 'é'\n"));
        assert_eq!(capture.sha256(), &<[u8; 32]>::from(Sha256::digest(raw)));
        let retained = discover_entry(
            &mut session,
            &mut resolver,
            Some(&parsed),
            [1; 32],
            Vec::new(),
            &mut |_| panic!("the unchanged parsed view should be reused"),
        )
        .unwrap();
        assert!(Arc::ptr_eq(capture, &retained.sources["app"].capture));

        let changed_authority = discover_entry(
            &mut session,
            &mut resolver,
            Some(&parsed),
            [2; 32],
            Vec::new(),
            &mut |_| None,
        );
        assert!(matches!(changed_authority, Err(DiscoveryError::Input(_))));

        let new_view = discover_entry(
            &mut session,
            &mut resolver,
            Some(&parsed),
            [1; 32],
            vec!["value".into()],
            &mut decode,
        )
        .unwrap();
        assert_eq!(new_view.sources["app"].input.key, input.key);
        assert_eq!(new_view.sources["app"].capture.sha256(), capture.sha256());
    }

    #[test]
    fn publication_keeps_the_accepted_graph_after_a_shadow_change() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let high = cwd.join("high");
        let low = cwd.join("low");
        fs::create_dir(&high).unwrap();
        fs::create_dir(&low).unwrap();
        let entry = cwd.join("app.py");
        let old = low.join("provider.py");
        let new = high.join("provider.py");
        fs::write(&entry, "import provider\n").unwrap();
        fs::write(&old, "value = 1\n").unwrap();
        let plan = SearchPlan::new(vec![high, low]);
        let target = TargetMinor::Py315;
        let stage = |session: &mut OwnerSession, operation| {
            session
                .stage_filesystem_revision(
                    FilesystemRevisionRequest {
                        operation,
                        cwd: &cwd,
                        graph: DiscoveryRequest {
                            support: SupportRoots::default(),
                            plan: &plan,
                            entries: vec![DiscoveryEntry::File(entry.clone())],
                            target,
                            platform: None,
                            prior: None,
                            fixed: &BTreeMap::new(),
                            admission: &SourceAdmissionPolicy::default(),
                            sdk_sources: SdkSources::Checkout(None),
                            plan_lowering: true,
                            diagnostic_authority: [0; 32],
                        },
                    },
                    |name, _, _| Ok(Some(unsealed(name))),
                    |_| panic!("all files are valid"),
                )
                .unwrap()
        };
        let mut session = OwnerSession::default();
        let original = stage(&mut session, 1);
        let old_graph = Arc::clone(&original.sources);
        session
            .publish_filesystem_revision(original, |fence| fence.commit(|| Ok(())))
            .unwrap();

        // A shadow can appear while the publisher obtains custody.
        // Validation must still reject it before the first write.
        let stale = stage(&mut session, 2);
        assert_eq!(stale.sources.sources["provider"].capture.path(), old);
        assert_eq!(
            session
                .publish_filesystem_revision(stale, |fence| {
                    fs::write(&new, "value = 2\n").unwrap();
                    fence.commit(|| -> Result<(), String> {
                        panic!("a rejected graph cannot publish output")
                    })
                })
                .unwrap_err(),
            "filesystem provider changed during build: provider"
        );
        assert!(Arc::ptr_eq(
            session.filesystem.admitted.as_ref().unwrap(),
            &old_graph
        ));

        let recovered = stage(&mut session, 2);
        assert_eq!(recovered.sources.sources["provider"].capture.path(), new);
        let superseded = stage(&mut session, 2);
        let failed = stage(&mut session, 2);
        assert_eq!(
            session
                .publish_filesystem_revision(failed, |fence| {
                    fence.commit(|| Err::<(), _>("output commit failed".into()))
                })
                .unwrap_err(),
            "output commit failed"
        );
        assert!(Arc::ptr_eq(
            session.filesystem.admitted.as_ref().unwrap(),
            &old_graph
        ));

        session
            .publish_filesystem_revision(recovered, |fence| fence.commit(|| Ok(())))
            .unwrap();
        assert_eq!(
            session
                .publish_filesystem_revision::<()>(superseded, |_| {
                    panic!("a superseded graph cannot publish output")
                })
                .unwrap_err(),
            "filesystem graph has been superseded"
        );
        assert_eq!(session.revisions.slots.len(), 2);
        assert_eq!(
            session.filesystem.admitted.as_ref().unwrap().sources["provider"]
                .capture
                .path(),
            new
        );
    }

    #[test]
    fn selected_file_is_rechecked_under_publication_custody() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let original_root = Path::new("original");
        let replacement_root = Path::new("replacement");
        let alias = Path::new("candidate");
        let old = cwd.join(original_root).join("command.py");
        let replacement = cwd.join(replacement_root).join("command.py");
        let selector = alias.join("command.py");
        fs::create_dir(cwd.join(original_root)).unwrap();
        fs::create_dir(cwd.join(replacement_root)).unwrap();
        fs::write(&old, "value = 1\n").unwrap();
        fs::write(&replacement, "value = 2\n").unwrap();
        link_directory(&cwd, alias, original_root);

        let plan = SearchPlan::new(vec![cwd.clone()]);
        let stage = |session: &mut OwnerSession, operation| {
            session
                .stage_filesystem_revision(
                    FilesystemRevisionRequest {
                        operation,
                        cwd: &cwd,
                        graph: DiscoveryRequest {
                            plan: &plan,
                            entries: vec![DiscoveryEntry::File(selector.clone())],
                            support: SupportRoots::default(),
                            target: TargetMinor::Py315,
                            platform: None,
                            prior: None,
                            fixed: &BTreeMap::new(),
                            admission: &SourceAdmissionPolicy::default(),
                            sdk_sources: SdkSources::Checkout(None),
                            plan_lowering: true,
                            diagnostic_authority: [0; 32],
                        },
                    },
                    |name, _, _| Ok(Some(unsealed(name))),
                    |_| panic!("both sources parse"),
                )
                .unwrap()
        };
        let mut session = OwnerSession::default();
        let staged = stage(&mut session, 1);
        let original = &staged.sources.sources["original.command"].capture;
        assert_eq!(original.path(), old);
        assert!(original.is_current());
        unlink_directory(&cwd.join(alias));
        link_directory(&cwd, alias, replacement_root);
        let error = session
            .publish_filesystem_revision(staged, |fence| {
                fence.commit(|| -> Result<(), String> { panic!("stale file cannot publish") })
            })
            .unwrap_err();
        assert_eq!(
            error,
            format!("entry file changed during build: {}", selector.display())
        );

        let admitted = stage(&mut session, 2);
        assert_eq!(
            admitted.sources.sources["replacement.command"]
                .capture
                .path(),
            replacement
        );
        session
            .publish_filesystem_revision(admitted, |fence| fence.commit(|| Ok(())))
            .unwrap();
    }

    #[test]
    fn module_entry_admission_and_publication_share_the_import_resolver() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let source = cwd.join("vendor");
        fs::create_dir(&source).unwrap();
        fs::create_dir(cwd.join("logical")).unwrap();
        fs::write(cwd.join("logical/__init__.py"), "root = True\n").unwrap();
        let init = source.join("__init__.py");
        fs::write(
            source.join("helper.py"),
            "def replace(frame):\n    frame.f_locals['x'] = 1\n",
        )
        .unwrap();
        let main = source.join("__main__.py");
        fs::write(&init, "value = 1\n").unwrap();
        let mut plan = SearchPlan::new(vec![cwd.clone()]);
        plan.alias_package("logical.vendor", source).unwrap();
        let target = TargetMinor::Py315;
        let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
        let mut session = OwnerSession::default();
        let fixed = BTreeMap::new();
        let run = |session: &mut OwnerSession, resolver: &mut FilesystemResolver, prior| {
            discover(
                session,
                resolver,
                DiscoveryRequest {
                    support: SupportRoots::default(),
                    plan: &plan,
                    entries: vec![DiscoveryEntry::Module(
                        ModuleName::new_static("logical.vendor").unwrap(),
                    )],
                    target,
                    platform: None,
                    prior,
                    fixed: &fixed,
                    admission: &SourceAdmissionPolicy::default(),
                    sdk_sources: SdkSources::Checkout(None),
                    plan_lowering: true,
                    diagnostic_authority: [0; 32],
                },
                |name, _, _| Ok(Some(unsealed(name))),
                |_| panic!("valid sources must never need a diagnostic"),
            )
            .unwrap()
        };
        let first = run(&mut session, &mut resolver, None);
        assert_eq!(first.sources["logical.vendor"].capture.path(), init);
        first.validate().unwrap();

        assert!(
            first.sources["logical.vendor"]
                .input
                .premise
                .frame_locals_writer
                .is_none()
        );
        fs::write(
            &main,
            "from logical.vendor import helper\nhelper.replace(unknown)\n",
        )
        .unwrap();
        assert_eq!(
            first.validate().unwrap_err(),
            "entry module changed during build: logical.vendor"
        );
        resolver.synchronize(std::slice::from_ref(&main)).unwrap();
        let next = run(&mut session, &mut resolver, Some(&first));
        assert_eq!(next.sources["logical.vendor.__main__"].capture.path(), main);
        assert_eq!(next.sources["logical.vendor"].capture.path(), init);
        assert!(
            next.program
                .demand()
                .modules
                .contains_key(&next.sources["logical"].input.id)
        );
        assert_eq!(
            namespace::wire_premise(&next.sources["logical.vendor"].input.premise, None)
                .frame_locals_writer
                .as_deref(),
            Some("logical.vendor.helper:2")
        );
        next.validate().unwrap();
    }

    #[test]
    fn a_root_owns_source_admission_and_reuses_syntax_across_byte_generations() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let entry = cwd.join("app.py");
        let plugins = cwd.join("plugins");
        let support = plugins.join("support.py");
        fs::create_dir_all(&plugins).unwrap();
        fs::write(
            &entry,
            "from plugins.support import value\ndef dormant():\n    import unused\n    import optional\n",
        )
        .unwrap();
        fs::write(cwd.join("unused.py"), "raise RuntimeError\n").unwrap();
        let original = b"value = 73\n";
        let edited = b"\xef\xbb\xbfvalue = 73\r\n";
        fs::write(&support, original).unwrap();
        let target = TargetMinor::Py315;
        let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
        let mut session = OwnerSession::default();
        let run = |session: &mut OwnerSession, resolver: &mut FilesystemResolver, prior| {
            discover(
                session,
                resolver,
                DiscoveryRequest {
                    support: SupportRoots::default(),
                    plan: &SearchPlan::new(vec![cwd.clone()]),
                    entries: vec![DiscoveryEntry::File(entry.clone())],
                    target,
                    platform: None,
                    prior,
                    fixed: &BTreeMap::new(),
                    admission: &SourceAdmissionPolicy::default(),
                    sdk_sources: SdkSources::Checkout(None),
                    plan_lowering: true,
                    diagnostic_authority: [0; 32],
                },
                |name, _, _| Ok(Some(unsealed(name))),
                |_| panic!("valid sources must never need a diagnostic"),
            )
            .unwrap()
        };
        let first = run(&mut session, &mut resolver, None);
        first.validate().unwrap();
        assert_eq!(first.program.pending_providers().count(), 0);
        assert_eq!(first.settling_passes, 2);
        assert_eq!(
            first.sources.keys().map(String::as_str).collect::<Vec<_>>(),
            ["app", "plugins.support", "unused"]
        );
        let app = &first.sources["app"].input;
        let unused = first.sources["unused"].input.id;
        let plan = first.lowering.as_ref().unwrap();
        assert!(plan.provider_queries.is_empty());
        assert!(plan.dependencies[&app.id].contains(&unused));
        assert!(!plan.dependencies.contains_key(&unused));
        assert!(!first.program.demand().modules.contains_key(&unused));
        assert_eq!(
            first.providers[&app.id]["optional"],
            SourceAdmission::ObservedAbsent
        );
        let AdmittedSource {
            input: source_before,
            capture: physical_before,
            ..
        } = &first.sources["plugins.support"];
        let (namespace, portions) = &first.namespaces["plugins"];
        assert_eq!(portions, std::slice::from_ref(&plugins));
        assert_eq!(
            first.providers[&app.id]["plugins"],
            SourceAdmission::Leaf(*namespace, ProgramLeafKind::Namespace)
        );
        assert_eq!(
            first.providers[&app.id]["plugins.support"],
            SourceAdmission::Admitted(source_before.id)
        );
        assert_eq!(
            *physical_before.sha256(),
            <[u8; 32]>::from(Sha256::digest(original))
        );

        fs::write(&support, edited).unwrap();
        assert!(
            first
                .validate()
                .unwrap_err()
                .starts_with("source changed during build:")
        );
        resolver
            .synchronize(std::slice::from_ref(&support))
            .unwrap();
        let second = run(&mut session, &mut resolver, Some(&first));
        let AdmittedSource {
            input: source_after,
            capture: physical_after,
            ..
        } = &second.sources["plugins.support"];
        assert_eq!(
            *physical_after.sha256(),
            <[u8; 32]>::from(Sha256::digest(edited))
        );
        assert_ne!(physical_after.sha256(), physical_before.sha256());
        assert_eq!(source_before.id, source_after.id);
        assert_eq!(source_before.key, source_after.key);
        assert!(Arc::ptr_eq(&source_before.source, &source_after.source));
        assert!(Arc::ptr_eq(
            &first.sources["app"].capture,
            &second.sources["app"].capture
        ));

        let unchanged = run(&mut session, &mut resolver, Some(&second));
        assert!(Arc::ptr_eq(&second.program, &unchanged.program));
        assert!(Arc::ptr_eq(
            second.lowering.as_ref().unwrap(),
            unchanged.lowering.as_ref().unwrap()
        ));
        assert!(Arc::ptr_eq(
            physical_after,
            &unchanged.sources["plugins.support"].capture
        ));

        let initializer = plugins.join("__init__.py");
        let registration = cwd.join("registration.py");
        fs::write(&initializer, "import registration\n").unwrap();
        fs::write(&registration, "value = 17\n").unwrap();
        fs::remove_file(&support).unwrap();
        resolver
            .synchronize(&[initializer, registration, support.clone()])
            .unwrap();
        let third = run(&mut session, &mut resolver, Some(&unchanged));
        let root = third.sources["app"].input.id;
        let package = third.sources["plugins"].input.id;
        let dependency = third.sources["registration"].input.id;
        assert_eq!(third.program.pending_providers().count(), 0);
        assert_eq!(
            third.providers[&root]["plugins"],
            SourceAdmission::Admitted(package)
        );
        assert_eq!(
            third.providers[&root]["plugins.support"],
            SourceAdmission::ObservedAbsent
        );
        assert_eq!(
            third.providers[&package]["registration"],
            SourceAdmission::Admitted(dependency)
        );
        assert!(!third.sources.contains_key("plugins.support"));
        assert!(!third.namespaces.contains_key("plugins"));
        third.validate().unwrap();
        // No watcher event reached the resident database. Negative lookup
        // revalidation still rejects a newly available provider.
        fs::write(&support, original).unwrap();
        assert_eq!(
            third.validate().unwrap_err(),
            "filesystem provider changed during build: plugins.support"
        );
    }

    #[test]
    fn initializer_import_depth_does_not_restart_program_settlement() {
        const CHAIN: usize = 48;
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let entry = cwd.join("app.py");
        fs::write(&entry, "import layer_0\n").unwrap();
        for index in 0..CHAIN {
            let source = if index + 1 == CHAIN {
                "import layer_0\n".into()
            } else {
                format!("import layer_{}\n", index + 1)
            };
            fs::write(cwd.join(format!("layer_{index}.py")), source).unwrap();
        }
        let target = TargetMinor::Py315;
        let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
        let mut session = OwnerSession::default();
        let run = |session: &mut OwnerSession, resolver: &mut FilesystemResolver, prior| {
            discover(
                session,
                resolver,
                DiscoveryRequest {
                    support: SupportRoots::default(),
                    plan: &SearchPlan::new(vec![cwd.clone()]),
                    entries: vec![DiscoveryEntry::File(entry.clone())],
                    target,
                    platform: None,
                    prior,
                    fixed: &BTreeMap::new(),
                    admission: &SourceAdmissionPolicy::default(),
                    sdk_sources: SdkSources::Checkout(None),
                    plan_lowering: false,
                    diagnostic_authority: [0; 32],
                },
                |name, _, _| Ok(Some(unsealed(name))),
                |_| panic!("valid sources must never need a diagnostic"),
            )
            .unwrap()
        };
        let answer = run(&mut session, &mut resolver, None);
        assert_eq!(answer.settling_passes, 1);
        assert_eq!(answer.sources.len(), CHAIN + 1);
        assert_eq!(answer.program.demand().modules.len(), CHAIN + 1);
        assert_eq!(answer.program.pending_providers().count(), 0);

        let relay = cwd.join("relay.py");
        fs::write(&relay, "def activate():\n    import layer_0\n").unwrap();
        fs::write(&entry, "from relay import activate\nactivate()\n").unwrap();
        resolver.synchronize(&[entry.clone(), relay]).unwrap();
        let reached = run(&mut session, &mut resolver, Some(&answer));
        assert_eq!(reached.settling_passes, 2);
        assert_eq!(reached.program.demand().modules.len(), CHAIN + 2);

        fs::write(&entry, "from relay import activate\n").unwrap();
        resolver.synchronize(std::slice::from_ref(&entry)).unwrap();
        let dormant = run(&mut session, &mut resolver, Some(&reached));
        assert_eq!(dormant.settling_passes, 1);
        assert_eq!(dormant.program.demand().modules.len(), 2);
        assert!(!dormant.sources.contains_key("layer_0"));
    }

    #[test]
    fn selected_sdk_package_keeps_one_root_and_validates_only_that_scope() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let project = cwd.join("project");
        let tools = cwd.join("tools");
        let package = tools.join("distribution");
        let sdk = package.join("sdk");
        let legacy = cwd.join("legacy");
        for root in [&project, &sdk, &legacy] {
            fs::create_dir_all(root.join("sealed")).unwrap();
            fs::write(root.join("sealed/__init__.py"), "pass\n").unwrap();
            fs::write(root.join("ordinary.py"), "pass\n").unwrap();
        }
        let entry = project.join("app.py");
        let available = sdk.join("sealed/available.py");
        let absent = sdk.join("sealed/unavailable.py");
        fs::write(
            &entry,
            "import ordinary\nimport sealed.available\nimport sealed.unavailable\nimport process_bridge\nimport frozen_helper\nimport target_refused\n",
        )
        .unwrap();
        fs::write(&available, "value = 17\n").unwrap();
        fs::write(legacy.join("sealed/unavailable.py"), "value = 99\n").unwrap();
        for name in ["process_bridge", "frozen_helper", "target_refused"] {
            fs::write(project.join(format!("{name}.py")), "raise RuntimeError\n").unwrap();
        }
        fs::write(project.join("process_support.py"), "pass\n").unwrap();

        let mut plan = SearchPlan::new(vec![project.clone(), legacy.clone(), sdk.clone()]);
        let policy = wire::ProgramSdkSearch {
            stdlib_modules: vec!["sealed".into()],
            extension_modules: vec!["optional".into()],
            toolchain_package: "distribution".into(),
            toolchain_members: vec!["public".into()],
            regression_package: "suite".into(),
            regression_data: "suite.fixtures".into(),
            use_checkout_tests: false,
        };
        apply_sdk_search(&mut plan, &sdk, &policy).unwrap();
        fs::write(package.join("__init__.py"), "pass\n").unwrap();
        fs::write(package.join("public.py"), "pass\n").unwrap();
        fs::write(package.join("private.py"), "pass\n").unwrap();
        let optional = project.join("optional.py");
        let provider = sdk.join("optional.py");
        fs::write(&optional, "pass\n").unwrap();
        let target = TargetMinor::Py315;
        let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
        let source = |file| FilesystemProvider::Source {
            file,
            is_package: false,
        };
        let search = resolver.search_plan(&plan);
        assert_eq!(
            search.resolve("distribution").unwrap(),
            FilesystemProvider::Source {
                file: package.join("__init__.py"),
                is_package: true
            }
        );
        assert_eq!(
            search.resolve("distribution.public").unwrap(),
            source(package.join("public.py"))
        );
        assert_eq!(
            search.resolve("distribution.private").unwrap(),
            FilesystemProvider::Absent
        );
        assert_eq!(
            search.resolve("optional").unwrap(),
            source(optional.clone())
        );
        fs::write(&provider, "pass\n").unwrap();
        resolver
            .synchronize(std::slice::from_ref(&provider))
            .unwrap();
        assert_eq!(
            resolver.search_plan(&plan).resolve("optional").unwrap(),
            source(provider.clone())
        );
        fs::remove_file(&provider).unwrap();
        resolver
            .synchronize(std::slice::from_ref(&provider))
            .unwrap();
        assert_eq!(
            resolver.search_plan(&plan).resolve("optional").unwrap(),
            source(optional)
        );
        let mut session = OwnerSession::default();
        let expected: [u8; 32] = Sha256::digest(b"value = 17\n").into();
        let fixed = BTreeMap::from([
            (
                "process_bridge".into(),
                FixedProvider::NativeArtifact {
                    digest: Some([1; 32]),
                    support: Arc::default(),
                    runtime_imports: Arc::from([module_name("process_support").unwrap()]),
                },
            ),
            ("frozen_helper".into(), FixedProvider::RuntimeOnly),
            ("target_refused".into(), FixedProvider::PolicyExcluded),
        ]);
        let run =
            |session: &mut OwnerSession, resolver: &mut FilesystemResolver, prior, expected| {
                let members = BTreeMap::from([
                    (
                        PathBuf::from("sealed/__init__.py"),
                        Sha256::digest(b"pass\n").into(),
                    ),
                    (PathBuf::from("sealed/available.py"), expected),
                ]);
                discover(
                    session,
                    resolver,
                    DiscoveryRequest {
                        support: SupportRoots::default(),
                        plan: &plan,
                        entries: vec![DiscoveryEntry::File(entry.clone())],
                        target,
                        platform: None,
                        prior,
                        fixed: &fixed,
                        admission: &SourceAdmissionPolicy::default(),
                        sdk_sources: SdkSources::Installed {
                            root: &sdk,
                            members: &members,
                        },
                        plan_lowering: true,
                        diagnostic_authority: [0; 32],
                    },
                    |name, _, _| Ok(Some(unsealed(name))),
                    |_| panic!("valid sources must never need a diagnostic"),
                )
            };
        let answer = run(&mut session, &mut resolver, None, expected).unwrap();
        let root = answer.sources["app"].input.id;
        assert_eq!(
            answer.sources["ordinary"].capture.path(),
            project.join("ordinary.py")
        );
        assert_eq!(
            answer.sources["sealed"].capture.path(),
            sdk.join("sealed/__init__.py")
        );
        assert_eq!(answer.sources["sealed.available"].capture.path(), available);
        assert_eq!(
            answer.providers[&root]["sealed.unavailable"],
            SourceAdmission::ObservedAbsent
        );
        assert_eq!(
            answer.providers[&root]["process_bridge"],
            SourceAdmission::Leaf(
                answer.native_artifacts["process_bridge"].0,
                ProgramLeafKind::NativeArtifact
            )
        );
        assert_eq!(
            answer.providers[&root]["frozen_helper"],
            SourceAdmission::RuntimeOnly
        );
        assert_eq!(
            answer.providers[&root]["target_refused"],
            SourceAdmission::PolicyExcluded
        );
        assert_eq!(answer.sources.len(), 5);
        assert_eq!(answer.settling_passes, 2);
        assert_eq!(answer.lowering_plans, 1);
        let native = answer.native_artifacts["process_bridge"].0;
        let lowering = answer.lowering.as_ref().unwrap();
        assert!(lowering.dependencies[&root].contains(&native));
        assert!(!lowering.dependencies.contains_key(&native));
        assert_eq!(
            namespace::wire_premise(&answer.sources["app"].input.premise, None)
                .frame_locals_writer
                .as_deref(),
            Some("a native extension module")
        );
        answer.validate().unwrap();

        fs::write(project.join("sealed/unavailable.py"), "value = 100\n").unwrap();
        answer.validate().unwrap();
        fs::write(&absent, "value = 101\n").unwrap();
        assert_eq!(
            answer.validate().unwrap_err(),
            "filesystem provider changed during build: sealed.unavailable"
        );
        resolver.synchronize(std::slice::from_ref(&absent)).unwrap();
        assert_eq!(
            run(&mut session, &mut resolver, Some(&answer), expected).err(),
            Some(DiscoveryError::Input(format!(
                "unlisted SDK source: {}",
                absent.display()
            )))
        );
        fs::remove_file(&absent).unwrap();
        resolver.synchronize(&[absent]).unwrap();
        let unlisted_namespace = sdk.join("sealed/unavailable");
        fs::create_dir(&unlisted_namespace).unwrap();
        resolver
            .synchronize(std::slice::from_ref(&unlisted_namespace))
            .unwrap();
        assert_eq!(
            run(&mut session, &mut resolver, Some(&answer), expected).err(),
            Some(DiscoveryError::Input(format!(
                "unlisted SDK namespace: {}",
                unlisted_namespace.display()
            )))
        );
        fs::remove_dir(&unlisted_namespace).unwrap();
        resolver.synchronize(&[unlisted_namespace]).unwrap();

        let wrong_digest = Sha256::digest(b"value = 18\n").into();
        let expected_error = format!(
            "SDK source differs from its manifest: {}",
            available.display()
        );
        assert_eq!(
            run(&mut session, &mut resolver, Some(&answer), wrong_digest).err(),
            Some(DiscoveryError::Input(expected_error.clone()))
        );
        let sealed = sdk.strip_prefix(&cwd).unwrap().join("sealed");
        let outside = Path::new("outside");
        fs::rename(cwd.join(&sealed), cwd.join(outside)).unwrap();
        link_directory(&cwd, &sealed, outside);
        resolver.synchronize(&[cwd.join(&sealed)]).unwrap();
        assert!(matches!(
            run(&mut session, &mut resolver, Some(&answer), expected),
            Err(DiscoveryError::Input(message)) if message.starts_with("cannot capture source ")
        ));
        unlink_directory(&cwd.join(&sealed));
        fs::rename(cwd.join(outside), cwd.join(&sealed)).unwrap();
        resolver.synchronize(&[cwd.join(sealed)]).unwrap();
        fs::write(&available, "value = 18\n").unwrap();
        assert_eq!(
            run(&mut session, &mut resolver, Some(&answer), expected).err(),
            Some(DiscoveryError::Input(expected_error))
        );
    }
}
