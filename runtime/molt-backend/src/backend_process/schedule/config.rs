//! What a project says about its own build.
//!
//! `[tool.molt.build]` of `pyproject.toml` is the one source. A field that the
//! request names wins over it. Directories add up, the request's first. A key
//! that nothing here reads is a refusal: the build never ignores what it was
//! told. So a build key in `molt.toml` is refused with its home.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};

use serde::de::value::{Error as NameError, StrDeserializer};
use serde::{Deserialize, Serialize};
use toml::{Table, Value};

use super::{BuildRefusal, BuildRequest, Entry, Inputs, Project, StdlibProfile, TargetPython};

/// The request and its project's config as one.
pub(super) struct Settings<'a> {
    /// The Python of the program. None: a refusal says why.
    pub(super) python: Option<&'a TargetPython>,
    pub(super) entry: Option<Entry>,
    /// The physical directory of the project.
    pub(super) project: Option<PathBuf>,
    pub(super) lib_paths: Vec<PathBuf>,
    /// None leaves the choice to the toolchain receipt.
    pub(super) stdlib_profile: Option<StdlibProfile>,
}

#[derive(Serialize)]
pub(super) struct ConfigRefusal {
    file: PathBuf,
    key: Option<String>,
    cause: ConfigCause,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum ConfigCause {
    Syntax(String),
    /// No part of this build reads the key.
    Unread,
    /// The value is not one that the key can have.
    Value,
    /// The table answers one question twice.
    Repeated,
    /// The project takes no Python of this toolchain, which has these.
    Python(Vec<String>),
    /// This file is no source of the build. The key belongs in
    /// `pyproject.toml`, in the table of this name.
    Moved(&'static str),
}

const HOME: &str = "tool.molt.build";

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Key {
    EntryFile,
    EntryModule,
    LibPaths,
    PythonVersion,
    StdlibProfile,
}

/// What the project's build table says.
#[derive(Default)]
struct Build {
    entry: Option<Entry>,
    lib_paths: Option<Vec<PathBuf>>,
    python_version: Option<String>,
    stdlib_profile: Option<StdlibProfile>,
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
            entry: request.entry.clone(),
            project: project(request, inputs),
            lib_paths: request.lib_paths.clone(),
            stdlib_profile: request.stdlib_profile,
        };
        if let (Some(name), None) = (&request.python_version, settings.python) {
            inputs.refusals.push(BuildRefusal::Python(name.clone()));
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
                let other =
                    || ConfigCause::Python(pythons.iter().map(TargetPython::version).collect());
                if let Some(name) = &build.python_version {
                    settings.python = named(name);
                    if settings.python.is_none() {
                        reader.refuse("python-version", other());
                    }
                } else if let Some(requires) = reader
                    .section(&table, "project")
                    .and_then(|project| project.get("requires-python"))
                {
                    // The first that the project admits.
                    let admitted = requires.as_str().and_then(|text| {
                        let answers = pythons.iter().map(|python| python.is_admitted(text));
                        answers.collect::<Option<Vec<_>>>()
                    });
                    let first = |admitted: &Vec<bool>| admitted.iter().position(|admits| *admits);
                    settings.python = admitted.as_ref().and_then(first).map(|at| &pythons[at]);
                    if admitted.is_none() {
                        reader.refuse("requires-python", ConfigCause::Value);
                    } else if settings.python.is_none() {
                        reader.refuse("requires-python", other());
                    }
                }
            }
            settings.entry = settings.entry.or(build.entry);
            settings
                .lib_paths
                .extend(build.lib_paths.into_iter().flatten());
            settings.stdlib_profile = settings.stdlib_profile.or(build.stdlib_profile);
        }
        if let Some(python) = settings.python
            && python.upstream.is_none()
        {
            (inputs.refusals).push(BuildRefusal::PythonSources(python.version()));
        }
        if settings.entry.is_none() {
            inputs.refusals.push(BuildRefusal::NoEntry);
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
        Project::At(root) => return inputs.existing(&request.cwd.join(root)),
        Project::OfEntry => {}
    }
    let cwd = inputs.look(&request.cwd);
    let own = match &request.entry {
        Some(Entry::Script(script)) => inputs
            .look(&request.cwd.join(script))
            .and_then(|script| Some(script.parent()?.to_owned())),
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
        let error = match String::from_utf8(content) {
            Ok(text) => match text.parse() {
                Ok(table) => return Some(table),
                Err(error) => error.to_string(),
            },
            Err(error) => error.to_string(),
        };
        self.inputs
            .refusals
            .push(BuildRefusal::Config(ConfigRefusal {
                file: self.file.clone(),
                key: None,
                cause: ConfigCause::Syntax(error),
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

    /// Molt's own table. Each table in it is of one command.
    fn build(&mut self, project: &Path, molt: &Table) -> Build {
        let mut build = Build::default();
        for (name, value) in self.section(molt, "build").into_iter().flatten() {
            self.setting(&mut build, project, name, value);
        }
        for name in unassigned(molt) {
            self.refuse(name, ConfigCause::Unread);
        }
        build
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
        for name in keys.chain(unassigned(&root)) {
            self.refuse(name, ConfigCause::Moved(HOME));
        }
    }

    fn setting(&mut self, build: &mut Build, project: &Path, name: &str, value: &Value) {
        let spelling = name.replace('_', "-");
        let Ok(key) = Key::deserialize(StrDeserializer::<NameError>::new(&spelling)) else {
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
        };
        if let Err(cause) = stored {
            self.refuse(name, cause);
        }
    }
}

/// The keys of Molt's table that are in no table of a command.
fn unassigned(molt: &Table) -> impl Iterator<Item = &String> {
    molt.iter()
        .filter(|(name, value)| !value.is_table() || *name == "capabilities")
        .map(|(name, _)| name)
}

fn parse<'de, T: Deserialize<'de>>(value: &Value) -> Option<T> {
    value.clone().try_into().ok()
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

    /// If each clause of a version specifier (PEP 440) admits this Python. None
    /// is a clause that this does not read, such as one with an epoch.
    fn is_admitted(&self, specifier: &str) -> Option<bool> {
        let release = [3, u64::from(self.minor), u64::from(self.micro)];
        let part = |index: usize| release.get(index).copied().unwrap_or(0);
        let mut admitted = true;
        for clause in specifier.split(',').map(str::trim) {
            let operators = ["===", "~=", "==", "!=", "<=", ">=", "<", ">"];
            let (operator, version) = operators
                .iter()
                .find_map(|name| Some((*name, clause.strip_prefix(name)?.trim())))?;
            if operator == "===" {
                admitted &= version == self.version();
                continue;
            }
            let family = version.strip_suffix(".*");
            let version = family.unwrap_or(version);
            let end = version
                .find(|c: char| !c.is_ascii_digit() && c != '.')
                .unwrap_or(version.len());
            let (numbers, suffix) = version.split_at(end);
            let parts = numbers
                .strip_suffix('.')
                .filter(|_| !suffix.is_empty())
                .unwrap_or(numbers)
                .split('.')
                .map(|part| part.parse().ok())
                .collect::<Option<Vec<u64>>>()?;
            // This Python is a final release. No version with a suffix equals
            // it: a pre-release is before its release, a post-release after.
            let suffix = suffix.trim_start_matches(['-', '_']);
            let starts = |names: &[&str]| names.iter().any(|name| suffix.starts_with(name));
            let nearest = if suffix.is_empty() {
                Ordering::Equal
            } else if suffix.contains(['+', '!']) {
                return None;
            } else if starts(&["a", "b", "c", "rc", "pre", "dev"]) {
                Ordering::Greater
            } else if starts(&["post", "rev", "r"]) {
                Ordering::Less
            } else {
                return None;
            };
            let within = |parts: &[u64]| (0..parts.len()).all(|index| part(index) == parts[index]);
            let order = (0..parts.len().max(release.len()))
                .map(|index| part(index).cmp(&parts.get(index).copied().unwrap_or(0)))
                .find(|order| order.is_ne())
                .unwrap_or(nearest);
            admitted &= match (operator, family) {
                ("==", Some(_)) if suffix.is_empty() => within(&parts),
                ("!=", Some(_)) if suffix.is_empty() => !within(&parts),
                (_, Some(_)) => return None,
                ("==", None) => order.is_eq(),
                ("!=", None) => order.is_ne(),
                ("<=", None) => order.is_le(),
                (">=", None) => order.is_ge(),
                ("<", None) => order.is_lt(),
                (">", None) => order.is_gt(),
                // `~= 3.12` is `>= 3.12, == 3.*`.
                (_, None) => {
                    let (_, family) = parts.split_last().filter(|(_, rest)| !rest.is_empty())?;
                    order.is_ge() && within(family)
                }
            };
        }
        Some(admitted)
    }
}
