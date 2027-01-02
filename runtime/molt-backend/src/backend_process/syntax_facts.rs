//! Module-local syntax facts for one discovery wave (HF-938 R2, Q1).
//!
//! Each source is described once per producer, target minor, content,
//! package and support selection: a stored record is read back without
//! parsing, and a miss parses the source with `molt-discovery`, writes its
//! record and answers. A record holds the module's namespace declarations
//! and its raw namespace-write summary. Sources are
//! independent, so a wave runs on every available core. The daemon and the
//! stdio child serve the same message (`protocol::schema_generated`).

use std::borrow::Cow;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use super::owner_scans::{OwnerSession, PreparedSource};
use molt_discovery::closed_world::program::{
    CanonicalProgramSyntax, CodegenRefusal, ProgramSource, ProgramSourceRefusal, ProgramSyntax,
};
use molt_discovery::module_names::{ImportedName, ModuleFunction, ModulePublications};
use molt_discovery::namespace_summary::{
    NamespaceSummary, WriteConstruct, WriteRow, WriteSite, namespace_summary,
};
use molt_discovery::symtable::SymtableErrorKind;
use molt_discovery::{ModuleNames, TargetMinor};
use molt_ir::content_digest::bytes_to_lower_hex;
use molt_python_codec::source_encoding::{SourceDecodeError, decode_source};
use molt_source_capture::host::{self, Host};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::protocol::schema_generated::{
    BorrowRequirement, CallableCandidate, ModuleFunctionFacts, ModuleNamesFacts,
    ModulePublicationsFacts, ModuleSyntaxFacts, NamePremises, NamespaceSummaryFacts,
    NamespaceWriteConstruct, NamespaceWriteRow, SourceFromImport, SourceImportAlias, SourceKey,
    SourceQualifiedCall, StringBound, SyntaxFactsRequest, SyntaxFactsResponse, SyntaxFactsResult,
    SyntaxFactsSource, SyntaxFactsStoreRead, SyntaxRefusal, SyntaxRefusalKind,
    UnicodeEncodeErrorArgs,
};

impl From<&molt_discovery::ParseRefusal> for SyntaxRefusal {
    fn from(error: &molt_discovery::ParseRefusal) -> Self {
        Self {
            kind: SyntaxRefusalKind::Parse,
            message: format!("{error:?}"),
            lineno: 0,
            col_offset: 0,
            end_lineno: 0,
            end_col_offset: 0,
            encoding_error: None,
        }
    }
}

impl From<&molt_discovery::symtable::SymtableError> for SyntaxRefusal {
    fn from(error: &molt_discovery::symtable::SymtableError) -> Self {
        let (kind, col_offset) = match error.kind {
            SymtableErrorKind::Syntax => (SyntaxRefusalKind::SymbolTable, 0),
            SymtableErrorKind::ModuleScopeNonlocal { column } => {
                (SyntaxRefusalKind::ModuleScopeNonlocal, column)
            }
        };
        Self {
            kind,
            message: error.message.clone(),
            lineno: error.line,
            col_offset,
            end_lineno: 0,
            end_col_offset: 0,
            encoding_error: None,
        }
    }
}

impl From<&CodegenRefusal> for SyntaxRefusal {
    fn from(refusal: &CodegenRefusal) -> Self {
        let (kind, position, message, encoding_error) = match refusal {
            CodegenRefusal::DocstringEncoding(error) => (
                SyntaxRefusalKind::DocstringEncoding,
                error.position,
                "",
                Some(UnicodeEncodeErrorArgs {
                    encoding: error.encoding.into(),
                    object: error.object.clone(),
                    start: error.start,
                    end: error.end,
                    reason: error.reason.into(),
                }),
            ),
            CodegenRefusal::Syntax { position, message } => (
                SyntaxRefusalKind::CodegenSyntax,
                *position,
                &**message,
                None,
            ),
        };
        Self {
            kind,
            message: message.into(),
            lineno: position.line,
            col_offset: position.col,
            end_lineno: position.end_line,
            end_col_offset: position.end_col,
            encoding_error,
        }
    }
}

/// None: the caller named support roots that the source does not have.
pub(super) fn syntax_refusal(refusal: &ProgramSourceRefusal) -> Option<SyntaxRefusal> {
    match refusal {
        ProgramSourceRefusal::Parse(error) => Some(error.into()),
        ProgramSourceRefusal::SymbolTable(error) => Some(error.into()),
        ProgramSourceRefusal::Codegen(error) => Some(error.into()),
        ProgramSourceRefusal::UnknownSupportRoots(_) => None,
    }
}

/// The records one wave computed. The carrier sends the response first and
/// persists these after, off the caller's path.
pub(crate) struct PendingRecords(Vec<(PathBuf, PersistedSyntaxFacts)>);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedSyntaxFacts {
    facts: ModuleSyntaxFacts,
}

impl PendingRecords {
    /// Publish the computed records. A record that cannot be written is
    /// recomputed by a later wave; no answer depends on the store.
    pub(crate) fn persist(self) {
        for (path, facts) in &self.0 {
            let _ = write_record(path, facts);
        }
    }
}

/// Independent work on held sources. The common single-source request
/// stays inline. A worker claims only an index, never the session, and the
/// caller publishes results in request order after all readers have exited.
pub(super) fn source_wave<I: Sync, O: Send>(
    owners: &mut OwnerSession,
    inputs: &[I],
    project: impl Fn(&I) -> O + Sync,
) -> Vec<O> {
    if inputs.len() <= 1 || owners.syntax_parallelism() == 1 {
        return inputs.iter().map(project).collect();
    }
    let workers = owners.syntax_parallelism().min(inputs.len());
    let slots: Vec<_> = inputs.iter().map(|_| Mutex::new(None)).collect();
    let next = AtomicUsize::new(0);
    let run = || loop {
        let index = next.fetch_add(1, Ordering::Relaxed);
        let Some(input) = inputs.get(index) else {
            break;
        };
        let answer = project(input);
        *slots[index].lock().expect("result slot") = Some(answer);
    };
    std::thread::scope(|scope| {
        for _ in 1..workers {
            scope.spawn(run);
        }
        run();
    });
    slots
        .into_iter()
        .map(|slot| {
            slot.into_inner()
                .expect("result slot")
                .expect("every source is described")
        })
        .collect()
}

/// Answer one wave, or refuse a malformed request.
pub(crate) fn serve_syntax_facts(
    request: &SyntaxFactsRequest,
    owners: &mut OwnerSession,
) -> Result<(SyntaxFactsResponse, PendingRecords), String> {
    let started = Instant::now();
    let target = TargetMinor::from_minor(request.target_minor).ok_or_else(|| {
        format!(
            "syntax_facts.target_minor {} is not a supported CPython 3.x minor",
            request.target_minor
        )
    })?;
    if let Some(source) = request.sources.iter().find(|source| {
        !is_sha256(&source.key)
            || (source.path.is_none() && source.text.is_none())
            || source
                .text
                .as_ref()
                .is_some_and(|text| text_key(text) != source.key)
    }) {
        return Err(format!(
            "syntax_facts source {:?} needs a matching SHA-256 key and a path or text",
            source.key
        ));
    }
    let store = request.store.as_deref().map(|root| {
        Path::new(root)
            .join(super::SOURCE_PUBLICATION_PRODUCER)
            .join(format!("py3{}", target.minor()))
    });
    let described = source_wave(owners, &request.sources, |source| {
        describe(source, target, store.as_deref())
    });
    if let Some(operation) = request.operation {
        owners.begin(operation);
    }
    let mut records = Vec::new();
    let results = described
        .into_iter()
        .zip(&request.sources)
        .map(|(item, source)| {
            if request.operation.is_some()
                && let Some(program) = item.program
            {
                owners.admit(target, source, program);
            }
            if let Some(record) = item.record {
                records.push(record);
            }
            item.result
        })
        .collect();
    Ok((
        SyntaxFactsResponse {
            producer: super::SOURCE_PUBLICATION_PRODUCER.to_string(),
            results,
            elapsed_us: u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
        },
        PendingRecords(records),
    ))
}

/// One source's answer and, when it was computed, the record to persist.
struct Described {
    result: SyntaxFactsResult,
    program: Option<PreparedSource>,
    record: Option<(PathBuf, PersistedSyntaxFacts)>,
}

pub(super) fn is_sha256(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// One record per text, package and support selection. The selection
/// digest keeps the file name short and filesystem-safe.
fn record_path(store: &Path, source: &SyntaxFactsSource) -> PathBuf {
    let mut selection = Sha256::new();
    selection.update(source.package.as_deref().unwrap_or("").as_bytes());
    for root in &source.support_roots {
        selection.update(b"\0");
        selection.update(root.as_bytes());
    }
    let selection: String = selection.finalize()[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let key = &source.key;
    let package = if source.package.is_some() { "p" } else { "n" };
    store
        .join(&key[..2])
        .join(format!("{key}.{package}{selection}.json"))
}

pub(super) fn text_key(text: &str) -> String {
    content_digest(text.as_bytes())
}

pub(super) fn content_digest(bytes: &[u8]) -> String {
    bytes_to_lower_hex(&Sha256::digest(bytes))
}

#[cfg(test)]
pub(super) fn inline_test_request(source: &str) -> SyntaxFactsRequest {
    SyntaxFactsRequest {
        operation: None,
        target_minor: 15,
        store: None,
        sources: vec![SyntaxFactsSource {
            key: text_key(source),
            path: None,
            text: Some(source.to_owned()),
            package: None,
            support_roots: Vec::new(),
        }],
    }
}

fn describe(source: &SyntaxFactsSource, target: TargetMinor, store: Option<&Path>) -> Described {
    let read = match store {
        None => SyntaxFactsStoreRead::Disabled,
        Some(store) => match host::read(&record_path(store, source)) {
            Host::Absent => SyntaxFactsStoreRead::Absent,
            Host::Fault(_) => SyntaxFactsStoreRead::InvalidRecord,
            Host::Present(bytes) => match serde_json::from_slice::<PersistedSyntaxFacts>(&bytes) {
                Ok(record)
                    if record.facts.key == source.key
                        && record.facts.package == source.package
                        && record.facts.support_roots == source.support_roots =>
                {
                    return Described {
                        result: SyntaxFactsResult {
                            facts: Some(record.facts),
                            store: SyntaxFactsStoreRead::Hit,
                        },
                        record: None,
                        program: None,
                    };
                }
                _ => SyntaxFactsStoreRead::InvalidRecord,
            },
        },
    };
    let Some(text) = source_text(source) else {
        return Described {
            result: SyntaxFactsResult {
                facts: None,
                store: read,
            },
            record: None,
            program: None,
        };
    };
    let (facts, program) = compute(source, &text, target);
    let record = store.map(|store| {
        (
            record_path(store, source),
            PersistedSyntaxFacts {
                facts: facts.clone(),
            },
        )
    });
    Described {
        program,
        record,
        result: SyntaxFactsResult {
            facts: Some(facts),
            store: read,
        },
    }
}

/// Normalize the source with the shared codec and require the requested text
/// identity. An unsupported codec or a mismatched generation needs the
/// caller's captured text.
pub(super) fn source_text(source: &SyntaxFactsSource) -> Option<Cow<'_, str>> {
    if let Some(text) = &source.text {
        return Some(Cow::Borrowed(text));
    }
    let file = CapturedSource::read(Path::new(source.path.as_deref()?)).ok()?;
    (file.syntax_key == source.key).then_some(Cow::Owned(file.text))
}

/// One regular-file read supplies both the build-record byte identity and the
/// language's text identity. A BOM or newline edit can reuse the parsed tree
/// while invalidating the previous build-record input.
pub(super) struct CapturedSource {
    pub(super) syntax_key: String,
    pub(super) text: String,
    /// The declared encoding reads the bytes of the file as themselves in UTF-8.
    pub(super) text_is_bytes: bool,
}

impl CapturedSource {
    pub(super) fn read(path: &Path) -> io::Result<Self> {
        let mut bytes = Vec::new();
        molt_artifact_publish::open_regular_artifact(path)?.read_to_end(&mut bytes)?;
        let file_digest = Sha256::digest(&bytes).into();
        Self::decode(&mut bytes, &file_digest).map_err(io::Error::other)
    }

    pub(super) fn decode(
        bytes: &mut Vec<u8>,
        file_digest: &[u8; 32],
    ) -> Result<Self, SourceDecodeError> {
        let (text, same_file_bytes) = decode_source(bytes)?;
        Ok(Self::normalized(text, same_file_bytes, file_digest))
    }

    pub(super) fn normalized(
        decoded: String,
        same_file_bytes: bool,
        file_digest: &[u8; 32],
    ) -> Self {
        let has_cr = decoded.as_bytes().contains(&b'\r');
        let text = if has_cr {
            decoded.replace("\r\n", "\n").replace('\r', "\n")
        } else {
            decoded
        };
        let syntax_key = if !same_file_bytes || has_cr {
            text_key(&text)
        } else {
            bytes_to_lower_hex(file_digest)
        };
        Self {
            syntax_key,
            text,
            text_is_bytes: same_file_bytes,
        }
    }
}

/// Declarations read original lexical spellings. Publication reads the
/// canonical module before native support pruning. Only the executable
/// function index is restricted to the retained definitions.
fn canonical_declarations(syntax: &CanonicalProgramSyntax, names: ModuleNames) -> ModuleNamesFacts {
    let publications = ModulePublications::collect(syntax.tree(), names.has_star_import);
    names_facts(names, publications)
}

fn select_declarations(
    syntax: &mut CanonicalProgramSyntax,
    support_roots: &[String],
    names: Option<&mut ModuleNamesFacts>,
) -> Result<(), ProgramSourceRefusal> {
    if !support_roots.is_empty() {
        let roots: Vec<Box<str>> = support_roots
            .iter()
            .map(|root| root.as_str().into())
            .collect();
        if let Some(names) = names {
            if let Some(functions) = syntax
                .select_support(&roots)
                .map_err(ProgramSourceRefusal::UnknownSupportRoots)?
            {
                names.functions = function_facts(functions);
            }
        } else {
            syntax
                .prune_support(&roots)
                .map_err(ProgramSourceRefusal::UnknownSupportRoots)?;
        }
    }
    Ok(())
}

/// The image solver consumes the canonical executable source directly.
/// Check the original lexical result before pruning can report a root error.
#[cfg(all(feature = "filesystem-discovery", any(unix, windows)))]
pub(super) fn bind_image_source(
    syntax: ProgramSyntax,
    support_roots: &[String],
) -> Result<ProgramSource, ProgramSourceRefusal> {
    syntax
        .symbol_table()
        .map_err(|error| ProgramSourceRefusal::SymbolTable(error.clone()))?;
    executable_source(syntax.into_canonical(), support_roots, None)
}

fn executable_source(
    mut syntax: CanonicalProgramSyntax,
    support_roots: &[String],
    names: Option<&mut ModuleNamesFacts>,
) -> Result<ProgramSource, ProgramSourceRefusal> {
    select_declarations(&mut syntax, support_roots, names)?;
    syntax
        .into_program()
        .map_err(|e| ProgramSourceRefusal::SymbolTable(e.1))
}

pub(super) fn bind_declared_source(
    syntax: ProgramSyntax,
    support_roots: &[String],
) -> Result<(ProgramSource, ModuleNamesFacts), ProgramSourceRefusal> {
    let names = syntax
        .declarations()
        .map_err(|error| ProgramSourceRefusal::SymbolTable(error.clone()))?;
    let syntax = syntax.into_canonical();
    let mut names = canonical_declarations(&syntax, names);
    let program = executable_source(syntax, support_roots, Some(&mut names))?;
    Ok((program, names))
}

fn compute(
    source: &SyntaxFactsSource,
    text: &str,
    target: TargetMinor,
) -> (ModuleSyntaxFacts, Option<PreparedSource>) {
    let record = |names, namespace, refusal, from_imports| ModuleSyntaxFacts {
        key: source.key.clone(),
        package: source.package.clone(),
        support_roots: source.support_roots.clone(),
        names,
        namespace,
        from_imports,
        refusal,
    };
    let syntax = match ProgramSyntax::parse(text, target) {
        Ok(syntax) => syntax,
        Err(error) => {
            let refusal = SyntaxRefusal::from(&error);
            return (record(None, None, Some(refusal), None), None);
        }
    };
    let (names, refusal, reads) = match syntax.declarations() {
        Ok(mut names) => {
            // A codegen refusal does not invalidate the source's import reads.
            let reads = Some(from_imports(
                std::mem::take(&mut names.imported_names),
                source.package.as_deref(),
            ));
            match syntax.codegen_refusal() {
                Some(refusal) => (None, Some((&refusal).into()), reads),
                None => (Some(names), None, reads),
            }
        }
        Err(error) => {
            let refusal = SyntaxRefusal::from(error);
            (None, Some(refusal), None)
        }
    };
    // Every module with declarations is an initializer candidate: the
    // lowering's own refusal, not a lexical pre-filter, decides ownership.
    let mut syntax = syntax.into_canonical();
    let names = names.map(|names| canonical_declarations(&syntax, names));
    let mut selected = names.clone();
    if select_declarations(&mut syntax, &source.support_roots, selected.as_mut()).is_err() {
        return (record(names, None, refusal, reads), None);
    }
    let tree = match (syntax.into_program(), selected) {
        (Ok(program), Some(declared)) => {
            let summary = namespace_summary(program.tree(), source.package.as_deref(), target);
            let prepared = PreparedSource::new(program, &summary, declared);
            return (
                record(names, Some(namespace_facts(summary)), refusal, reads),
                Some(prepared),
            );
        }
        (Ok(program), None) => program.into_tree(),
        (Err(refusal), _) => refusal.0,
    };
    let summary = namespace_facts(namespace_summary(&tree, source.package.as_deref(), target));
    (record(names, Some(summary), refusal, reads), None)
}

/// Normalize before deduplicating, since relative and absolute reads may coincide.
fn from_imports(
    rows: impl IntoIterator<Item = ImportedName>,
    package: Option<&str>,
) -> Vec<SourceFromImport> {
    let mut reads: Vec<_> = rows
        .into_iter()
        .filter_map(|row| {
            let module = if row.level == 0 {
                row.module.into()
            } else {
                molt_discovery::closed_world::scan::package_relative_name(
                    package?,
                    row.level as usize,
                    &row.module,
                )?
            };
            Some(SourceFromImport {
                module,
                member: row.name.into(),
            })
        })
        .collect();
    reads.sort_by(|a, b| (&a.module, &a.member).cmp(&(&b.module, &b.member)));
    reads.dedup_by(|a, b| a.module == b.module && a.member == b.member);
    reads
}

pub(super) fn source_key(key: molt_discovery::SourceKey) -> SourceKey {
    SourceKey {
        line: key.line,
        col: key.col,
        end_line: key.end_line,
        end_col: key.end_col,
        kind: key.kind.to_string(),
    }
}

fn construct(construct: WriteConstruct) -> NamespaceWriteConstruct {
    match construct {
        WriteConstruct::Attribute => NamespaceWriteConstruct::Attribute,
        WriteConstruct::Setattr => NamespaceWriteConstruct::Setattr,
        WriteConstruct::Namespace | WriteConstruct::Forward { .. } => {
            NamespaceWriteConstruct::Namespace
        }
        WriteConstruct::ImportHooks => NamespaceWriteConstruct::ImportHooks,
        WriteConstruct::ImportBinding => NamespaceWriteConstruct::ImportBinding,
        WriteConstruct::GuardedImport => NamespaceWriteConstruct::GuardedImport,
        WriteConstruct::Reflection => NamespaceWriteConstruct::Reflection,
        WriteConstruct::Code => NamespaceWriteConstruct::Code,
        WriteConstruct::MemberStore => NamespaceWriteConstruct::MemberStore,
        WriteConstruct::LocalDefinitionStore => NamespaceWriteConstruct::LocalDefinitionStore,
        WriteConstruct::ComputedMemberStore => NamespaceWriteConstruct::ComputedMemberStore,
        WriteConstruct::FrameLocals => NamespaceWriteConstruct::FrameLocals,
        WriteConstruct::ModuleEscape => NamespaceWriteConstruct::ModuleEscape,
        WriteConstruct::OwnModuleEscape => NamespaceWriteConstruct::OwnModuleEscape,
    }
}

fn write_row(row: WriteRow) -> NamespaceWriteRow {
    NamespaceWriteRow {
        module: row.module.map(String::from),
        name: row.name.map(String::from),
        construct: construct(row.construct),
        line: row.line,
        source_owner: row.source_owner.map(source_key),
        source_site: match row.site {
            Some(WriteSite::ImportBinding(site)) => Some(source_key(site)),
            Some(WriteSite::Mapping(_)) | None => None,
        },
        key_bound: row.key_bound.map(|bound| StringBound {
            prefix: bound.prefix.into(),
            suffix: bound.suffix.into(),
            minimum: bound.minimum,
        }),
        initialized: row.initialized.into_iter().map(String::from).collect(),
        key_source: row.key_source.map(source_key),
        borrowed_if: row
            .borrowed_if
            .into_iter()
            .map(|(call, position)| BorrowRequirement {
                call: source_key(call),
                position,
            })
            .collect(),
        name_premises: row.name_premises.map(|premises| NamePremises {
            local: premises.local,
            builtins: premises.builtins.into_iter().map(String::from).collect(),
        }),
    }
}

fn namespace_facts(mut summary: NamespaceSummary) -> NamespaceSummaryFacts {
    summary.project_write_effects();
    NamespaceSummaryFacts {
        own_names: summary
            .own_names
            .map(|names| names.into_iter().map(String::from).collect()),
        foreign_writes: summary.foreign_writes.into_iter().map(write_row).collect(),
        own_reflection_line: summary.own_reflection_line,
        own_namespace_line: summary.own_namespace_line,
    }
}

fn function_facts(functions: Vec<ModuleFunction>) -> Vec<ModuleFunctionFacts> {
    functions
        .into_iter()
        .map(|function| ModuleFunctionFacts {
            name: function.name.into(),
            kind: function.kind.as_str().to_owned(),
            positional_only: function.positional_only,
            parameter_count: function.parameter_count,
            keyword_only: function.keyword_only,
            variadic: function.variadic,
            decorated: function.decorated,
            unambiguous_symbol: function.unambiguous_symbol,
        })
        .collect()
}

fn names_facts(names: ModuleNames, publications: ModulePublications) -> ModuleNamesFacts {
    ModuleNamesFacts {
        functions: function_facts(names.functions),
        universe: names.universe.into_iter().map(String::from).collect(),
        initializer_bindings: names
            .initializer_bindings
            .into_iter()
            .map(String::from)
            .collect(),
        needs_body_publication: names.needs_body_publication,
        has_star_import: names.has_star_import,
        isolate_spawn_line: names.isolate_spawn_line,
        callable_candidates: names
            .callable_candidates
            .into_iter()
            .map(|(key, name)| CallableCandidate {
                key: source_key(key),
                name: String::from(name),
            })
            .collect(),
        publications: publications_facts(publications),
    }
}

fn publications_facts(facts: ModulePublications) -> ModulePublicationsFacts {
    ModulePublicationsFacts {
        leading_imports: facts
            .leading_imports
            .into_iter()
            .map(|(binding, module)| SourceImportAlias {
                binding: binding.into(),
                module: module.into(),
            })
            .collect(),
        functions: facts
            .functions
            .into_iter()
            .map(|(name, key)| CallableCandidate {
                key: source_key(key),
                name: name.into(),
            })
            .collect(),
        qualified_calls: facts
            .qualified_calls
            .into_iter()
            .map(|(site, (binding, member))| SourceQualifiedCall {
                site: source_key(site),
                binding: binding.into(),
                member: member.into(),
            })
            .collect(),
        module_getattr: facts.module_getattr,
    }
}

/// Publish one record atomically: a reader sees the whole record or none.
fn write_record(path: &Path, facts: &PersistedSyntaxFacts) -> io::Result<()> {
    let bytes = serde_json::to_vec(facts).map_err(io::Error::other)?;
    write_record_bytes(path, &bytes)
}

pub(super) fn write_record_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
    molt_artifact_publish::write_bytes_atomically(path, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retain_callable_source_with_the_declared_names() {
        let request =
            inline_test_request("def choose(x):\n    if x: return transform(x)\n    return x\n");
        let store = tempfile::tempdir().unwrap();
        let described = describe(&request.sources[0], TargetMinor::Py315, Some(store.path()));
        let facts = described.result.facts.unwrap();
        assert!(facts.names.is_some());
        assert!(described.program.is_some());
    }

    #[test]
    fn path_syntax_request_reads_declared_codec_and_requires_the_exact_text() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("latin1.py");
        std::fs::write(&path, b"# coding: latin-1\r\nvalue = 'caf\xe9'\r\n").unwrap();
        let text = "# coding: latin-1\nvalue = 'café'\n";
        let source = SyntaxFactsSource {
            key: text_key(text),
            path: Some(path.to_str().unwrap().into()),
            text: None,
            package: None,
            support_roots: Vec::new(),
        };
        assert_eq!(source_text(&source).as_deref(), Some(text));

        std::fs::write(&path, b"# coding: latin-1\r\nvalue = 'caf\xe8'\r\n").unwrap();
        assert!(source_text(&source).is_none());

        std::fs::write(&path, b"\xef\xbb\xbfvalue = 'caf\xe9'\n").unwrap();
        assert!(source_text(&source).is_none());
    }
}
