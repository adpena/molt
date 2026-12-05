//! Runtime filesystem providers from Astral's retained module resolver.
//!
//! Molt selects the target and ordered roots. Astral resolves Python source,
//! package initializers and the ordered portions of namespace packages.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::path::{Path, PathBuf};

use ruff_db::files::{File, Files};
use ruff_db::system::{OsSystem, System, SystemPathBuf};
use ruff_db::vendored::VendoredFileSystem;
use ruff_python_ast::PythonVersion;
use ty_module_resolver::{
    FallibleStrategy, ModuleName, ModuleResolveMode, ResolverEnvironment, SearchPathSettings,
    SearchPathSettingsError, SearchPaths, resolve_real_module_confident,
};

use crate::TargetMinor;

#[salsa::db]
#[derive(Clone)]
struct ResolverDb {
    storage: salsa::Storage<Self>,
    files: Files,
    system: OsSystem,
}

#[salsa::db]
impl salsa::Database for ResolverDb {}

#[salsa::db]
impl ruff_db::Db for ResolverDb {
    fn files(&self) -> &Files {
        &self.files
    }

    fn system(&self) -> &dyn System {
        &self.system
    }

    fn vendored(&self) -> &VendoredFileSystem {
        ty_vendored::file_system()
    }
}

#[salsa::db]
impl ty_module_resolver::Db for ResolverDb {}

#[derive(Debug, Eq, PartialEq)]
pub enum FilesystemProvider {
    Source { file: PathBuf, is_package: bool },
    Namespace(Vec<PathBuf>),
    Absent,
}

#[derive(Debug)]
pub enum LookupError {
    InvalidName,
    InvalidPackageRule(String),
    NonUtf8Path(PathBuf),
    UnavailableRuntimeLocation,
    SearchPaths(SearchPathSettingsError),
}

impl fmt::Display for LookupError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName => out.write_str("invalid qualified Python module name"),
            Self::InvalidPackageRule(name) => write!(out, "invalid lookup package root {name:?}"),
            Self::NonUtf8Path(path) => write!(out, "non-UTF-8 resolver path {}", path.display()),
            Self::UnavailableRuntimeLocation => {
                out.write_str("resolved provider has no runtime filesystem location")
            }
            Self::SearchPaths(error) => error.fmt(out),
        }
    }
}

/// Authorized ordered roots for one build. An override applies to the entire
/// top-level package, including its missing children. This prevents a package
/// admitted from the SDK from selecting a child in a different source tree.
#[derive(Clone, Debug)]
pub struct SearchPlan {
    default: Vec<PathBuf>,
    packages: BTreeMap<String, Vec<PathBuf>>,
}

impl SearchPlan {
    pub fn new(default: Vec<PathBuf>) -> Self {
        Self {
            default,
            packages: BTreeMap::new(),
        }
    }

    pub fn default_roots(&self) -> &[PathBuf] {
        &self.default
    }

    pub fn package_roots(&self) -> impl Iterator<Item = (&str, &[PathBuf])> {
        self.packages
            .iter()
            .map(|(name, roots)| (name.as_str(), roots.as_slice()))
    }

    pub fn restrict_package(
        &mut self,
        name: String,
        roots: Vec<PathBuf>,
    ) -> Result<(), LookupError> {
        if name.contains('.')
            || ModuleName::new(&name).is_none()
            || self.packages.contains_key(&name)
        {
            return Err(LookupError::InvalidPackageRule(name));
        }
        self.packages.insert(name, roots);
        Ok(())
    }
}

pub struct FilesystemResolver {
    db: ResolverDb,
    target: PythonVersion,
    contexts: HashMap<Vec<PathBuf>, SearchPaths>,
}

impl FilesystemResolver {
    pub fn new(cwd: &Path, target: TargetMinor) -> Result<Self, LookupError> {
        let cwd = system_path(cwd)?;
        Ok(Self {
            db: ResolverDb {
                storage: salsa::Storage::default(),
                files: Files::default(),
                system: OsSystem::new(&cwd),
            },
            target: PythonVersion {
                major: 3,
                minor: target.minor(),
            },
            contexts: HashMap::new(),
        })
    }

    /// Advance only the inputs whose observed filesystem state changed.
    pub fn synchronize(&mut self, changed: &[PathBuf]) -> Result<(), LookupError> {
        let changed = changed
            .iter()
            .map(|path| system_path(path))
            .collect::<Result<Vec<_>, _>>()?;
        for path in &changed {
            File::sync_path(&mut self.db, path);
        }
        Ok(())
    }

    pub fn cwd(&self) -> &Path {
        self.db.system.current_directory().as_std_path()
    }

    pub fn target(&self) -> TargetMinor {
        TargetMinor::from_minor(self.target.minor).expect("admitted resolver target")
    }

    fn register_search_paths(&mut self, roots: &[PathBuf]) -> Result<(), LookupError> {
        if !self.contexts.contains_key(roots) {
            let search_roots = roots
                .iter()
                .map(|path| system_path(path))
                .collect::<Result<Vec<_>, _>>()?;
            let paths = SearchPathSettings::new(search_roots)
                .to_search_paths(
                    &self.db.system,
                    ty_vendored::file_system(),
                    &FallibleStrategy,
                )
                .map_err(LookupError::SearchPaths)?;
            paths.try_register_static_roots(&self.db);
            self.contexts.insert(roots.to_vec(), paths);
        }
        Ok(())
    }

    fn registered_search(&self, roots: &[PathBuf]) -> FilesystemSearch<'_> {
        FilesystemSearch {
            db: &self.db,
            environment: ResolverEnvironment::new(&self.db, self.target, &self.contexts[roots]),
        }
    }

    /// All scopes borrow the same database revision so lookups cannot cross
    /// synchronization. The same ordered roots share one Astral context.
    pub fn search_plan<'db>(
        &'db mut self,
        plan: &'db SearchPlan,
    ) -> Result<PlannedSearch<'db>, LookupError> {
        self.register_search_paths(plan.default_roots())?;
        for (_, roots) in plan.package_roots() {
            self.register_search_paths(roots)?;
        }
        Ok(PlannedSearch {
            default: self.registered_search(plan.default_roots()),
            packages: plan
                .package_roots()
                .map(|(name, roots)| (name, self.registered_search(roots)))
                .collect(),
        })
    }

    #[cfg(test)]
    fn search(&mut self, roots: &[PathBuf]) -> Result<FilesystemSearch<'_>, LookupError> {
        self.register_search_paths(roots)?;
        Ok(self.registered_search(roots))
    }
}

pub struct PlannedSearch<'db> {
    default: FilesystemSearch<'db>,
    packages: BTreeMap<&'db str, FilesystemSearch<'db>>,
}

impl PlannedSearch<'_> {
    pub fn resolve(&self, name: &str) -> Result<FilesystemProvider, LookupError> {
        let root = name.split_once('.').map_or(name, |(root, _)| root);
        self.packages
            .get(root)
            .unwrap_or(&self.default)
            .resolve(name)
    }
}

struct FilesystemSearch<'db> {
    db: &'db ResolverDb,
    environment: ResolverEnvironment<'db>,
}

impl FilesystemSearch<'_> {
    fn resolve(&self, name: &str) -> Result<FilesystemProvider, LookupError> {
        let name = ModuleName::new(name).ok_or(LookupError::InvalidName)?;
        let Some(module) = resolve_real_module_confident(self.db, self.environment, &name) else {
            return Ok(FilesystemProvider::Absent);
        };
        if let Some(file) = module.file(self.db) {
            let path = file
                .path(self.db)
                .as_system_path()
                .ok_or(LookupError::UnavailableRuntimeLocation)?;
            return Ok(FilesystemProvider::Source {
                file: path.as_std_path().to_path_buf(),
                is_package: module.kind(self.db).is_package(),
            });
        }
        let directories = module
            .package_directories(self.db, ModuleResolveMode::Runtime)
            .ok_or(LookupError::UnavailableRuntimeLocation)?;
        Ok(FilesystemProvider::Namespace(
            directories
                .into_iter()
                .map(|path| path.into_std_path_buf())
                .collect(),
        ))
    }
}

fn system_path(path: &Path) -> Result<SystemPathBuf, LookupError> {
    SystemPathBuf::from_path_buf(path.to_path_buf()).map_err(LookupError::NonUtf8Path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_retained_lookup_observes_shadowing_and_withdrawal() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let project = cwd.join("project");
        let dependency = cwd.join("dependency");
        let source = dependency.join("sample.py");
        let shadow = project.join("sample.py");
        let roots = [project.clone(), dependency.clone()];
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&dependency).unwrap();
        fs::write(&source, "value = 1\n").unwrap();

        let target = TargetMinor::from_minor(15).unwrap();
        let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
        let from = |path: &Path| FilesystemProvider::Source {
            file: path.to_path_buf(),
            is_package: false,
        };
        assert_eq!(
            resolver.search(&roots).unwrap().resolve("sample").unwrap(),
            from(&source)
        );

        fs::write(&shadow, "value = 2\n").unwrap();
        resolver.synchronize(std::slice::from_ref(&shadow)).unwrap();
        assert_eq!(
            resolver.search(&roots).unwrap().resolve("sample").unwrap(),
            from(&shadow)
        );

        fs::remove_file(&shadow).unwrap();
        resolver.synchronize(std::slice::from_ref(&shadow)).unwrap();
        assert_eq!(
            resolver.search(&roots).unwrap().resolve("sample").unwrap(),
            from(&source)
        );

        fs::remove_file(&source).unwrap();
        resolver.synchronize(&[source]).unwrap();
        assert_eq!(
            resolver.search(&roots).unwrap().resolve("sample").unwrap(),
            FilesystemProvider::Absent
        );
    }

    #[test]
    fn namespace_portions_use_runtime_precedence_and_ignore_stub_files() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let first = cwd.join("first");
        let second = cwd.join("second");
        let roots = [first.clone(), second.clone()];
        let first_part = first.join("widgets");
        let second_part = second.join("widgets");
        fs::create_dir_all(&first_part).unwrap();
        fs::create_dir_all(&second_part).unwrap();
        fs::write(first_part.join("controls.pyi"), "x: int\n").unwrap();
        let implementation = second_part.join("controls.py");
        fs::write(&implementation, "x = 2\n").unwrap();

        let mut resolver =
            FilesystemResolver::new(&cwd, TargetMinor::from_minor(15).unwrap()).unwrap();
        let search = resolver.search(&roots).unwrap();
        assert_eq!(
            search.resolve("widgets").unwrap(),
            FilesystemProvider::Namespace(vec![first_part, second_part,]),
        );
        assert_eq!(
            search.resolve("widgets.controls").unwrap(),
            FilesystemProvider::Source {
                file: implementation,
                is_package: false
            },
        );
    }
}
