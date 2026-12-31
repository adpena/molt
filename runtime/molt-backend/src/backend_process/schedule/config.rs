//! What a project says about its own build.
//!
//! One rule merges the sources: the first one that names a field wins. The
//! request is first, then `[tool.molt.build]` of `pyproject.toml`, then
//! `[build]` of `molt.toml`. Directories add up in the same order. A key that
//! nothing here reads is a refusal: the build never ignores what it was told.

use std::cmp::Ordering;
use std::io;
use std::path::{Path, PathBuf};

use serde::de::value::{Error as NameError, StrDeserializer};
use serde::{Deserialize, Serialize};
use toml::{Table, Value};

use super::{BuildRefusal, BuildRequest, Entry, StdlibProfile, TargetPython};

/// The request and its project's config as one.
pub(super) struct Settings {
    pub(super) entry: Option<Entry>,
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
    /// The project does not take the Python of this toolchain.
    Python(String),
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Key {
    EntryFile,
    EntryModule,
    LibPaths,
    PythonVersion,
    StdlibProfile,
}

/// The answers of one file.
#[derive(Default)]
struct Layer {
    entry: Option<Entry>,
    lib_paths: Option<Vec<PathBuf>>,
    python_version: Option<String>,
    stdlib_profile: Option<StdlibProfile>,
}

/// One file while it is read, with the causes that it gives.
struct Reader<'a> {
    file: PathBuf,
    refusals: &'a mut Vec<BuildRefusal>,
}

impl Settings {
    pub(super) fn read(
        request: &BuildRequest,
        python: &TargetPython,
        refusals: &mut Vec<BuildRefusal>,
    ) -> io::Result<Self> {
        let mut settings = Self {
            entry: request.entry.clone(),
            lib_paths: request.lib_paths.clone(),
            stdlib_profile: request.stdlib_profile,
        };
        let mut version = request.python_version.clone();
        if let Some(project) = &request.project_root {
            let project = request.cwd.join(project);
            let mut requires = None;
            for name in ["pyproject.toml", "molt.toml"] {
                let mut reader = Reader {
                    file: project.join(name),
                    refusals,
                };
                let Some(table) = reader.table()? else {
                    continue;
                };
                let layer = if name == "molt.toml" {
                    reader.layer(&project, &table)
                } else {
                    requires = reader
                        .section(&table, "project")
                        .and_then(|project| project.get("requires-python"))
                        .map(|value| (reader.file.clone(), value.clone()));
                    reader
                        .section(&table, "tool")
                        .and_then(|tool| reader.section(tool, "molt"))
                        .map(|molt| reader.layer(&project, molt))
                        .unwrap_or_default()
                };
                if version.is_none()
                    && let Some(named) = &layer.python_version
                    && !python.is_named(named)
                {
                    reader.refuse("python-version", ConfigCause::Python(python.version()));
                }
                version = version.or(layer.python_version);
                settings.entry = settings.entry.or(layer.entry);
                settings
                    .lib_paths
                    .extend(layer.lib_paths.into_iter().flatten());
                settings.stdlib_profile = settings.stdlib_profile.or(layer.stdlib_profile);
            }
            if version.is_none()
                && let Some((file, value)) = requires
            {
                let cause = match value.as_str().and_then(|text| python.is_admitted(text)) {
                    Some(true) => None,
                    Some(false) => Some(ConfigCause::Python(python.version())),
                    None => Some(ConfigCause::Value),
                };
                if let Some(cause) = cause {
                    Reader { file, refusals }.refuse("requires-python", cause);
                }
            }
        }
        if settings.entry.is_none() {
            refusals.push(BuildRefusal::NoEntry);
        }
        Ok(settings)
    }
}

impl Reader<'_> {
    fn refuse(&mut self, key: &str, cause: ConfigCause) {
        self.refusals.push(BuildRefusal::Config(ConfigRefusal {
            file: self.file.clone(),
            key: Some(key.to_owned()),
            cause,
        }));
    }

    fn table(&mut self) -> io::Result<Option<Table>> {
        let error = match std::fs::read_to_string(&self.file) {
            Ok(text) => match text.parse() {
                Ok(table) => return Ok(Some(table)),
                Err(error) => error.to_string(),
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) if error.kind() == io::ErrorKind::InvalidData => error.to_string(),
            Err(error) => return Err(error),
        };
        self.refusals.push(BuildRefusal::Config(ConfigRefusal {
            file: self.file.clone(),
            key: None,
            cause: ConfigCause::Syntax(error),
        }));
        Ok(None)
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
    fn layer(&mut self, project: &Path, molt: &Table) -> Layer {
        let mut layer = Layer::default();
        if let Some(build) = self.section(molt, "build") {
            for (name, value) in build {
                self.setting(&mut layer, project, name, value);
            }
        }
        for (name, value) in molt {
            // `molt.toml` is Molt's table, so it has no `tool` in it.
            let other_command = value.is_table() && name != "capabilities" && name != "tool";
            if name != "build" && !other_command {
                self.refuse(name, ConfigCause::Unread);
            }
        }
        layer
    }

    fn setting(&mut self, layer: &mut Layer, project: &Path, name: &str, value: &Value) {
        let spelling = name.replace('_', "-");
        let Ok(key) = Key::deserialize(StrDeserializer::<NameError>::new(&spelling)) else {
            return self.refuse(name, ConfigCause::Unread);
        };
        // A path is from the project that names it.
        let from_project = |path: PathBuf| project.join(path);
        let stored = match key {
            Key::EntryFile => {
                let script = |path| Entry::Script(from_project(path));
                store(&mut layer.entry, parse(value).map(script))
            }
            Key::EntryModule => store(&mut layer.entry, parse(value).map(Entry::Module)),
            Key::LibPaths => {
                let paths = parse::<Vec<PathBuf>>(value);
                let paths = paths.map(|paths| paths.into_iter().map(from_project).collect());
                store(&mut layer.lib_paths, paths)
            }
            Key::PythonVersion => store(&mut layer.python_version, parse(value)),
            Key::StdlibProfile => store(&mut layer.stdlib_profile, parse(value)),
        };
        if let Err(cause) = stored {
            self.refuse(name, cause);
        }
    }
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
