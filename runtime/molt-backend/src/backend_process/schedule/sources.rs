//! Which directories a program can import from, and in which order.
//!
//! The program's own directory is first, then its project, then the SDK. The
//! image route places the pinned Lib and the startup modules itself, and it
//! finds the runtime's own modules, so none of them is an input here.

use std::io;
use std::path::{Path, PathBuf};

use super::{BuildRefusal, BuildRequest, Entry, Sdk, Source, wire};

/// The directories in the user's part of the search, and the entry.
pub(super) struct Roots {
    cwd: String,
    selector: wire::ProgramEntrySelector,
    program: Vec<String>,
}

/// Collect each cause that stops this request. No roots means that the entry
/// itself gave one of them.
pub(super) fn roots(
    request: &BuildRequest,
    refusals: &mut Vec<BuildRefusal>,
) -> io::Result<Option<Roots>> {
    let mut unwired = |given: bool, source| {
        if given {
            refusals.push(BuildRefusal::Unwired(source));
        }
    };
    unwired(!request.module_roots.is_empty(), Source::ModuleRoots);
    unwired(!request.lib_paths.is_empty(), Source::LibPaths);
    unwired(
        !request.external_packages.is_empty(),
        Source::ExternalPackages,
    );
    if let Some(project) = &request.project_root {
        let holds = |names: &[&str]| names.iter().any(|name| project.join(name).exists());
        unwired(
            holds(&["pyproject.toml", "molt.toml"]),
            Source::ProjectConfig,
        );
        unwired(holds(&[".venv", ".molt-venv"]), Source::ProjectEnvironment);
        unwired(
            holds(&["vendor/packages", "vendor/local"]),
            Source::VendorRoots,
        );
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
    let mut program = vec![text(&directory)?];
    if let Some(project) = &request.project_root {
        let Some(project) = existing(project, refusals)? else {
            return Ok(None);
        };
        let source = project.join("src");
        if source != directory && source.is_dir() {
            program.push(text(&source)?);
        }
    }
    Ok(Some(Roots {
        cwd: text(&request.cwd.canonicalize()?)?,
        selector: wire::ProgramEntrySelector { kind, value },
        program,
    }))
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
        use wire::ProgramRootKind::{Alias, Program, Search, Stdlib, Upstream};
        let toolchain = Path::new(&sdk.stdlib)
            .parent()
            .and_then(Path::parent)
            .ok_or_else(|| io::Error::other("the SDK has no source directory"))?;
        let mut roots = Vec::with_capacity(self.program.len() + 4);
        let mut place = |kind, path: &str| {
            let index = roots.len() as u32;
            roots.push(wire::ProgramRoot {
                kind,
                path: path.to_owned(),
            });
            index
        };
        let mut search: Vec<_> = self
            .program
            .iter()
            .map(|path| place(Program, path))
            .collect();
        search.push(place(Stdlib, &sdk.stdlib));
        let toolchain = text(toolchain)?;
        // A project can be the compiler's own source tree.
        if !self.program.contains(&toolchain) {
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
            external_packages: Vec::new(),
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
