//! Which directories a program can import from, and in which order.
//!
//! The program's own directory is first, then its project, then the SDK, then
//! the packages of the project's environment, as in CPython. The image route
//! places the pinned Lib and the startup modules itself, and it finds the
//! runtime's own modules, so none of them is an input here.

use std::io;
use std::path::{Path, PathBuf};

use molt_build_record::writer::Reads;

use super::config::Settings;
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
    settings: &Settings<'_>,
    python: &TargetPython,
    reads: &mut Reads,
    refusals: &mut Vec<BuildRefusal>,
) -> io::Result<Option<Roots>> {
    use wire::ProgramRootKind::{External, Program};
    let cwd = reads.look(&request.cwd)?.ok_or(io::ErrorKind::NotFound)?;
    let Some(entry) = &settings.entry else {
        return Ok(None);
    };
    // CPython's `sys.path[0]`, and the entry as the search reads it.
    let (directory, kind, value) = match entry {
        // The directory of the file that a link names.
        Entry::Script(script) => {
            let script = request.cwd.join(script);
            let Some(physical) = existing(&script, reads, refusals)? else {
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
            cwd.clone(),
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
    let external = |directories: &[PathBuf], reads: &mut Reads, refusals: &mut Vec<_>| {
        let mut found = Vec::with_capacity(directories.len());
        for directory in directories {
            found.extend(existing(&request.cwd.join(directory), reads, refusals)?);
        }
        io::Result::Ok(found)
    };
    for directory in external(&request.module_roots, reads, refusals)? {
        place(External, &directory)?;
    }
    let project = match &request.project_root {
        Some(project) => existing(&request.cwd.join(project), reads, refusals)?,
        None => None,
    };
    if let Some(project) = &project {
        for name in ["src", "vendor/packages", "vendor/local"] {
            let directory = reads.look(&project.join(name))?;
            if let Some(directory) = directory.filter(|path| path.is_dir()) {
                place(Program, &directory)?;
            }
        }
    }
    for directory in external(&settings.lib_paths, reads, refusals)? {
        place(External, &directory)?;
    }
    let mut environment = Vec::new();
    for name in [".venv", ".molt-venv"] {
        let Some(project) = &project else { break };
        for directory in site_directories(&project.join(name), python, reads, refusals)? {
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
        cwd: text(&cwd)?,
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
    reads: &mut Reads,
    refusals: &mut Vec<BuildRefusal>,
) -> io::Result<Vec<PathBuf>> {
    let Some(settings) = reads.read(&environment.join("pyvenv.cfg"))? else {
        // Without this file CPython sees no environment.
        return Ok(Vec::new());
    };
    let settings = String::from_utf8(settings).map_err(io::Error::other)?;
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
    let Some(packages) = reads.look(&packages)?.filter(|path| path.is_dir()) else {
        // CPython of the target does not read it either.
        eprintln!(
            "{} has no packages for Python 3.{}",
            environment.display(),
            python.minor
        );
        return Ok(Vec::new());
    };
    let mut files = Vec::new();
    for name in reads.names(&packages)? {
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
        let Some(content) = reads.read(&file)? else {
            continue;
        };
        let Ok(lines) = String::from_utf8(content) else {
            refusals.push(BuildRefusal::PathEntry(file));
            continue;
        };
        for line in lines.trim_start_matches('\u{feff}').lines().map(str::trim) {
            let code = line.starts_with("import ") || line.starts_with("import\t");
            if line.is_empty() || line.starts_with('#') || code {
                continue;
            }
            match reads.look(&packages.join(line)) {
                Ok(Some(path)) if path.is_dir() => directories.push(path),
                Ok(Some(path)) => refusals.push(BuildRefusal::PathEntry(path)),
                // CPython leaves a name of nothing out of `sys.path`.
                Ok(None) | Err(_) => {}
            }
        }
    }
    Ok(directories)
}

/// The physical path of an input that the request names, or its refusal.
fn existing(
    path: &Path,
    reads: &mut Reads,
    refusals: &mut Vec<BuildRefusal>,
) -> io::Result<Option<PathBuf>> {
    let found = reads.look(path)?;
    if found.is_none() {
        refusals.push(BuildRefusal::MissingRoot(path.to_owned()));
    }
    Ok(found)
}

impl Roots {
    pub(super) fn filesystem(
        &self,
        python: &TargetPython,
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
