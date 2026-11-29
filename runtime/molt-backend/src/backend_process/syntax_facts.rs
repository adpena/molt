//! Module-local syntax facts for one discovery wave (HF-938 R2).
//!
//! Each source is described once per producer, target minor and content: a
//! stored record is read back without parsing, and a miss parses the source
//! with `molt-discovery`, writes its record and answers. Sources are
//! independent, so a wave runs on every available core. The daemon and the
//! stdio child serve the same message (`protocol::schema_generated`).

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use molt_discovery::{ModuleNames, TargetMinor, lower, module_names, parse_module};
use sha2::{Digest, Sha256};

use super::protocol::schema_generated::{
    CallableCandidate, ModuleNamesFacts, ModuleSyntaxFacts, SourceKey, SyntaxFactsOutcome,
    SyntaxFactsRequest, SyntaxFactsResponse, SyntaxFactsResult, SyntaxFactsSource,
    SyntaxFactsStoreRead,
};

/// The records one wave computed. The carrier sends the response first and
/// persists these after, off the caller's path.
pub(crate) struct PendingRecords(Vec<(PathBuf, ModuleSyntaxFacts)>);

impl PendingRecords {
    /// Publish the computed records. A record that cannot be written is
    /// recomputed by a later wave; no answer depends on the store.
    pub(crate) fn persist(self) {
        for (path, facts) in &self.0 {
            let _ = write_record(path, facts);
        }
    }
}

/// Answer one wave, or refuse a malformed request.
pub(crate) fn serve_syntax_facts(
    request: &SyntaxFactsRequest,
) -> Result<(SyntaxFactsResponse, PendingRecords), String> {
    let started = Instant::now();
    let target = TargetMinor::from_minor(request.target_minor).ok_or_else(|| {
        format!(
            "syntax_facts.target_minor {} is not a supported CPython 3.x minor",
            request.target_minor
        )
    })?;
    if let Some(source) = request
        .sources
        .iter()
        .find(|source| !is_sha256(&source.key) || (source.path.is_none() && source.text.is_none()))
    {
        return Err(format!(
            "syntax_facts source {:?} needs a SHA-256 key and a path or text",
            source.key
        ));
    }
    let store = request.store.as_deref().map(|root| {
        Path::new(root)
            .join(molt_discovery::PRODUCER)
            .join(format!("py3{}", target.minor()))
    });
    let described: Vec<Described> = if request.sources.len() == 1 {
        // A one-source wave is most waves: no thread to wake.
        vec![describe(&request.sources[0], target, store.as_deref())]
    } else {
        let slots: Vec<Mutex<Option<Described>>> =
            request.sources.iter().map(|_| Mutex::new(None)).collect();
        let next = AtomicUsize::new(0);
        let workers = parallelism().min(request.sources.len());
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(source) = request.sources.get(index) else {
                            break;
                        };
                        let result = describe(source, target, store.as_deref());
                        *slots[index].lock().expect("result slot") = Some(result);
                    }
                });
            }
        });
        slots
            .into_iter()
            .map(|slot| {
                slot.into_inner()
                    .expect("result slot")
                    .expect("every source is described")
            })
            .collect()
    };
    let mut records = Vec::new();
    let results = described
        .into_iter()
        .map(|item| {
            if let Some(record) = item.record {
                records.push(record);
            }
            item.result
        })
        .collect();
    Ok((
        SyntaxFactsResponse {
            producer: molt_discovery::PRODUCER.to_string(),
            results,
            elapsed_us: u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
        },
        PendingRecords(records),
    ))
}

fn parallelism() -> usize {
    static CORES: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *CORES.get_or_init(|| std::thread::available_parallelism().map_or(1, usize::from))
}

/// One source's answer and, when it was computed, the record to persist.
struct Described {
    result: SyntaxFactsResult,
    record: Option<(PathBuf, ModuleSyntaxFacts)>,
}

fn is_sha256(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn record_path(store: &Path, key: &str) -> PathBuf {
    store.join(&key[..2]).join(format!("{key}.json"))
}

fn text_key(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn describe(source: &SyntaxFactsSource, target: TargetMinor, store: Option<&Path>) -> Described {
    let read = match store {
        None => SyntaxFactsStoreRead::Disabled,
        Some(store) => match fs::read(record_path(store, &source.key)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => SyntaxFactsStoreRead::Absent,
            Err(_) => SyntaxFactsStoreRead::InvalidRecord,
            Ok(bytes) => match serde_json::from_slice::<ModuleSyntaxFacts>(&bytes) {
                Ok(facts) if facts.key == source.key => {
                    return Described {
                        result: SyntaxFactsResult {
                            facts: Some(facts),
                            store: SyntaxFactsStoreRead::Hit,
                        },
                        record: None,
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
        };
    };
    let facts = compute(&source.key, &text, target);
    Described {
        record: store.map(|store| (record_path(store, &source.key), facts.clone())),
        result: SyntaxFactsResult {
            facts: Some(facts),
            store: read,
        },
    }
}

/// The source text, normalized as `PythonSourceSnapshot.text` is: UTF-8
/// without its BOM and with `\n` line ends. `None` when a file's text no
/// longer has the requested key (it changed, or it is not UTF-8).
fn source_text(source: &SyntaxFactsSource) -> Option<String> {
    if let Some(text) = &source.text {
        return Some(text.clone());
    }
    let bytes = fs::read(source.path.as_deref()?).ok()?;
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    let decoded = String::from_utf8(bytes.to_vec()).ok()?;
    let text = if decoded.contains('\r') {
        decoded.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        decoded
    };
    (text_key(&text) == source.key).then_some(text)
}

fn compute(key: &str, text: &str, target: TargetMinor) -> ModuleSyntaxFacts {
    let refused = |outcome, message: String| ModuleSyntaxFacts {
        key: key.to_string(),
        outcome,
        names: None,
        refusal: Some(message),
    };
    let parsed = match parse_module(text, target) {
        Ok(parsed) => parsed,
        Err(refusal) => return refused(SyntaxFactsOutcome::ParseRefused, format!("{refusal:?}")),
    };
    let tree = lower::lower_module(parsed.parsed.syntax(), text);
    match module_names(&tree, target) {
        None => refused(
            SyntaxFactsOutcome::SymtableRefused,
            String::from("the symbol table refuses the module"),
        ),
        Some(names) => ModuleSyntaxFacts {
            key: key.to_string(),
            outcome: SyntaxFactsOutcome::Facts,
            names: Some(names_facts(names)),
            refusal: None,
        },
    }
}

fn names_facts(names: ModuleNames) -> ModuleNamesFacts {
    ModuleNamesFacts {
        universe: names.universe.into_iter().map(String::from).collect(),
        initializer_bindings: names
            .initializer_bindings
            .into_iter()
            .map(String::from)
            .collect(),
        isolate_spawn_line: names.isolate_spawn_line,
        callable_candidates: names
            .callable_candidates
            .into_iter()
            .map(|(key, name)| CallableCandidate {
                key: SourceKey {
                    line: key.line,
                    col: key.col,
                    end_line: key.end_line,
                    end_col: key.end_col,
                    kind: key.kind.to_string(),
                },
                name: String::from(name),
            })
            .collect(),
    }
}

/// Publish one record atomically: a reader sees the whole record or none.
fn write_record(path: &Path, facts: &ModuleSyntaxFacts) -> io::Result<()> {
    let parent = path.parent().expect("records live in a shard directory");
    fs::create_dir_all(parent)?;
    let bytes = serde_json::to_vec(facts).map_err(io::Error::other)?;
    static WRITES: AtomicUsize = AtomicUsize::new(0);
    let temporary = parent.join(format!(
        ".{}.{}.{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("record"),
        std::process::id(),
        WRITES.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = fs::File::create(&temporary)?;
    file.write_all(&bytes)?;
    drop(file);
    fs::rename(&temporary, path)
}
