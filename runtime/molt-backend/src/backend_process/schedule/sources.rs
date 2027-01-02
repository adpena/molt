//! Which directories a program can import from, and in which order.
//!
//! The program's own directory is first, then its project, then the SDK, then
//! the packages of the project's environment, as in CPython. The image route
//! places the pinned Lib and the startup modules itself, and it finds the
//! runtime's own modules, so none of them is an input here.

use std::io;
use std::path::{Path, PathBuf};

use molt_build_record::writer::Place;
use molt_source_capture::host::Kind;

use super::config::Settings;
use super::{
    BuildFault, BuildNote, BuildRefusal, BuildRequest, CModules, Entry, InputOwner, Inputs, Sdk,
    Source, TargetPython, wire,
};

/// The user's part of the search, and the entry.
pub(super) struct Roots {
    cwd: String,
    selector: wire::ProgramEntrySelector,
    /// In search order. A directory has one place, the first.
    search: Vec<(wire::ProgramRootKind, String)>,
    /// The installed packages. The standard library comes before them.
    environment: Vec<String>,
    /// The project owns the sources below it. It is not a place to import from.
    project: Option<String>,
    external_packages: Vec<String>,
}

/// Collect each cause that stops this request. No roots means that one of the
/// causes is in the entry or in the working directory.
pub(super) fn roots(
    request: &BuildRequest,
    settings: &Settings<'_>,
    inputs: &mut Inputs,
) -> Option<Roots> {
    use wire::ProgramRootKind::{External, Program};
    let cwd = inputs.existing(&request.cwd).map(|cwd| cwd.physical);
    let entry = settings
        .entry
        .as_ref()
        .zip(cwd.as_deref())
        .and_then(|((entry, owner), cwd)| start(entry, owner, cwd, inputs));
    let mut search = Vec::new();
    if let Some((directory, _)) = &entry {
        place(&mut search, Program, directory, inputs);
    }
    for directory in &request.module_roots {
        if let Some(directory) = inputs.existing(directory) {
            place(&mut search, External, &directory.physical, inputs);
        }
    }
    let project = &settings.project;
    if let Some(project) = project {
        for name in ["src", "vendor/packages", "vendor/local"] {
            if let Some(directory) = inputs.directory(&project.join(name)) {
                place(&mut search, Program, &directory, inputs);
            }
        }
    }
    for directory in &settings.lib_paths {
        if let Some(directory) = inputs.existing(directory) {
            place(&mut search, External, &directory.physical, inputs);
        }
    }
    let mut environment = Vec::new();
    for name in [".venv", ".molt-venv"] {
        let Some(project) = project.as_ref().filter(|_| !request.skip_environment) else {
            break;
        };
        for directory in site_directories(&project.join(name), settings.python, inputs) {
            if let Some(directory) = inputs.text(&directory)
                && !environment.contains(&directory)
                && !search.iter().any(|(_, path)| *path == directory)
            {
                environment.push(directory);
            }
        }
    }
    let project = (project.as_ref()).and_then(|project| inputs.text(project));
    for (kind, path) in &mut search {
        if project.as_ref() == Some(path) {
            *kind = Program;
        }
    }
    let mut external_packages = request.external_packages.clone();
    external_packages.sort_unstable();
    external_packages.dedup();
    let (_, selector) = entry?;
    Some(Roots {
        cwd: inputs.text(&cwd?)?,
        selector,
        search,
        environment,
        project,
        external_packages,
    })
}

/// CPython's `sys.path[0]`, and the entry as the search reads it.
fn start(
    entry: &Entry,
    owner: &InputOwner,
    cwd: &Path,
    inputs: &mut Inputs,
) -> Option<(PathBuf, wire::ProgramEntrySelector)> {
    let (directory, kind, value) = match entry {
        Entry::Script(script) => {
            // The directory of the file that a link names.
            let Place { physical, kind } = inputs.existing(script)?;
            if kind == Kind::Directory {
                match owner {
                    InputOwner::Request => {
                        let fault = BuildFault::EntryDirectory(script.clone());
                        inputs.faults.push(fault);
                    }
                    InputOwner::File(_) => {
                        let refusal = BuildRefusal::Unwired(Source::EntryDirectory);
                        inputs.refusals.push(refusal);
                    }
                }
                return None;
            }
            (
                physical.parent()?.to_owned(),
                wire::ProgramEntrySelectorKind::File,
                inputs.text(script)?,
            )
        }
        Entry::Module(name) => (
            cwd.to_owned(),
            wire::ProgramEntrySelectorKind::Module,
            name.clone(),
        ),
    };
    Some((directory, wire::ProgramEntrySelector { kind, value }))
}

/// A directory has one place in the search, the first.
fn place(
    search: &mut Vec<(wire::ProgramRootKind, String)>,
    kind: wire::ProgramRootKind,
    directory: &Path,
    inputs: &mut Inputs,
) {
    let Some(directory) = inputs.text(directory) else {
        return;
    };
    match search.iter_mut().find(|(_, path)| *path == directory) {
        // The program's own source is never third-party code.
        Some((held, _)) if kind == wire::ProgramRootKind::Program => *held = kind,
        Some(_) => {}
        None => search.push((kind, directory)),
    }
}

/// What a virtual environment adds to `sys.path`, in order: its packages for
/// the target's Python, then the directories that its `.pth` files name.
///
/// A program starts without `site`, so no line of a `.pth` file runs. A line
/// that names a directory is no code: it says where a package is.
fn site_directories(
    environment: &Path,
    python: Option<&TargetPython>,
    inputs: &mut Inputs,
) -> Vec<PathBuf> {
    let file = environment.join("pyvenv.cfg");
    // Without this file CPython sees no environment.
    let Some(settings) = inputs.read(&file) else {
        return Vec::new();
    };
    let Ok(settings) = String::from_utf8(settings) else {
        inputs.refusals.push(BuildRefusal::PathEntry(file));
        return Vec::new();
    };
    let system = settings
        .lines()
        .filter_map(|line| line.split_once('='))
        .rfind(|(key, _)| {
            key.trim()
                .eq_ignore_ascii_case("include-system-site-packages")
        });
    if system.is_none_or(|(_, value)| value.trim().eq_ignore_ascii_case("true")) {
        (inputs.refusals).push(BuildRefusal::Unwired(Source::SystemSitePackages));
    }
    // The packages are of one Python. Another cause names a build without one.
    let Some(python) = python else {
        return Vec::new();
    };
    let packages = environment.join(if python.sys_platform == "win32" {
        "Lib/site-packages".to_owned()
    } else {
        format!("lib/python3.{}/site-packages", python.minor)
    });
    let Some(packages) = inputs.directory(&packages) else {
        // CPython of the target does not read it either.
        inputs.notes.push(BuildNote::NoPackages {
            environment: environment.to_owned(),
            python: python.minor,
        });
        return Vec::new();
    };
    let mut files = Vec::new();
    for name in inputs.names(&packages) {
        if name
            .to_str()
            .is_some_and(|name| name.ends_with(".pth") && !name.starts_with('.'))
        {
            files.push(packages.join(name));
        }
    }
    files.sort_unstable();
    let mut directories = vec![packages.clone()];
    for file in files {
        // A link that names nothing is no file.
        let Some(content) = inputs.read(&file) else {
            continue;
        };
        let Ok(lines) = String::from_utf8(content) else {
            inputs.refusals.push(BuildRefusal::PathEntry(file));
            continue;
        };
        for line in lines.trim_start_matches('\u{feff}').lines().map(str::trim) {
            let code = line.starts_with("import ") || line.starts_with("import\t");
            if line.is_empty() || line.starts_with('#') || code {
                continue;
            }
            // CPython leaves a name of nothing out of `sys.path`.
            match inputs.look(&packages.join(line)) {
                Some(Place {
                    physical,
                    kind: Kind::Directory,
                }) => directories.push(physical),
                Some(Place { physical, .. }) => {
                    inputs.refusals.push(BuildRefusal::PathEntry(physical));
                }
                None => {}
            }
        }
    }
    directories
}

impl Roots {
    /// The search of the library alone. It needs an entry, and each module of
    /// the library is one of its roots all the same.
    pub(super) fn library(sdk: &Sdk) -> Self {
        Self {
            cwd: sdk.stdlib.clone(),
            selector: wire::ProgramEntrySelector {
                kind: wire::ProgramEntrySelectorKind::Module,
                value: "os".to_owned(),
            },
            search: Vec::new(),
            environment: Vec::new(),
            project: None,
            external_packages: Vec::new(),
        }
    }

    pub(super) fn filesystem(
        &self,
        python: &TargetPython,
        c_modules: Option<&CModules>,
        sdk: &Sdk,
    ) -> io::Result<wire::ProgramFilesystemInputs> {
        use wire::ProgramRootKind::{Alias, External, Program, Search, Stdlib, Upstream};
        let toolchain = Path::new(&sdk.stdlib)
            .parent()
            .and_then(Path::parent)
            .ok_or_else(|| io::Error::other("the SDK has no source directory"))?;
        let mut roots = Vec::with_capacity(self.search.len() + 5);
        let mut place = |kind, path: &str| {
            let index = roots.len() as u32;
            roots.push(wire::ProgramRoot {
                kind,
                path: path.to_owned(),
            });
            index
        };
        let mut search: Vec<_> = self
            .search
            .iter()
            .map(|(kind, path)| place(*kind, path))
            .collect();
        search.push(place(Stdlib, &sdk.stdlib));
        search.extend(self.environment.iter().map(|path| {
            // An editable install can name the project itself.
            let owned = self.project.as_ref() == Some(path);
            place(if owned { Program } else { External }, path)
        }));
        let toolchain = text(toolchain)?;
        let placed = |path: &str| {
            let held = self.search.iter().map(|(_, held)| held);
            held.chain(&self.environment).any(|held| held == path)
        };
        if let Some(project) = &self.project
            && !placed(project)
        {
            place(Program, project);
        }
        // A project can be the compiler's own source tree.
        if !placed(&toolchain) && self.project.as_ref() != Some(&toolchain) {
            place(Search, &toolchain);
        }
        let alias = place(Alias, &sdk.stdlib);
        let upstream = python.upstream.as_ref().map(|lib| wire::UpstreamStdlib {
            release: python.version(),
            root: place(Upstream, lib),
        });
        Ok(wire::ProgramFilesystemInputs {
            cwd: self.cwd.clone(),
            selectors: vec![self.selector.clone()],
            roots,
            search,
            sdk_search: Some(python.search.clone()),
            aliases: vec![wire::ProgramSourceAlias {
                package: sdk.alias.clone(),
                root: alias,
            }],
            external_packages: self.external_packages.clone(),
            stdlib_members: sdk.members.clone(),
            upstream_stdlib: upstream,
            explicit_roots: Vec::new(),
            core_roots: Vec::new(),
            spawn_root: None,
            providers: c_modules
                .into_iter()
                .flat_map(CModules::providers)
                .collect(),
            canonical_imports: true,
            // The compiler's parser is the authority. No one else diagnoses.
            diagnostic_authority: vec![0; 32],
            machinery_roots: Vec::new(),
            machinery_implementation: Vec::new(),
            native_source_packages: Vec::new(),
            native_support: Vec::new(),
            assessments: Vec::new(),
        })
    }
}

/// The request between the stages names each path as text.
pub(super) fn text(path: &Path) -> io::Result<String> {
    PathBuf::from(path)
        .into_os_string()
        .into_string()
        .map_err(|_| io::Error::other(format!("a path is not UTF-8: {}", path.display())))
}
