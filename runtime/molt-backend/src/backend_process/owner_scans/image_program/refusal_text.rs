//! What a user reads for each cause that gives no image.

use std::fmt::{Display, Formatter, Result};

use super::{Exhausted, Refusal, RegistryLimit, RootRefusal, Uncompiled, Unsealed, codegen, wire};
use crate::backend_process::cause_text::word;

/// The place in a source and what its own diagnostic says.
struct Diagnosed<'a>(&'a wire::ProgramRefusedSource);

impl Display for Diagnosed<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        let source = self.0;
        let (line, message) = match (&source.diagnostic, &source.codegen_refusal) {
            (Some(error), _) => {
                let line = error.location.as_ref().and_then(|place| place.lineno);
                (line, error.message.as_str())
            }
            (None, Some(error)) => (Some(i64::from(error.lineno)), error.message.as_str()),
            (None, None) => (None, "no diagnostic"),
        };
        f.write_str(&source.path)?;
        if let Some(line) = line.filter(|line| *line != 0) {
            write!(f, ":{line}")?;
        }
        write!(f, ": {message}")
    }
}

impl Display for Refusal {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self {
            Self::Unsealed(cause) => cause.fmt(f),
            Self::Changed(cause) => write!(f, "a source changed during the build: {cause}"),
            Self::Disagreement(module) => write!(
                f,
                "the compiler's search and its solve have no common source of {module}"
            ),
            Self::Startup(module) => write!(f, "the SDK has no source of {module}"),
            Self::CompiledExtension(module) => {
                write!(f, "{module} is a compiled extension without a manifest")
            }
            Self::UnadmittedPackage(import) => write!(
                f,
                "{} imports {}, third-party code that nothing admits: \
                 name {} in MOLT_EXTERNAL_STATIC_PACKAGES",
                import.importer.as_deref().unwrap_or("the runtime"),
                import.imported,
                import.external_packages
            ),
            Self::Entry(entry) => write!(f, "the entry {entry} has no body"),
            Self::EntryModule(gap) => gap.fmt(f),
            Self::EntrySource(source) => {
                write!(f, "the program does not compile: {}", Diagnosed(source))
            }
            Self::Undiagnosed(source) => write!(
                f,
                "the compiler does not parse the program: {}",
                Diagnosed(source)
            ),
            Self::Source(source) => {
                write!(
                    f,
                    "an imported module does not compile: {}",
                    Diagnosed(source)
                )
            }
            Self::EntryImported(module) => {
                write!(f, "the program imports its own first file as {module}")
            }
            Self::Path(path) => write!(f, "a file name is not text: {}", path.display()),
            Self::RegistryLimit(RegistryLimit::NameHash) => {
                f.write_str("no seed gives each module name its own registry slot")
            }
            Self::RegistryLimit(RegistryLimit::Span) => {
                f.write_str("the names of the program are larger than one registry")
            }
            Self::Registry(cause) => write!(f, "the compiler wrote no registry: {cause}"),
            Self::Program(cause) => write!(f, "the compiler wrote no program: {cause}"),
            Self::RuntimeEntries(cause) => {
                write!(f, "runtime callable admission failed: {cause}")
            }
            Self::Codegen(causes) => {
                write!(
                    f,
                    "the compiler generated no code: {}",
                    codegen::text(causes)
                )
            }
            Self::RuntimeMissing(entries) => {
                f.write_str("the runtime lacks entries of the program: ")?;
                for (at, row) in entries.iter().enumerate() {
                    let comma = if at == 0 { "" } else { ", " };
                    write!(f, "{comma}{}", row.entry.symbol())?;
                    match row.least_profile {
                        Some(profile) => write!(f, " (from the profile {})", word(profile))?,
                        None => f.write_str(" (in no profile)")?,
                    }
                }
                Ok(())
            }
            Self::Module(cause) => cause.fmt(f),
        }
    }
}

impl Display for Unsealed {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self {
            Self::Source { module, gap } => f.write_str(&gap.text(module)),
            Self::MissingRoot { module, state } => {
                let why = match state {
                    RootRefusal::Absent => "the search finds no source of it",
                    RootRefusal::Invalid => "its source does not compile",
                    RootRefusal::Excluded => "the source policy does not admit it",
                    RootRefusal::Namespace => "it is a namespace package",
                };
                write!(f, "the program needs the body of {module}, and {why}")
            }
            Self::MissingStartup(module) => write!(f, "the SDK has no source of {module}"),
            Self::NoResult {
                operation,
                module,
                source,
            } => write!(
                f,
                "{module}, line {}: the solve has no result for the operation {}",
                source.line,
                word(operation)
            ),
            Self::Memory(why) => out_of_memory(why, f),
            Self::Fault(rule) => write!(f, "the compiler solved no image: {rule}"),
        }
    }
}

fn out_of_memory(why: &Exhausted, f: &mut Formatter<'_>) -> Result {
    let mib = |bytes: usize| format!("{:.1} MiB", bytes as f64 / f64::from(1 << 20));
    let table = word(why.table);
    let size = mib(why.table_bytes);
    f.write_str("the program needs more memory than this build may use: ")?;
    match why.request_bytes {
        Some(bytes) => write!(
            f,
            "the host refused {} for the table {table}, which holds {size}",
            mib(bytes)
        )?,
        None => write!(f, "the largest table, {table}, holds {size}")?,
    }
    write!(f, "; all tables of the solve hold {}", mib(why.held_bytes))?;
    match why.budget_bytes {
        Some(bytes) => write!(f, " and may hold {}", mib(bytes)),
        None => Ok(()),
    }
}

impl Display for Uncompiled {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self {
            Self::PinnedSource(source) => write!(
                f,
                "the compiler does not read its own library: {}",
                Diagnosed(source)
            ),
            Self::Symbols(module) => write!(f, "the compiler named no code of {module}"),
            Self::Lowering { module, sites } => {
                write!(f, "the compiler has no code for {module}")?;
                let mut roots = 0;
                for row in sites {
                    if row.provenance == wire::RefusalOrigin::Root {
                        let comma = if roots == 0 { ":" } else { "," };
                        write!(f, "{comma} {} at line {}", word(row.reason), row.site.line)?;
                        roots += 1;
                    }
                }
                match sites.len() - roots {
                    0 => Ok(()),
                    1 => f.write_str("; 1 more site follows from these"),
                    more => write!(f, "; {more} more sites follow from these"),
                }
            }
            Self::InternalFault {
                module: None,
                message,
            } => write!(f, "the compiler failed: {message}"),
            Self::InternalFault {
                module: Some(module),
                message,
            } => write!(f, "the compiler failed on {module}: {message}"),
            Self::Unanswered { module, gap } => f.write_str(&gap.text(module)),
            Self::Initializer {
                module,
                step,
                message,
            } => write!(
                f,
                "the compiler failed on {module} at the step {}: {message}",
                word(step)
            ),
            Self::Codegen { module, causes } => write!(
                f,
                "the compiler generated no code of {module}: {}",
                codegen::text(causes)
            ),
        }
    }
}
