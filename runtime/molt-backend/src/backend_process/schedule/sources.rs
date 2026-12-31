//! Which directories a program can import from, and in which order.
//!
//! The program's own directory is first, then its project, then the SDK, then
//! the packages of the project's environment, as in CPython. The image route places the pinned Lib and the startup modules itself, and it
//! finds the runtime's own modules, so none of them is an input here.

use std::io;
use std::path::{Path, PathBuf};

use super::{BuildRefusal, BuildRequest, Entry, Sdk, Source, TargetPython, wire};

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

/// Collect each cause that stops this request. No roots means that the entry
/// itself gave one of them.
pub(super) fn roots(
    request: &BuildRequest,
    python: &TargetPython,
    refusals: &mut Vec<BuildRefusal>,
) -> io::Result<Option<Roots>> {
    use wire::ProgramRootKind::{External, Program};
    if let Some(project) = &request.project_root {
        let project = request.cwd.join(project);
        let mut unwired = |names: &[&str], source| {
            if names.iter().any(|name| project.join(name).exists()) {
                refusals.push(BuildRefusal::Unwired(source));
            }
        };
        unwired(&["pyproject.toml", "molt.toml"], Source::ProjectConfig);
    }
    // CPython's `sys.path[0]`, and the entry as the search reads it.
    let (directory, kind, value) = match &request.entry {
        // The directory of the file that a link names.
        Entry::Script(script) => {
            let script = request.cwd.join(script);
            let Some(physical) = existing(&script, refusals)? else {
                return Ok(None);
            };
            let directory = physical
                .parent()
                .ok_or_else(|| io::Error::other("the script has no directory"))?;
            (
                directory.to_owned(),
                wire::ProgramEntrySelectorKind::File,
                text(&script)?,
            )
        }
        Entry::Module(name) => (
            request.cwd.canonicalize()?,
            wire::ProgramEntrySelectorKind::Module,
            name.clone(),
        ),
    };
    let mut search = vec![(Program, text(&directory)?)];
    let mut place = |kind, directory: &Path| -> io::Result<()> {
        let directory = text(directory)?;
        match search.iter_mut().find(|(_, path)| *path == directory) {
            // The program's own source is never third-party code.
            Some((held, _)) if kind == Program => *held = Program,
            Some(_) => {}
            None => search.push((kind, directory)),
        }
        Ok(())
    };
    let external = |directories: &[PathBuf], refusals: &mut Vec<_>| {
        let mut found = Vec::with_capacity(directories.len());
        for directory in directories {
            found.extend(existing(&request.cwd.join(directory), refusals)?);
        }
        io::Result::Ok(found)
    };
    for directory in external(&request.module_roots, refusals)? {
        place(External, &directory)?;
    }
    let project = match &request.project_root {
        Some(project) => existing(&request.cwd.join(project), refusals)?,
        None => None,
    };
    if let Some(project) = &project {
        for name in ["src", "vendor/packages", "vendor/local"] {
            let directory = project.join(name);
            if directory.is_dir() {
                place(Program, &directory.canonicalize()?)?;
            }
        }
    }
    for directory in external(&request.lib_paths, refusals)? {
        place(External, &directory)?;
    }
    let mut environment = Vec::new();
    for name in [".venv", ".molt-venv"] {
        let Some(project) = &project else { break };
        for directory in site_directories(&project.join(name), python, refusals)? {
            let directory = text(&directory)?;
            if !environment.contains(&directory)
                && !search.iter().any(|(_, path)| *path == directory)
            {
                environment.push(directory);
            }
        }
    }
    let project = project.as_deref().map(text).transpose()?;
    for (kind, path) in &mut search {
        if project.as_ref() == Some(path) {
            *kind = Program;
        }
    }
    let mut external_packages = request.external_packages.clone();
    external_packages.sort_unstable();
    external_packages.dedup();
    Ok(Some(Roots {
        cwd: text(&request.cwd.canonicalize()?)?,
        selector: wire::ProgramEntrySelector { kind, value },
        search,
        environment,
        project,
        external_packages,
    }))
}

/// What a virtual environment adds to `sys.path`, in order: its packages for
/// the target's Python, then the directories that its `.pth` files name.
///
/// A program starts without `site`, so no line of a `.pth` file runs. A line
/// that names a directory is no code: it says where a package is.
fn site_directories(
    environment: &Path,
    python: &TargetPython,
    refusals: &mut Vec<BuildRefusal>,
) -> io::Result<Vec<PathBuf>> {
    let settings = match std::fs::read_to_string(environment.join("pyvenv.cfg")) {
        Ok(settings) => settings,
        // Without this file CPython sees no environment.
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let system = settings
        .lines()
        .filter_map(|line| line.split_once('='))
        .filter(|(key, _)| {
            key.trim()
                .eq_ignore_ascii_case("include-system-site-packages")
        })
        .last();
    if system.is_none_or(|(_, value)| value.trim().eq_ignore_ascii_case("true")) {
        refusals.push(BuildRefusal::Unwired(Source::SystemSitePackages));
    }
    let packages = environment.join(if python.sys_platform == "win32" {
        "Lib/site-packages".to_owned()
    } else {
        format!("lib/python3.{}/site-packages", python.minor)
    });
    if !packages.is_dir() {
        // CPython of the target does not read it either.
        eprintln!(
            "{} has no packages for Python 3.{}",
            environment.display(),
            python.minor
        );
        return Ok(Vec::new());
    }
    let packages = packages.canonicalize()?;
    let mut files = Vec::new();
    for entry in std::fs::read_dir(&packages)? {
        let name = entry?.file_name();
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
        let Ok(lines) = String::from_utf8(std::fs::read(&file)?) else {
            refusals.push(BuildRefusal::PathEntry(file));
            continue;
        };
        for line in lines.trim_start_matches('\u{feff}').lines().map(str::trim) {
            let code = line.starts_with("import ") || line.starts_with("import\t");
            if line.is_empty() || line.starts_with('#') || code {
                continue;
            }
            match packages.join(line).canonicalize() {
                Ok(path) if path.is_dir() => directories.push(path),
                Ok(path) => refusals.push(BuildRefusal::PathEntry(path)),
                // CPython leaves a name of nothing out of `sys.path`.
                Err(_) => {}
            }
        }
    }
    Ok(directories)
}

/// The physical path of an input that the request names, or its refusal.
fn existing(path: &Path, refusals: &mut Vec<BuildRefusal>) -> io::Result<Option<PathBuf>> {
    match path.canonicalize() {
        Ok(path) => Ok(Some(path)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            refusals.push(BuildRefusal::MissingRoot(path.to_owned()));
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

impl Roots {
    pub(super) fn filesystem(&self, sdk: &Sdk) -> io::Result<wire::ProgramFilesystemInputs> {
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
        let upstream = place(Upstream, &sdk.upstream);
        Ok(wire::ProgramFilesystemInputs {
            cwd: self.cwd.clone(),
            selectors: vec![self.selector.clone()],
            roots,
            search,
            sdk_search: Some(sdk.search.clone()),
            aliases: vec![wire::ProgramSourceAlias {
                package: sdk.alias.clone(),
                root: alias,
            }],
            external_packages: self.external_packages.clone(),
            stdlib_members: sdk.members.clone(),
            upstream_stdlib: Some(wire::UpstreamStdlib {
                release: sdk.upstream_release.clone(),
                root: upstream,
            }),
            explicit_roots: Vec::new(),
            core_roots: Vec::new(),
            spawn_root: None,
            providers: Vec::new(),
            // No claim: any intrinsic can be present.
            normal_none_intrinsics: vec![0; 4],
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
