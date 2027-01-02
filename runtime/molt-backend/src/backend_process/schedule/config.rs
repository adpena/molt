//! What a project says about its own build.
//!
//! `[tool.molt.build]` of `pyproject.toml` is the one source. A field that the
//! request names wins over it. Directories add up, the request's first. A key
//! that this build cannot obey is a refusal that says who decides it: the build
//! never ignores what it was told. So a build key in `molt.toml` is refused with its home.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};

use molt_build_record::writer::path_text;
use serde::de::value::{Error as NameError, StrDeserializer};
use serde::{Deserialize, Serialize};
use toml::{Table, Value};

use crate::backend_process::cause_text::as_text;

use super::{
    BuildFault, BuildProfile, BuildRefusal, BuildRequest, Capabilities, CapabilityInput,
    CapabilityRequest, Entry, InputOwner, Inputs, Project, StdlibProfile, TargetPython,
};

/// The request and its project's config as one.
pub(super) struct Settings<'a> {
    /// The Python of the program. None: a cause says why.
    pub(super) python: Option<&'a TargetPython>,
    pub(super) entry: Option<(Entry, InputOwner)>,
    /// The physical directory of the project.
    pub(super) project: Option<PathBuf>,
    pub(super) lib_paths: Vec<PathBuf>,
    /// None: the receipt's.
    pub(super) build_profile: Option<BuildProfile>,
    /// None leaves the choice to the toolchain receipt.
    pub(super) stdlib_profile: Option<StdlibProfile>,
    /// The program's file, from `out_dir` or else from the project.
    pub(super) output: Option<PathBuf>,
    pub(super) out_dir: Option<PathBuf>,
    pub(super) capabilities: CapabilityRequest,
}

#[derive(Serialize)]
pub(super) struct ConfigRefusal {
    #[serde(serialize_with = "path_text")]
    file: PathBuf,
    key: Option<String>,
    cause: ConfigCause,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum ConfigCause {
    Syntax(#[serde(serialize_with = "as_text")] Box<toml::de::Error>),
    NotUtf8(#[serde(serialize_with = "as_text")] std::str::Utf8Error),
    /// No part of Molt reads the key.
    Unread,
    /// The caller of the compiler decides this, from the arguments of its user.
    Caller,
    /// The step that writes the toolchain receipt decides this.
    Toolchain,
    /// The compiler has no code for this value yet.
    Unwired,
    /// The value is not one that the key can have.
    Value,
    /// The table answers one question twice.
    Repeated,
    /// This file is no source of the build. The key belongs in
    /// `pyproject.toml`, in the table of this name.
    Moved(&'static str),
}

const HOME: &str = "tool.molt.build";

impl std::fmt::Display for ConfigRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: ", self.file.display())?;
        if let Some(key) = &self.key {
            write!(f, "{key}: ")?;
        }
        self.cause.fmt(f)
    }
}

impl std::fmt::Display for ConfigCause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Syntax(error) => error.fmt(f),
            Self::NotUtf8(error) => error.fmt(f),
            Self::Unread => f.write_str("no part of Molt reads this key"),
            Self::Caller => f.write_str("only an option of the command can say this"),
            Self::Toolchain => {
                f.write_str("the step that writes the toolchain receipt decides this")
            }
            Self::Unwired => f.write_str("the compiler has no code for this value yet"),
            Self::Value => f.write_str("the key cannot have this value"),
            Self::Repeated => f.write_str("the table answers one question twice"),
            Self::Moved(table) => {
                write!(
                    f,
                    "this file is not read: put the key in [{table}] of pyproject.toml"
                )
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Key {
    EntryFile,
    EntryModule,
    LibPaths,
    PythonVersion,
    StdlibProfile,
    Profile,
    BuildProfile,
    Target,
    Emit,
    Output,
    OutDir,
    // The caller's.
    Cache,
    CacheDir,
    CacheReport,
    RespectPythonpath,
    Deterministic,
    DeterministicWarn,
    Diagnostics,
    BuildDiagnostics,
    DiagnosticsFile,
    BuildDiagnosticsFile,
    DiagnosticsVerbosity,
    BuildDiagnosticsVerbosity,
    Capabilities,
    // The toolchain's.
    Trusted,
    Sysroot,
    SysrootPath,
    // No code reads these yet.
    IncludeModules,
    LinkedOutput,
    EmitIr,
    Linked,
    RequireLinked,
    PgoProfile,
    RuntimeFeedback,
    TypeHints,
    TypeFacts,
}

/// The tables of Molt's config. Each one is of a command, and this build reads
/// only its own.
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum CommandTable {
    Build,
    Run,
    Compare,
    Test,
    Diff,
    Deploy,
    Extension,
    Publish,
    Deps,
    Dx,
}

/// What the project's build table says.
#[derive(Default)]
struct Build {
    entry: Option<Entry>,
    lib_paths: Option<Vec<PathBuf>>,
    python_version: Option<String>,
    stdlib_profile: Option<StdlibProfile>,
    build_profile: Option<BuildProfile>,
    output: Option<PathBuf>,
    out_dir: Option<PathBuf>,
    capabilities: CapabilityRequest,
}

/// One file while it is read, with the causes that it gives.
struct Reader<'a> {
    file: PathBuf,
    inputs: &'a mut Inputs,
}

impl<'a> Settings<'a> {
    pub(super) fn read(
        request: &BuildRequest,
        pythons: &'a [TargetPython],
        inputs: &mut Inputs,
    ) -> Self {
        let named = |name: &String| pythons.iter().find(|python| python.is_named(name));
        let mut settings = Self {
            python: match &request.python_version {
                Some(name) => named(name),
                None => pythons.first(),
            },
            entry: (request.entry.clone()).map(|entry| (entry, InputOwner::Request)),
            project: project(request, inputs),
            lib_paths: request.lib_paths.clone(),
            stdlib_profile: request.stdlib_profile,
            build_profile: request.build_profile,
            output: None,
            out_dir: None,
            capabilities: match &request.capabilities {
                Some(text) => {
                    CapabilityRequest::named(text, &request.cwd, InputOwner::Request, inputs)
                }
                None => CapabilityRequest::Unasked,
            },
        };
        let lacks = |asked: &str| BuildFault::Python {
            asked: asked.to_owned(),
            have: pythons.iter().map(TargetPython::version).collect(),
        };
        if let (Some(name), None) = (&request.python_version, settings.python) {
            inputs.faults.push(lacks(name));
        }
        if let Some(project) = settings.project.clone() {
            Reader {
                file: project.join("molt.toml"),
                inputs: &mut *inputs,
            }
            .refuse_moved();
            let mut reader = Reader {
                file: project.join("pyproject.toml"),
                inputs: &mut *inputs,
            };
            let table = reader.table().unwrap_or_default();
            let build = reader
                .section(&table, "tool")
                .and_then(|tool| reader.section(tool, "molt"))
                .map(|molt| reader.build(&project, molt))
                .unwrap_or_default();
            if request.python_version.is_none() {
                if let Some(name) = &build.python_version {
                    settings.python = named(name);
                    let is_version = || Clause::read(name).is_some_and(|read| !read.family);
                    if settings.python.is_none() {
                        if is_version() {
                            reader.inputs.faults.push(lacks(name));
                        } else {
                            reader.refuse("python-version", ConfigCause::Value);
                        }
                    }
                } else if let Some(requires) = reader
                    .section(&table, "project")
                    .and_then(|project| project.get("requires-python"))
                {
                    // The first that the project admits.
                    let text = requires.as_str().unwrap_or_default();
                    let admitted =
                        Some(text)
                            .filter(|text| !text.trim().is_empty())
                            .and_then(|text| {
                                let answers = pythons.iter().map(|python| python.is_admitted(text));
                                answers.collect::<Option<Vec<_>>>()
                            });
                    let first = |admitted: &Vec<bool>| admitted.iter().position(|admits| *admits);
                    settings.python = admitted.as_ref().and_then(first).map(|at| &pythons[at]);
                    if admitted.is_none() {
                        reader.refuse("requires-python", ConfigCause::Value);
                    } else if settings.python.is_none() {
                        reader.inputs.faults.push(lacks(text));
                    }
                }
            }
            let owner = InputOwner::File(reader.file);
            settings.entry = settings.entry.or(build.entry.map(|entry| (entry, owner)));
            settings
                .lib_paths
                .extend(build.lib_paths.into_iter().flatten());
            settings.stdlib_profile = settings.stdlib_profile.or(build.stdlib_profile);
            settings.build_profile = settings.build_profile.or(build.build_profile);
            settings.output = build.output;
            settings.out_dir = build.out_dir;
            settings.capabilities = settings.capabilities.or(build.capabilities);
        }
        if let Some(python) = settings.python
            && python.upstream.is_none()
        {
            (inputs.faults).push(BuildFault::PythonSources(python.version()));
        }
        if settings.entry.is_none() {
            inputs.faults.push(BuildFault::NoEntry);
        }
        settings
    }
}

/// The first directory from the entry's up that has a mark of a project, or
/// else from the working directory. A program with no mark is its own project.
/// The build record has each look, so a new mark is a miss.
fn project(request: &BuildRequest, inputs: &mut Inputs) -> Option<PathBuf> {
    match &request.project_root {
        Project::None => return None,
        Project::At(root) => return inputs.existing(root).map(|root| root.physical),
        Project::OfEntry => {}
    }
    let cwd = inputs.look(&request.cwd).map(|cwd| cwd.physical);
    let own = match &request.entry {
        Some(Entry::Script(script)) => inputs
            .look(script)
            .and_then(|script| Some(script.physical.parent()?.to_owned())),
        Some(Entry::Module(_)) | None => None,
    };
    let starts: Vec<_> = own.into_iter().chain(cwd).collect();
    let marked = starts.iter().find_map(|start| {
        start.ancestors().find(|directory| {
            let mut marks = ["pyproject.toml", ".git"].into_iter();
            marks.any(|mark| inputs.look(&directory.join(mark)).is_some())
        })
    });
    marked
        .map(Path::to_owned)
        .or_else(|| starts.into_iter().next())
}

impl Reader<'_> {
    fn refuse(&mut self, key: &str, cause: ConfigCause) {
        self.inputs
            .refusals
            .push(BuildRefusal::Config(ConfigRefusal {
                file: self.file.clone(),
                key: Some(key.to_owned()),
                cause,
            }));
    }

    fn table(&mut self) -> Option<Table> {
        let content = self.inputs.read(&self.file)?;
        let cause = match std::str::from_utf8(&content) {
            Ok(text) => match text.parse() {
                Ok(table) => return Some(table),
                Err(error) => ConfigCause::Syntax(Box::new(error)),
            },
            Err(error) => ConfigCause::NotUtf8(error),
        };
        self.inputs
            .refusals
            .push(BuildRefusal::Config(ConfigRefusal {
                file: self.file.clone(),
                key: None,
                cause,
            }));
        None
    }

    fn section<'t>(&mut self, table: &'t Table, name: &str) -> Option<&'t Table> {
        let value = table.get(name)?;
        let section = value.as_table();
        if section.is_none() {
            self.refuse(name, ConfigCause::Value);
        }
        section
    }

    /// Molt's own table.
    fn build(&mut self, project: &Path, molt: &Table) -> Build {
        let mut build = Build::default();
        for (name, value) in self.section(molt, "build").into_iter().flatten() {
            self.setting(&mut build, project, name, value);
        }
        // Those of each command. The build's own win over them.
        let common = "capabilities";
        if let Some(value) = molt.get(common) {
            let held = self.capabilities(project, common, value);
            build.capabilities = build.capabilities.or(held);
        }
        for name in unassigned(molt).filter(|name| *name != common) {
            self.refuse(name, ConfigCause::Unread);
        }
        build
    }

    /// The step of the runtime reads the names. Here is only the form.
    fn capabilities(&mut self, project: &Path, key: &str, value: &Value) -> CapabilityRequest {
        let owner = InputOwner::File(self.file.clone());
        let input = match value {
            Value::String(text) => {
                return CapabilityRequest::named(text, project, owner, self.inputs);
            }
            Value::Array(_) => parse(value).map(CapabilityInput::Names),
            Value::Table(policy) => Some(CapabilityInput::Policy(policy.clone())),
            _ => None,
        };
        let Some(input) = input else {
            self.refuse(key, ConfigCause::Value);
            return CapabilityRequest::Lost;
        };
        CapabilityRequest::Given(Capabilities { input, owner })
    }

    /// `molt.toml` had the build keys in `[build]`, in `[tool.molt.build]`, or
    /// in no table.
    fn refuse_moved(&mut self) {
        let Some(root) = self.table() else {
            return;
        };
        let nested = |path: &[&str]| {
            path.iter()
                .try_fold(&root, |table, name| table.get(*name)?.as_table())
        };
        let tables = [nested(&["build"]), nested(&["tool", "molt", "build"])];
        let keys = tables.into_iter().flatten().flat_map(Table::keys);
        let molt = nested(&["tool", "molt"]).into_iter().flat_map(unassigned);
        let root = unassigned(&root).filter(|name| *name != "tool");
        for name in keys.chain(molt).chain(root) {
            self.refuse(name, ConfigCause::Moved(HOME));
        }
    }

    fn setting(&mut self, build: &mut Build, project: &Path, name: &str, value: &Value) {
        let spelling = name.replace('_', "-");
        let Some(key) = spelled(&spelling) else {
            return self.refuse(name, ConfigCause::Unread);
        };
        // A path is from the project that names it.
        let from_project = |path: PathBuf| project.join(path);
        let stored = match key {
            Key::EntryFile => {
                let script = |path| Entry::Script(from_project(path));
                store(&mut build.entry, parse(value).map(script))
            }
            Key::EntryModule => store(&mut build.entry, parse(value).map(Entry::Module)),
            Key::LibPaths => {
                let paths = parse::<Vec<PathBuf>>(value);
                let paths = paths.map(|paths| paths.into_iter().map(from_project).collect());
                store(&mut build.lib_paths, paths)
            }
            Key::PythonVersion => store(&mut build.python_version, parse(value)),
            Key::StdlibProfile => store(&mut build.stdlib_profile, parse(value)),
            Key::Profile | Key::BuildProfile => store(&mut build.build_profile, parse(value)),
            Key::Target => only(value, "native"),
            Key::Emit => only(value, "bin"),
            Key::Output => store(&mut build.output, output_path(value)),
            Key::OutDir => store(&mut build.out_dir, output_path(value).map(from_project)),
            Key::Cache
            | Key::CacheDir
            | Key::CacheReport
            | Key::RespectPythonpath
            | Key::Deterministic
            | Key::DeterministicWarn
            | Key::Diagnostics
            | Key::BuildDiagnostics
            | Key::DiagnosticsFile
            | Key::BuildDiagnosticsFile
            | Key::DiagnosticsVerbosity
            | Key::BuildDiagnosticsVerbosity => Err(ConfigCause::Caller),
            Key::Capabilities => {
                build.capabilities = self.capabilities(project, name, value);
                Ok(())
            }
            Key::Trusted | Key::Sysroot | Key::SysrootPath => Err(ConfigCause::Toolchain),
            Key::IncludeModules
            | Key::LinkedOutput
            | Key::EmitIr
            | Key::Linked
            | Key::RequireLinked
            | Key::PgoProfile
            | Key::RuntimeFeedback
            | Key::TypeHints
            | Key::TypeFacts => Err(ConfigCause::Unwired),
        };
        if let Err(cause) = stored {
            self.refuse(name, cause);
        }
    }
}

/// The keys of Molt's table that are no table of a command.
fn unassigned(molt: &Table) -> impl Iterator<Item = &String> {
    molt.iter()
        .filter(|(name, value)| !value.is_table() || spelled::<CommandTable>(name).is_none())
        .map(|(name, _)| name)
}

fn spelled<'de, T: Deserialize<'de>>(name: &'de str) -> Option<T> {
    T::deserialize(StrDeserializer::<NameError>::new(name)).ok()
}

fn parse<'de, T: Deserialize<'de>>(value: &Value) -> Option<T> {
    value.clone().try_into().ok()
}

/// No code expands `~`, and a directory of that name is not what it says.
fn output_path(value: &Value) -> Option<PathBuf> {
    parse::<PathBuf>(value).filter(|path| {
        let first = path.components().next();
        first.is_some_and(|first| !first.as_os_str().as_encoded_bytes().starts_with(b"~"))
    })
}

/// The one value of this key that the compiler has code for.
fn only(value: &Value, wired: &str) -> Result<(), ConfigCause> {
    match value.as_str() {
        Some(name) if name == wired => Ok(()),
        Some(_) => Err(ConfigCause::Unwired),
        None => Err(ConfigCause::Value),
    }
}

fn store<T>(place: &mut Option<T>, value: Option<T>) -> Result<(), ConfigCause> {
    let value = value.ok_or(ConfigCause::Value)?;
    if place.is_some() {
        return Err(ConfigCause::Repeated);
    }
    *place = Some(value);
    Ok(())
}

impl TargetPython {
    pub(super) fn version(&self) -> String {
        format!("3.{}.{}", self.minor, self.micro)
    }

    /// If `name` is this Python: its version, or only its minor release.
    pub(super) fn is_named(&self, name: &str) -> bool {
        name == format!("3.{}", self.minor) || name == self.version()
    }

    /// If a version specifier (PEP 440) admits this Python. None: it is no
    /// specifier. The `packaging` library drops an empty clause, and so does
    /// this. This Python is a final release.
    fn is_admitted(&self, specifier: &str) -> Option<bool> {
        let mut admitted = true;
        for clause in specifier.split(',').map(str::trim) {
            if !clause.is_empty() {
                admitted &= self.is_in(clause)?;
            }
        }
        Some(admitted)
    }

    fn is_in(&self, clause: &str) -> Option<bool> {
        let operators = ["===", "~=", "==", "!=", "<=", ">=", "<", ">"];
        let (operator, version) = operators
            .iter()
            .find_map(|name| Some((*name, clause.strip_prefix(name)?.trim())))?;
        if operator == "===" {
            // The text itself, and no space can be in it.
            let is_text = !version.contains(char::is_whitespace);
            return is_text.then(|| version == self.version());
        }
        let equality = matches!(operator, "==" | "!=");
        let Clause {
            epoch,
            release: parts,
            family,
            nearest,
            local,
        } = Clause::read(version)?;
        if local && !equality || family && !equality {
            return None;
        }
        let release = [3, u64::from(self.minor), u64::from(self.micro)];
        let part = |parts: &[u64], index: usize| parts.get(index).copied().unwrap_or(0);
        let within = |parts: &[u64]| {
            epoch == 0 && (0..parts.len()).all(|index| part(&release, index) == parts[index])
        };
        // This Python has the epoch 0. No version with a suffix equals it.
        let order = 0.cmp(&epoch).then_with(|| {
            (0..parts.len().max(release.len()))
                .map(|index| part(&release, index).cmp(&part(&parts, index)))
                .find(|order| order.is_ne())
                .unwrap_or(nearest)
        });
        let equal = if family {
            within(&parts)
        } else {
            order.is_eq() && !local
        };
        Some(match operator {
            "==" => equal,
            "!=" => !equal,
            "<=" => order.is_le(),
            ">=" => order.is_ge(),
            "<" => order.is_lt(),
            ">" => order.is_gt(),
            // `~= 3.12` is `>= 3.12, == 3.*`.
            _ => {
                let (_, family) = parts.split_last().filter(|(_, rest)| !rest.is_empty())?;
                order.is_ge() && within(family)
            }
        })
    }
}

/// The version of one clause.
struct Clause {
    epoch: u64,
    release: Vec<u64>,
    /// The version ends with `.*`.
    family: bool,
    /// The place of the final release beside this version, which has the same
    /// numbers: a pre-release is before it, and a post-release after it.
    nearest: Ordering,
    local: bool,
}

impl Clause {
    fn read(version: &str) -> Option<Self> {
        let version = version.to_ascii_lowercase();
        let version = version.strip_prefix('v').unwrap_or(&version);
        let (epoch, version) = version.split_once('!').unwrap_or(("0", version));
        let (version, local) = match version.split_once('+') {
            Some((version, local)) => (version, Some(local)),
            None => (version, None),
        };
        let named = |local: &str| {
            let mut parts = local.split(['-', '_', '.']);
            parts.all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric()))
        };
        if local.is_some_and(|local| !named(local)) {
            return None;
        }
        let mut release = Vec::new();
        let mut rest = version;
        loop {
            let (part, after) = digits(rest);
            release.push(part.parse().ok()?);
            rest = after;
            match rest.strip_prefix('.') {
                Some(next) if next.starts_with(|c: char| c.is_ascii_digit()) => rest = next,
                _ => break,
            }
        }
        let family = rest == ".*" && local.is_none();
        let mut nearest = Ordering::Equal;
        if !family {
            let before = &["alpha", "a", "beta", "b", "preview", "pre", "c", "rc"];
            let suffixes: [(&[&str], _); 3] = [
                (before, Ordering::Greater),
                (&["post", "rev", "r"], Ordering::Less),
                (&["dev"], Ordering::Greater),
            ];
            for (names, place) in suffixes {
                let found = names.iter().find_map(|name| {
                    let named = unseparated(rest).strip_prefix(name)?;
                    Some(digits(unseparated(named)).1)
                });
                // `3.12-1` is a post-release without its name.
                let bare = || {
                    let number = rest.strip_prefix('-').filter(|_| place.is_lt())?;
                    let (number, after) = digits(number);
                    (!number.is_empty()).then_some(after)
                };
                if let Some(after) = found.or_else(bare) {
                    rest = after;
                    nearest = nearest.then(place);
                }
            }
            if !rest.is_empty() {
                return None;
            }
        }
        Some(Self {
            epoch: epoch.parse().ok()?,
            release,
            family,
            nearest,
            local: local.is_some(),
        })
    }
}

/// The digits at the start of a text, and the rest of it.
fn digits(text: &str) -> (&str, &str) {
    text.split_at(
        text.find(|c: char| !c.is_ascii_digit())
            .unwrap_or(text.len()),
    )
}

fn unseparated(text: &str) -> &str {
    text.strip_prefix(['-', '_', '.']).unwrap_or(text)
}
