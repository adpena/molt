//! Runtime filesystem providers from Astral's retained module resolver.
//!
//! ty validates search roots and names. Both import syntax and dynamic
//! strings walk the same Ruff directory inputs in runtime precedence order.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fmt;
use std::path::{Path, PathBuf};

use molt_source_capture::host::{self, Host, HostFault, Kind};
use ruff_db::files::{
    File, FileError, Files, directory_listing, system_path_to_directory, system_path_to_file,
};
use ruff_db::system::{FileType, System, SystemPath, SystemPathBuf};
use ruff_db::vendored::VendoredFileSystem;
pub use ty_module_resolver::ModuleName;
use ty_module_resolver::{FallibleStrategy, SearchPathSettings, SearchPathSettingsError};

use crate::TargetMinor;

mod frozen_sources_generated;
mod molt_system;

use molt_system::{MoltSystem, Store};

#[salsa::db]
#[derive(Clone)]
struct ResolverDb {
    storage: salsa::Storage<Self>,
    files: Files,
    system: MoltSystem,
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

impl ResolverDb {
    fn new(system: MoltSystem) -> Self {
        Self {
            storage: salsa::Storage::default(),
            files: Files::default(),
            system,
        }
    }

    /// Ruff's answer for `path` is one of the host, and no fault.
    fn answered(&self, path: &SystemPath, owner: RootOwner) -> Result<(), LookupError> {
        match self.system.fault(path) {
            Some(fault) => Err(LookupError::Unread { owner, fault }),
            None => Ok(()),
        }
    }

    fn path_kind(
        &self,
        path: &SystemPath,
        owner: RootOwner,
    ) -> Result<ProviderPathKind, LookupError> {
        let found = system_path_to_file(self, path);
        self.answered(path, owner)?;
        Ok(match found {
            Ok(_) => ProviderPathKind::File,
            Err(FileError::IsADirectory) => ProviderPathKind::Directory,
            Err(FileError::NotFound) => ProviderPathKind::Absent,
        })
    }
}

/// Who supplies the files below a search root. The plan says it once for each
/// root, and each answer of the search has the owner of the root that gave it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RootOwner {
    /// The selected release or Molt.
    Toolchain,
    Program,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SearchRoot {
    pub path: PathBuf,
    pub owner: RootOwner,
}

impl SearchRoot {
    pub fn toolchain(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            owner: RootOwner::Toolchain,
        }
    }

    pub fn program(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            owner: RootOwner::Program,
        }
    }

    fn join(&self, name: &str) -> Self {
        Self {
            path: self.path.join(name),
            owner: self.owner,
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum FilesystemProvider {
    Source {
        file: PathBuf,
        is_package: bool,
        owner: RootOwner,
    },
    Namespace(Vec<SearchRoot>),
    /// A compiled module that the target's Python loads.
    Extension(PathBuf),
    Absent,
}

#[derive(Debug, Eq, PartialEq)]
pub struct ModuleEntry {
    pub name: ModuleName,
    pub file: PathBuf,
    pub is_package: bool,
    pub owner: RootOwner,
    pub package_root: Option<PathBuf>,
}

/// A file request has an execution name, even if its filename is not an
/// importable Python identifier.
#[derive(Debug, Eq, PartialEq)]
pub struct FileEntry {
    pub name: String,
    pub file: PathBuf,
    pub is_package: bool,
    pub package_root: Option<PathBuf>,
}

#[derive(Debug)]
pub enum LookupError {
    InvalidPackageRule(String),
    InvalidPackageAlias(String),
    FrozenConflict(String),
    MissingFrozenSource {
        name: String,
        path: PathBuf,
    },
    NonUtf8Path(PathBuf),
    /// The entry file is not there, or the host does not let it be read.
    EntryFile(HostFault),
    /// A search root that is no directory.
    NoDirectory(SearchRoot),
    /// The host does not say what a path of this owner is. CPython goes on
    /// without it at run time, but a build cannot know the program.
    Unread {
        owner: RootOwner,
        fault: HostFault,
    },
    SearchPaths(SearchPathSettingsError),
}

impl fmt::Display for LookupError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPackageRule(name) => write!(out, "invalid lookup package root {name:?}"),
            Self::InvalidPackageAlias(name) => write!(out, "invalid lookup package alias {name:?}"),
            Self::FrozenConflict(name) => write!(out, "conflicting frozen source for {name}"),
            Self::MissingFrozenSource { name, path } => write!(
                out,
                "missing frozen source for {name} at {}",
                path.display()
            ),
            Self::NonUtf8Path(path) => write!(out, "non-UTF-8 resolver path {}", path.display()),
            Self::EntryFile(fault) => write!(out, "cannot select entry file {fault}"),
            Self::NoDirectory(root) => {
                write!(out, "{} does not point to a directory", root.path.display())
            }
            Self::Unread { fault, .. } => {
                write!(out, "the host does not let the build read {fault}")
            }
            Self::SearchPaths(error) => error.fmt(out),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct RootOrder(usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SearchExtent {
    Module,
    Subtree,
}

/// Authorized ordered roots for one build. The most specific package scope
/// applies to a name and its descendants, including missing children. An
/// absent provider cannot escape its scope by falling back to a broader rule.
#[derive(Clone, Debug)]
pub struct SearchPlan {
    default: Vec<SearchRoot>,
    packages: BTreeMap<(ModuleName, SearchExtent), RootOrder>,
    orders: Vec<Vec<SearchRoot>>,
    aliases: Vec<(ModuleName, SearchRoot)>,
    frozen: &'static [(&'static str, &'static str)],
    withheld: BTreeSet<ModuleName>,
    entry_excluded_root: Option<PathBuf>,
    extension_suffixes: Vec<String>,
}

impl SearchPlan {
    pub fn new(default: Vec<SearchRoot>) -> Self {
        Self {
            default,
            packages: BTreeMap::new(),
            orders: Vec::new(),
            aliases: Vec::new(),
            frozen: &[],
            withheld: BTreeSet::new(),
            entry_excluded_root: None,
            extension_suffixes: Vec::new(),
        }
    }

    /// A plan in which the toolchain has no root yet.
    pub fn of_program(default: impl IntoIterator<Item = PathBuf>) -> Self {
        Self::new(default.into_iter().map(SearchRoot::program).collect())
    }

    /// The suffixes of the target's `importlib.machinery.EXTENSION_SUFFIXES`.
    /// Without them the search finds sources only.
    pub fn find_extensions(&mut self, suffixes: Vec<String>) {
        self.extension_suffixes = suffixes;
    }

    /// Names that resolve to nothing, with their descendants, whatever alias
    /// or package rule would otherwise supply them.
    pub fn withhold_packages(&mut self, names: impl IntoIterator<Item = ModuleName>) {
        self.withheld.extend(names);
    }

    pub fn withheld_packages(&self) -> impl Iterator<Item = &ModuleName> {
        self.withheld.iter()
    }

    /// Scope a directory before deriving per-package orders. Its files
    /// remain addressable by the explicit scopes that own them.
    pub fn remove_default_root(&mut self, directory: &Path) {
        self.default.retain(|root| root.path != directory);
    }

    pub fn default_roots(&self) -> &[SearchRoot] {
        &self.default
    }

    pub fn package_roots(&self) -> impl Iterator<Item = (&str, SearchExtent, &[SearchRoot])> {
        self.packages.iter().map(|((name, extent), order)| {
            (name.as_str(), *extent, self.orders[order.0].as_slice())
        })
    }

    pub fn package_aliases(&self) -> impl DoubleEndedIterator<Item = (&ModuleName, &SearchRoot)> {
        self.aliases.iter().map(|(name, root)| (name, root))
    }

    /// The CPython regression fixture's lookup root participates in imports
    /// but cannot rename a file entry below another admitted root.
    pub fn exclude_file_entry_root(&mut self, root: PathBuf) {
        self.entry_excluded_root = Some(root);
    }

    /// Resolve the selected file and assign its name from the admitted
    /// physical roots. Root order breaks ties at equal specificity.
    pub fn file_entry(
        &self,
        cwd: &Path,
        selector: &Path,
        stdlib_root: Option<&Path>,
        lookups: Option<&ProviderLookups>,
    ) -> Result<FileEntry, LookupError> {
        let path = cwd.join(selector);
        let file = (host::physical(&path).required(&path)).map_err(LookupError::EntryFile)?;
        let filename = utf8_component(&file, file.file_name())?;
        let parent = utf8_component(&file, file.parent().and_then(Path::file_name))?;
        let is_package = filename == "__init__.py";
        let relative_name = |relative: &Path| -> Result<Option<String>, LookupError> {
            let relative = relative
                .to_str()
                .ok_or_else(|| LookupError::NonUtf8Path(file.clone()))?;
            if relative.is_empty() {
                return Ok(None);
            }
            let mut parts: Vec<_> = relative.split(std::path::MAIN_SEPARATOR).collect();
            let last = parts.pop().expect("nonempty relative file name");
            if !is_package {
                let stem = last.strip_suffix(".py").unwrap_or(last);
                if !stem.is_empty() {
                    parts.push(stem);
                }
            }
            Ok(Some(if parts.is_empty() {
                parent.to_owned()
            } else {
                parts.join(".")
            }))
        };
        let name = if let Some(relative) = stdlib_root.and_then(|root| file.strip_prefix(root).ok())
            && let Some(name) = relative_name(relative)?
        {
            name
        } else if let Some((prefix, relative)) = self
            .aliases
            .iter()
            .rev()
            .filter_map(|(prefix, root)| {
                Some((
                    root.path.components().count(),
                    prefix,
                    file.strip_prefix(&root.path).ok()?,
                ))
            })
            .max_by_key(|&(depth, _, _)| depth)
            .map(|(_, prefix, relative)| (prefix.as_str(), relative))
        {
            if relative == Path::new("__init__.py") {
                prefix.to_owned()
            } else if let Some(suffix) = relative_name(relative)? {
                format!("{prefix}.{suffix}")
            } else {
                prefix.to_owned()
            }
        } else if let Some(relative) = self
            .default
            .iter()
            .rev()
            .map(|root| &root.path)
            .filter(|root| self.entry_excluded_root.as_ref() != Some(*root))
            .filter_map(|root| Some((root.components().count(), file.strip_prefix(root).ok()?)))
            .max_by_key(|&(depth, _)| depth)
            .map(|(_, relative)| relative)
            && let Some(name) = relative_name(relative)?
        {
            name
        } else if is_package && !parent.is_empty() {
            parent.to_owned()
        } else {
            utf8_component(&file, file.file_stem())?.to_owned()
        };
        let package_root = script_package_root(&file, lookups)?
            .or_else(|| dotted_entry_package_root(&file, &name, is_package));
        Ok(FileEntry {
            name,
            file,
            is_package,
            package_root,
        })
    }

    /// Install bootstrap aliases from the selected CPython release. The
    /// caller owns admission of the Lib root and validation of its bytes.
    /// Return the same mapping for subsequent member checks.
    pub fn install_frozen_sources(
        &mut self,
        target: TargetMinor,
        lib: &Path,
    ) -> Result<&'static [(&'static str, &'static str)], LookupError> {
        let frozen = frozen_sources_generated::frozen_sources(target);
        for &(name, source) in frozen {
            let path = lib.join(source.replace('.', "/"));
            if self
                .package_aliases()
                .any(|(other, root)| other.as_str() == name && root.path != path)
            {
                return Err(LookupError::FrozenConflict(name.into()));
            }
        }
        for &(name, source) in frozen {
            let root = SearchRoot::toolchain(lib.join(source.replace('.', "/")));
            self.alias_package(name, root)?;
        }
        self.frozen = frozen;
        Ok(frozen)
    }

    /// Bind a logical package name to an admitted source location. A forward
    /// lookup uses the first location for a name. A file entry can be named
    /// from any admitted alias that contains it.
    pub fn alias_package(&mut self, name: &str, root: SearchRoot) -> Result<(), LookupError> {
        let alias = ModuleName::new(name)
            .filter(|_| name.is_ascii())
            .ok_or_else(|| LookupError::InvalidPackageAlias(name.into()))?;
        if !self
            .aliases
            .iter()
            .any(|(registered, held)| *registered == alias && *held == root)
        {
            if self.frozen.iter().any(|&(frozen, _)| frozen == name) {
                return Err(LookupError::FrozenConflict(name.into()));
            }
            self.aliases.push((alias, root));
        }
        Ok(())
    }

    /// Admit package names once. All names with the same policy share the
    /// ordered directories and the lazily registered resolver environment.
    pub fn restrict_packages(
        &mut self,
        names: impl IntoIterator<Item = (ModuleName, SearchExtent)>,
        roots: Vec<SearchRoot>,
    ) -> Result<(), LookupError> {
        let order = RootOrder(self.orders.len());
        self.orders.push(roots);
        for (scope, extent) in names {
            match self.packages.entry((scope, extent)) {
                std::collections::btree_map::Entry::Vacant(slot) => {
                    slot.insert(order);
                }
                std::collections::btree_map::Entry::Occupied(slot) => {
                    return Err(LookupError::InvalidPackageRule(
                        slot.key().0.as_str().into(),
                    ));
                }
            }
        }
        Ok(())
    }
}

fn dotted_entry_package_root(file: &Path, name: &str, is_package: bool) -> Option<PathBuf> {
    let package = if is_package {
        name
    } else {
        name.rsplit_once('.')?.0
    };
    let mut directory = file.parent()?;
    let mut parts = package.rsplit('.').peekable();
    while let Some(part) = parts.next() {
        // A package alias owns its actual location when its logical stem
        // differs from the directory name.
        if parts.peek().is_none() || directory.file_name().is_none_or(|name| name != part) {
            break;
        }
        directory = directory.parent()?;
    }
    Some(directory.to_owned())
}

fn script_package_root(
    file: &Path,
    lookups: Option<&ProviderLookups>,
) -> Result<Option<PathBuf>, LookupError> {
    let mut root = None;
    for directory in file.ancestors().skip(1) {
        let initializer = directory.join("__init__.py");
        let kind = ProviderPathKind::from(
            host::kind(&initializer)
                .found()
                .map_err(LookupError::EntryFile)?,
        );
        if let Some(lookups) = lookups {
            lookups.record(&initializer, ProviderCheck::Metadata, kind);
        }
        if kind != ProviderPathKind::File {
            break;
        }
        root = Some(directory.to_owned());
    }
    Ok(root)
}

fn utf8_component<'a>(
    file: &Path,
    value: Option<&'a std::ffi::OsStr>,
) -> Result<&'a str, LookupError> {
    value.map_or(Ok(""), |value| {
        value
            .to_str()
            .ok_or_else(|| LookupError::NonUtf8Path(file.to_path_buf()))
    })
}

/// Path premises observed while validating one graph. Do not attach these
/// to the retained database: another request may use different search roots.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum ProviderPathKind {
    Absent,
    Directory,
    File,
}

impl From<Option<Kind>> for ProviderPathKind {
    /// A pipe, a socket or a device supplies no module, as in CPython's finder.
    fn from(found: Option<Kind>) -> Self {
        match found {
            Some(Kind::File) => Self::File,
            Some(Kind::Directory) => Self::Directory,
            Some(Kind::Other) | None => Self::Absent,
        }
    }
}

/// CPython's FileFinder matches the package or module name exactly, but
/// tests the initializer path with stat, even in an execute-only package.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum ProviderCheck {
    Entry,
    Metadata,
}

#[derive(Default)]
pub struct ProviderLookups(RefCell<BTreeSet<(PathBuf, ProviderCheck, ProviderPathKind)>>);

impl ProviderLookups {
    pub fn into_paths(self) -> impl Iterator<Item = (PathBuf, ProviderCheck, ProviderPathKind)> {
        self.0.into_inner().into_iter()
    }

    fn record(&self, path: &Path, check: ProviderCheck, kind: ProviderPathKind) {
        self.0.borrow_mut().insert((path.to_owned(), check, kind));
    }
}

pub struct FilesystemResolver {
    db: ResolverDb,
    target: TargetMinor,
    contexts: RefCell<BTreeSet<Vec<SearchRoot>>>,
}

impl FilesystemResolver {
    pub fn new(cwd: &Path, target: TargetMinor) -> Result<Self, LookupError> {
        let cwd = system_path(cwd)?;
        Ok(Self {
            db: ResolverDb::new(MoltSystem::new(cwd, Store::Host)),
            target,
            contexts: RefCell::default(),
        })
    }

    /// Advance the resolver before a successor uses its provider answers.
    pub fn synchronize(&mut self, changed: &[PathBuf]) -> Result<(), LookupError> {
        let changed = changed
            .iter()
            .map(|path| {
                system_path(path)
                    .map(|path| SystemPath::absolute(&path, self.db.system.current_directory()))
            })
            .collect::<Result<Vec<_>, _>>()?;
        // A fault ends with the database that has it. Ruff has one status for an
        // absent path and a refused one, so no change of it would show the repair.
        if self.db.system.has_fault() || changed.iter().any(|path| self.may_replace_tree(path)) {
            // A tree replacement need not enumerate cached descendants or
            // change their directory mtimes. Only reset the filesystem database.
            let cwd = self.db.system.current_directory().to_path_buf();
            let store = self.db.system.store().clone();
            self.db = ResolverDb::new(MoltSystem::new(cwd, store));
            self.contexts.take();
        } else {
            for path in &changed {
                File::sync_path(&mut self.db, path);
            }
        }
        Ok(())
    }

    fn may_replace_tree(&self, path: &SystemPath) -> bool {
        let parent = path.as_std_path().parent();
        let is_entry = match host::link_metadata(path.as_std_path()) {
            Host::Present(metadata) => Kind::of(&metadata) == Kind::File,
            // A parent that is no directory now was replaced with all of its tree.
            Host::Absent => parent
                .is_none_or(|parent| matches!(host::kind(parent), Host::Present(Kind::Directory))),
            Host::Fault(_) => false,
        };
        if !is_entry {
            return true;
        }
        // A removed root may have been admitted without creating an Astral
        // file input for the root itself.
        (self.db.files.try_system(&self.db, path).is_some()
            && system_path_to_directory(&self.db, path).is_ok())
            || self.contexts.borrow().iter().flatten().any(|root| {
                let root = &root.path;
                if root.is_absolute() {
                    root.starts_with(path.as_std_path())
                } else {
                    self.cwd().join(root).starts_with(path.as_std_path())
                }
            })
    }

    pub fn cwd(&self) -> &Path {
        self.db.system.current_directory().as_std_path()
    }

    pub fn target(&self) -> TargetMinor {
        self.target
    }

    fn register_roots(&self, scope: &[SearchRoot]) -> Result<(), LookupError> {
        let mut contexts = self.contexts.borrow_mut();
        if !contexts.contains(scope) {
            let mut roots = Vec::with_capacity(scope.len());
            for root in scope {
                let path = system_path(&root.path)?;
                // ty refuses it too, and does not say whose it is.
                if !self.db.system.is_directory(&path) {
                    self.db.answered(&path, root.owner)?;
                    return Err(LookupError::NoDirectory(root.clone()));
                }
                roots.push(path);
            }
            SearchPathSettings::new(roots)
                .to_search_paths(
                    &self.db.system,
                    ty_vendored::file_system(),
                    &FallibleStrategy,
                )
                .map_err(LookupError::SearchPaths)?
                .try_register_static_roots(&self.db);
            contexts.insert(scope.to_vec());
        }
        Ok(())
    }

    /// All scopes borrow one revision. A scope registers its filesystem roots
    /// when a query uses it. Equal ordered roots share one Astral context.
    pub fn search_plan<'db>(&'db mut self, plan: &'db SearchPlan) -> PlannedSearch<'db> {
        let suffixes = plan.extension_suffixes.as_slice();
        PlannedSearch {
            default: self.search(plan.default_roots(), suffixes),
            packages: plan
                .packages
                .iter()
                .map(|((name, extent), order)| ((name.as_str(), *extent), *order))
                .collect(),
            orders: (plan.orders.iter())
                .map(|roots| self.search(roots, suffixes))
                .collect(),
            aliases: plan
                .package_aliases()
                .rev()
                .map(|(name, root)| {
                    let search = FilesystemSearch {
                        resolver: self,
                        roots: Cow::Owned(vec![SearchRoot {
                            path: self.cwd().join(&root.path),
                            owner: root.owner,
                        }]),
                        registered: Cell::new(false),
                        suffixes,
                        lookups: None,
                    };
                    (name.as_str(), search)
                })
                .collect(),
            frozen: plan.frozen,
            withheld: plan.withheld.iter().map(ModuleName::as_str).collect(),
        }
    }

    fn search<'db>(
        &'db self,
        roots: &'db [SearchRoot],
        suffixes: &'db [String],
    ) -> FilesystemSearch<'db> {
        FilesystemSearch {
            resolver: self,
            roots: Cow::Borrowed(roots),
            registered: Cell::new(false),
            suffixes,
            lookups: None,
        }
    }
}

pub struct PlannedSearch<'db> {
    default: FilesystemSearch<'db>,
    packages: BTreeMap<(&'db str, SearchExtent), RootOrder>,
    orders: Vec<FilesystemSearch<'db>>,
    aliases: BTreeMap<&'db str, FilesystemSearch<'db>>,
    frozen: &'static [(&'static str, &'static str)],
    withheld: BTreeSet<&'db str>,
}

impl<'db> PlannedSearch<'db> {
    pub fn observing(mut self, lookups: Option<&'db ProviderLookups>) -> Self {
        self.default.lookups = lookups;
        for search in self.orders.iter_mut().chain(self.aliases.values_mut()) {
            search.lookups = lookups;
        }
        self
    }

    /// Select the source entry for an explicit module request. Packages can
    /// supply a dedicated `__main__`; the ordinary source is the second choice.
    pub fn module_entry(&self, name: &ModuleName) -> Result<Option<ModuleEntry>, LookupError> {
        let main = name.join(&ModuleName::new_static("__main__").expect("valid main name"));
        for candidate in [&main, name] {
            if let FilesystemProvider::Source {
                file,
                is_package,
                owner,
            } = self.resolve(candidate.as_str())?
            {
                return Ok(Some(ModuleEntry {
                    name: candidate.clone(),
                    package_root: dotted_entry_package_root(&file, candidate.as_str(), is_package),
                    file,
                    is_package,
                    owner,
                }));
            }
        }
        Ok(None)
    }

    /// If the toolchain must have a source of `name` when the search finds none.
    /// The package above it decides: if the program supplies that one, no file of
    /// the toolchain is below it, as in CPython.
    pub fn below_toolchain(&self, name: &str) -> Result<bool, LookupError> {
        let Some((parent, _)) = name.rsplit_once('.') else {
            return Ok(true);
        };
        Ok(match self.resolve(parent)? {
            FilesystemProvider::Source { owner, .. } => owner == RootOwner::Toolchain,
            FilesystemProvider::Namespace(portions) => {
                let mut portions = portions.iter();
                portions.any(|portion| portion.owner == RootOwner::Toolchain)
            }
            FilesystemProvider::Extension(_) => false,
            FilesystemProvider::Absent => self.below_toolchain(parent)?,
        })
    }

    /// The toolchain directory that must supply `name`: a rule for this exact
    /// module names it.
    pub fn promised(&self, name: &str) -> Option<&Path> {
        let order = self.packages.get(&(name, SearchExtent::Module))?;
        (self.orders[order.0].roots.iter().rev())
            .find(|root| root.owner == RootOwner::Toolchain)
            .map(|root| root.path.as_path())
    }

    /// Where an alias places `name`, without a suffix.
    pub fn alias_location(&self, name: &str) -> Option<PathBuf> {
        let (prefix, search) =
            package_prefixes(name).find_map(|prefix| Some((prefix, self.aliases.get(prefix)?)))?;
        let below = name[prefix.len()..].split('.').skip(1);
        let mut path = search.roots[0].path.clone();
        path.extend(below);
        Some(path)
    }

    pub fn resolve(&self, name: &str) -> Result<FilesystemProvider, LookupError> {
        // A demand may be a possible runtime string, not a module entry.
        // Outside the provider domain there is nothing to probe. Decide
        // before opening any parent, alias or search environment. Explicit
        // entry points still require a parsed ModuleName.
        if name
            .split('.')
            .any(|component| component.is_empty() || component.contains(['/', '\\', ':', '\0']))
            || package_prefixes(name).any(|prefix| {
                self.withheld.contains(prefix)
                    // Frozen source modules cannot have ordinary package children.
                    || (prefix != name && self.frozen.iter().any(|&(frozen, _)| frozen == prefix))
            })
        {
            return Ok(FilesystemProvider::Absent);
        }
        let alias = self.resolve_alias(name)?;
        if matches!(
            alias,
            FilesystemProvider::Source { .. } | FilesystemProvider::Extension(_)
        ) {
            return Ok(alias);
        }
        // A package initializer can have a narrower grant than its children
        // or vice versa. An exact grant never admits any descendant.
        let standard = self
            .packages
            .get(&(name, SearchExtent::Module))
            .or_else(|| {
                package_prefixes(name)
                    .find_map(|scope| self.packages.get(&(scope, SearchExtent::Subtree)))
            })
            .map(|order| &self.orders[order.0])
            .unwrap_or(&self.default)
            .resolve(name)?;
        Ok(
            if matches!(alias, FilesystemProvider::Namespace(_))
                && !matches!(
                    standard,
                    FilesystemProvider::Source { .. } | FilesystemProvider::Extension(_)
                )
            {
                alias
            } else {
                standard
            },
        )
    }

    fn resolve_alias(&self, name: &str) -> Result<FilesystemProvider, LookupError> {
        for prefix in package_prefixes(name) {
            if let Some(search) = self.aliases.get(prefix) {
                let provider = search.root_provider(&search.roots[0], ProviderCheck::Metadata)?;
                if self.frozen.iter().any(|&(frozen, _)| frozen == prefix)
                    && !matches!(
                        provider,
                        FilesystemProvider::Source {
                            is_package: false,
                            ..
                        }
                    )
                {
                    return Err(LookupError::MissingFrozenSource {
                        name: prefix.into(),
                        path: search.roots[0].path.with_extension("py"),
                    });
                }
                // A module file is no search root and has no submodule.
                // Only a package directory has an environment.
                if matches!(
                    provider,
                    FilesystemProvider::Extension(_)
                        | FilesystemProvider::Source {
                            is_package: false,
                            ..
                        }
                ) {
                    return Ok(if prefix == name {
                        provider
                    } else {
                        FilesystemProvider::Absent
                    });
                }
                return if prefix == name {
                    search.register_roots()?;
                    Ok(provider)
                } else {
                    search.resolve(&name[prefix.len() + 1..])
                };
            }
        }
        Ok(FilesystemProvider::Absent)
    }
}

fn package_prefixes(name: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(name), |prefix| {
        prefix.rsplit_once('.').map(|(parent, _)| parent)
    })
}

struct FilesystemSearch<'db> {
    resolver: &'db FilesystemResolver,
    roots: Cow<'db, [SearchRoot]>,
    registered: Cell<bool>,
    suffixes: &'db [String],
    lookups: Option<&'db ProviderLookups>,
}

impl FilesystemSearch<'_> {
    fn register_roots(&self) -> Result<(), LookupError> {
        if !self.registered.get() {
            self.resolver.register_roots(&self.roots)?;
            self.registered.set(true);
        }
        Ok(())
    }

    /// Consult the exact entry like PathFinder, including on case-insensitive
    /// hosts. A directory enumeration is shared across names and revisions.
    /// Only an encountered symlink needs a separate target lookup.
    fn path_kind(
        &self,
        path: &Path,
        check: ProviderCheck,
        owner: RootOwner,
    ) -> Result<ProviderPathKind, LookupError> {
        let db = &self.resolver.db;
        let system = SystemPath::from_std_path(path)
            .ok_or_else(|| LookupError::NonUtf8Path(path.to_owned()))?;
        let kind = if check == ProviderCheck::Entry
            && let Some((parent, name)) = system.parent().zip(system.file_name())
        {
            let entries = directory_listing(db, parent);
            db.answered(parent, owner)?;
            match entries.ok().and_then(|entries| entries.file_type(name)) {
                Some(FileType::File) => ProviderPathKind::File,
                Some(FileType::Directory) => ProviderPathKind::Directory,
                Some(FileType::Symlink) => db.path_kind(system, owner)?,
                None => ProviderPathKind::Absent,
            }
        } else {
            db.path_kind(system, owner)?
        };
        if let Some(lookups) = self.lookups {
            lookups.record(path, check, kind);
        }
        Ok(kind)
    }

    fn root_provider(
        &self,
        root: &SearchRoot,
        check: ProviderCheck,
    ) -> Result<FilesystemProvider, LookupError> {
        let SearchRoot { path, owner } = root;
        let owner = *owner;
        let directory = self.path_kind(path, check, owner)? == ProviderPathKind::Directory;
        if directory {
            if let Some(file) = self.extension(path, "__init__", ProviderCheck::Metadata, owner)? {
                return Ok(FilesystemProvider::Extension(file));
            }
            let package = path.join("__init__.py");
            if self.path_kind(&package, ProviderCheck::Metadata, owner)? == ProviderPathKind::File {
                return Ok(FilesystemProvider::Source {
                    file: package,
                    is_package: true,
                    owner,
                });
            }
        }
        if let Some((parent, name)) = path.parent().zip(path.file_name().and_then(OsStr::to_str))
            && let Some(file) = self.extension(parent, name, ProviderCheck::Entry, owner)?
        {
            return Ok(FilesystemProvider::Extension(file));
        }
        let source = path.with_extension("py");
        if self.path_kind(&source, check, owner)? == ProviderPathKind::File {
            return Ok(FilesystemProvider::Source {
                file: source,
                is_package: false,
                owner,
            });
        }
        if directory {
            return Ok(FilesystemProvider::Namespace(vec![root.clone()]));
        }
        Ok(FilesystemProvider::Absent)
    }

    /// The file by which the target's Python loads `name` as compiled code.
    /// Its finder tries these suffixes, in this order, before the source. A
    /// file with the tag of another interpreter is no candidate. Each file that
    /// this did not find is a premise of the source that it selects.
    fn extension(
        &self,
        directory: &Path,
        name: &str,
        check: ProviderCheck,
        owner: RootOwner,
    ) -> Result<Option<PathBuf>, LookupError> {
        for suffix in self.suffixes {
            let file = directory.join(format!("{name}{suffix}"));
            if self.path_kind(&file, check, owner)? == ProviderPathKind::File {
                return Ok(Some(file));
            }
        }
        Ok(None)
    }

    fn resolve(&self, name: &str) -> Result<FilesystemProvider, LookupError> {
        self.register_roots()?;
        // Only the selected package or namespace portions can supply a
        // child. A typing marker such as py.typed cannot extend __path__.
        let mut roots = Cow::Borrowed(self.roots.as_ref());
        let mut components = name.split('.').peekable();
        while let Some(component) = components.next() {
            let provider = self.component(&roots, component)?;
            if components.peek().is_none() {
                return Ok(provider);
            }
            roots = match provider {
                FilesystemProvider::Namespace(portions) => Cow::Owned(portions),
                FilesystemProvider::Source {
                    mut file,
                    is_package: true,
                    owner,
                } => {
                    file.pop();
                    Cow::Owned(vec![SearchRoot { path: file, owner }])
                }
                _ => return Ok(FilesystemProvider::Absent),
            };
        }
        Ok(FilesystemProvider::Absent)
    }

    fn component(
        &self,
        roots: &[SearchRoot],
        name: &str,
    ) -> Result<FilesystemProvider, LookupError> {
        let mut portions = Vec::new();
        for root in roots {
            let root = SearchRoot {
                path: self.resolver.cwd().join(&root.path),
                owner: root.owner,
            };
            match self.root_provider(&root.join(name), ProviderCheck::Entry)? {
                found @ (FilesystemProvider::Source { .. } | FilesystemProvider::Extension(_)) => {
                    return Ok(found);
                }
                FilesystemProvider::Namespace(paths) => portions.extend(paths),
                FilesystemProvider::Absent => {}
            }
        }
        Ok(if portions.is_empty() {
            FilesystemProvider::Absent
        } else {
            FilesystemProvider::Namespace(portions)
        })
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
    fn frozen_bootstrap_uses_the_selected_lib_before_ordinary_roots() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let project = cwd.join("project");
        let lib = cwd.join("Lib");
        fs::create_dir(&project).unwrap();
        fs::create_dir(&lib).unwrap();
        let mut plan = SearchPlan::of_program([project.clone(), lib.clone()]);
        let target = TargetMinor::Py315;
        let frozen = plan.install_frozen_sources(target, &lib).unwrap();
        assert!(!frozen.is_empty());
        for &(name, source) in frozen {
            let file = lib.join(source.replace('.', "/")).with_extension("py");
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, "value = 1").unwrap();
            fs::write(project.join(name).with_extension("py"), "value = 2").unwrap();
            let shadow = project.join(name);
            fs::create_dir_all(&shadow).unwrap();
            fs::write(shadow.join("__init__.py"), "value = 3").unwrap();
            fs::write(shadow.join("child.py"), "value = 4").unwrap();
        }
        let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
        for &(name, source) in frozen {
            assert_eq!(
                resolver
                    .search_plan(&plan)
                    .resolve(&format!("{name}.child"))
                    .unwrap(),
                FilesystemProvider::Absent
            );
            assert_eq!(
                resolver.search_plan(&plan).resolve(name).unwrap(),
                FilesystemProvider::Source {
                    file: lib.join(source.replace('.', "/")).with_extension("py"),
                    is_package: false,
                    owner: RootOwner::Toolchain,
                }
            );
        }
    }

    #[test]
    fn missing_frozen_source_cannot_select_an_application_shadow() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let target = TargetMinor::Py315;
        let mut plan = SearchPlan::of_program([cwd.clone()]);
        let lib = cwd.join("Lib");
        let frozen = plan.install_frozen_sources(target, &lib).unwrap();
        let name = frozen[0].0;
        let shadow = cwd.join(name);
        fs::write(shadow.with_extension("py"), "value = 2").unwrap();
        let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
        assert!(matches!(
            resolver.search_plan(&plan).resolve(name),
            Err(LookupError::MissingFrozenSource { .. })
        ));
        assert!(matches!(
            plan.alias_package(name, SearchRoot::program(shadow.clone())),
            Err(LookupError::FrozenConflict(_))
        ));
        let mut other = SearchPlan::of_program([cwd.clone()]);
        other
            .alias_package(name, SearchRoot::program(shadow))
            .unwrap();
        assert!(matches!(
            other.install_frozen_sources(target, &lib),
            Err(LookupError::FrozenConflict(_))
        ));
    }

    #[test]
    fn file_entry_names_follow_sdk_alias_and_program_root_precedence() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let sdk = cwd.join("stdlib");
        let package = cwd.join("vendor");
        let deep = package.join("inner");
        let other = cwd.join("other");
        let regression_root = cwd.join("CPython/Lib/test");
        for root in [&sdk, &deep, &other, &regression_root] {
            fs::create_dir_all(root).unwrap();
        }
        let mut plan = SearchPlan::of_program([cwd.clone(), regression_root.clone()]);
        plan.exclude_file_entry_root(regression_root);
        plan.alias_package("z_first", SearchRoot::program(package.clone()))
            .unwrap();
        plan.alias_package("z_first", SearchRoot::program(other))
            .unwrap();
        plan.alias_package("a_second", SearchRoot::program(package))
            .unwrap();
        plan.alias_package("inner", SearchRoot::program(deep))
            .unwrap();
        plan.alias_package("sdk_alias", SearchRoot::program(sdk.clone()))
            .unwrap();
        for (path, name, is_package, package_root) in [
            ("vendor/__init__.py", "z_first", true, Some("vendor")),
            ("vendor/sub.py", "z_first.sub", false, Some("vendor")),
            ("other/sub.py", "z_first.sub", false, Some("other")),
            (
                "vendor/inner/exec-file.py",
                "inner.exec-file",
                false,
                Some("vendor/inner"),
            ),
            ("stdlib/consumer.py", "consumer", false, None),
            (
                "CPython/Lib/test/case.py",
                "CPython.Lib.test.case",
                false,
                Some("CPython"),
            ),
        ] {
            let file = cwd.join(path);
            fs::write(&file, "pass\n").unwrap();
            assert_eq!(
                plan.file_entry(&cwd, Path::new(path), Some(&sdk), None)
                    .unwrap(),
                FileEntry {
                    name: name.into(),
                    file,
                    is_package,
                    package_root: package_root.map(|root| cwd.join(root)),
                },
            );
        }
        let mut resolver = FilesystemResolver::new(&cwd, TargetMinor::Py315).unwrap();
        assert_eq!(
            resolver.search_plan(&plan).resolve("z_first.sub").unwrap(),
            FilesystemProvider::Source {
                file: cwd.join("vendor/sub.py"),
                is_package: false,
                owner: RootOwner::Program,
            },
        );
    }

    #[test]
    fn only_an_extension_of_the_target_precedes_the_source() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        fs::create_dir_all(cwd.join("package")).unwrap();
        for file in [
            "plain.so",
            "both.cpython-315-darwin.so",
            "both.py",
            "older.cpython-312-darwin.so",
            "older.py",
            "package/__init__.abi3.so",
        ] {
            fs::write(cwd.join(file), "").unwrap();
        }
        let mut plan = SearchPlan::of_program([cwd.clone()]);
        plan.find_extensions(
            [".cpython-315-darwin.so", ".abi3.so", ".so"]
                .map(Into::into)
                .into(),
        );
        let mut resolver = FilesystemResolver::new(&cwd, TargetMinor::Py315).unwrap();
        let search = resolver.search_plan(&plan);
        let extension = |file| FilesystemProvider::Extension(cwd.join(file));
        for (name, provider) in [
            ("plain", extension("plain.so")),
            ("plain.child", FilesystemProvider::Absent),
            ("both", extension("both.cpython-315-darwin.so")),
            (
                "older",
                FilesystemProvider::Source {
                    file: cwd.join("older.py"),
                    is_package: false,
                    owner: RootOwner::Program,
                },
            ),
            ("package", extension("package/__init__.abi3.so")),
        ] {
            assert_eq!(search.resolve(name).unwrap(), provider, "{name}");
        }
    }

    #[test]
    fn a_retained_lookup_observes_shadowing_and_withdrawal() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let project = cwd.join("project");
        let dependency = cwd.join("dependency");
        let source = dependency.join("sample.py");
        let shadow = project.join("sample.py");
        let plan = [project.clone(), dependency.clone()].map(SearchRoot::program);
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&dependency).unwrap();
        fs::write(&source, "value = 1\n").unwrap();

        let target = TargetMinor::from_minor(15).unwrap();
        let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
        let from = |path: &Path| FilesystemProvider::Source {
            file: path.to_path_buf(),
            is_package: false,
            owner: RootOwner::Program,
        };
        assert_eq!(
            resolver.search(&plan, &[]).resolve("sample").unwrap(),
            from(&source)
        );

        fs::write(&shadow, "value = 2\n").unwrap();
        resolver.synchronize(std::slice::from_ref(&shadow)).unwrap();
        assert_eq!(
            resolver.search(&plan, &[]).resolve("sample").unwrap(),
            from(&shadow)
        );

        fs::remove_file(&shadow).unwrap();
        resolver.synchronize(std::slice::from_ref(&shadow)).unwrap();
        assert_eq!(
            resolver.search(&plan, &[]).resolve("sample").unwrap(),
            from(&source)
        );

        fs::remove_file(&source).unwrap();
        resolver.synchronize(&[source]).unwrap();
        assert_eq!(
            resolver.search(&plan, &[]).resolve("sample").unwrap(),
            FilesystemProvider::Absent
        );
    }

    #[test]
    fn replacing_a_package_tree_refreshes_previously_resolved_descendants() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let old = cwd.join("package");
        let next = cwd.join("replacement");
        for package in [&old, &next] {
            fs::create_dir_all(package.join("nested")).unwrap();
            fs::write(package.join("__init__.py"), "").unwrap();
            fs::write(package.join("nested/__init__.py"), "").unwrap();
        }
        fs::write(old.join("nested/removed.py"), "").unwrap();
        fs::write(next.join("nested/added.py"), "").unwrap();
        fs::write(next.join("nested/return.py"), "").unwrap();

        let plan = SearchPlan::of_program([cwd.clone()]);
        let mut resolver = FilesystemResolver::new(&cwd, TargetMinor::Py315).unwrap();
        let queries = |resolver: &mut FilesystemResolver| {
            let search = resolver.search_plan(&plan);
            [
                "package.nested.removed",
                "package.nested.added",
                "package.nested.return",
            ]
            .map(|name| search.resolve(name).unwrap())
        };
        let source = |name: &str| FilesystemProvider::Source {
            file: old.join("nested").join(name),
            is_package: false,
            owner: RootOwner::Program,
        };
        assert_eq!(
            queries(&mut resolver),
            [
                source("removed.py"),
                FilesystemProvider::Absent,
                FilesystemProvider::Absent
            ],
        );

        fs::rename(&old, cwd.join("retired")).unwrap();
        fs::rename(&next, &old).unwrap();
        resolver.synchronize(std::slice::from_ref(&old)).unwrap();
        assert_eq!(
            queries(&mut resolver),
            [
                FilesystemProvider::Absent,
                source("added.py"),
                source("return.py")
            ],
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
        let plan = SearchPlan::of_program(roots.to_vec());
        let lookups = ProviderLookups::default();
        let search = resolver.search_plan(&plan).observing(Some(&lookups));
        assert_eq!(
            search.resolve("widgets").unwrap(),
            FilesystemProvider::Namespace(
                [first_part.clone(), second_part]
                    .map(SearchRoot::program)
                    .into()
            ),
        );
        assert_eq!(
            search.resolve("widgets.controls").unwrap(),
            FilesystemProvider::Source {
                file: implementation,
                is_package: false,
                owner: RootOwner::Program,
            },
        );
        let paths = lookups
            .into_paths()
            .map(|(path, check, kind)| (path, (check, kind)))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(
            paths[&first_part.join("controls.py")],
            (ProviderCheck::Entry, ProviderPathKind::Absent)
        );
        assert_eq!(
            paths[&first_part.join("__init__.py")],
            (ProviderCheck::Metadata, ProviderPathKind::Absent)
        );
        assert_eq!(
            paths[&first_part],
            (ProviderCheck::Entry, ProviderPathKind::Directory)
        );
        assert!(!paths.contains_key(&first_part.join("controls.pyi")));
    }

    #[test]
    fn a_typing_marker_cannot_extend_a_runtime_package() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let early = cwd.join("early");
        let late = cwd.join("late");
        for parent in [&early, &late] {
            fs::create_dir_all(parent.join("pkg")).unwrap();
            fs::write(parent.join("pkg/__init__.py"), "").unwrap();
        }
        fs::write(early.join("pkg/py.typed"), "partial\n").unwrap();
        fs::write(late.join("pkg/child.py"), "").unwrap();
        let mut resolver = FilesystemResolver::new(&cwd, TargetMinor::Py315).unwrap();
        let plan = SearchPlan::of_program([early.clone(), late.clone()]);
        // Populate both roots before observing this request. Only the
        // winning regular package can supply a child (CPython PathFinder).
        resolver.search_plan(&plan).resolve("unrelated").unwrap();
        let lookups = ProviderLookups::default();
        let search = resolver.search_plan(&plan).observing(Some(&lookups));
        assert_eq!(
            search.resolve("pkg.child").unwrap(),
            FilesystemProvider::Absent
        );
        let paths = lookups
            .into_paths()
            .map(|(path, check, kind)| (path, (check, kind)))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(
            paths[&early.join("pkg/child.py")],
            (ProviderCheck::Entry, ProviderPathKind::Absent)
        );
        assert!(!paths.keys().any(|path| path.starts_with(&late)));
        assert_eq!(
            paths[&early.join("pkg/__init__.py")],
            (ProviderCheck::Metadata, ProviderPathKind::File)
        );
        assert!(!paths.contains_key(&early.join("pkg/py.typed")));
    }

    #[test]
    fn losing_a_directory_between_admission_and_enumeration_prevents_reuse() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let portion = cwd.join("pkg");
        fs::create_dir(&portion).unwrap();
        let mut resolver = FilesystemResolver::new(&cwd, TargetMinor::Py315).unwrap();
        let plan = SearchPlan::of_program([cwd.clone()]);
        // Reproduce a failed listing even when the test runs as root.
        let directory = system_path(&portion).unwrap();
        system_path_to_directory(&resolver.db, &directory).unwrap();
        directory_listing(&resolver.db, &system_path(&cwd).unwrap()).unwrap();
        fs::remove_dir(&portion).unwrap();
        assert!(matches!(
            resolver.search_plan(&plan).resolve("pkg.child"),
            Err(LookupError::Unread { fault, .. }) if fault.path() == portion
        ));
    }

    /// Salsa asks once for a listing that it holds. The fault of one entry is the
    /// answer of each later read too, until the revision moves.
    #[test]
    fn a_fault_lives_as_long_as_the_listing_that_has_it() {
        use ruff_db::system::MemoryFileSystem;
        use std::sync::{Arc, Mutex};
        let cwd = SystemPathBuf::from("/program");
        let files = MemoryFileSystem::with_current_directory(&cwd);
        for file in ["good.py", "shut.py"] {
            files.write_file_all(cwd.join(file), "").unwrap();
        }
        let shut = cwd.join("shut.py");
        let refused = Arc::new(Mutex::new(BTreeSet::from([shut.clone()])));
        let memory = molt_system::tests::Memory {
            files,
            refused: Arc::clone(&refused),
        };
        let mut resolver = FilesystemResolver {
            db: ResolverDb::new(MoltSystem::new(cwd.clone(), Store::Memory(memory))),
            target: TargetMinor::Py315,
            contexts: RefCell::default(),
        };
        let plan = SearchPlan::of_program([cwd.as_std_path().to_owned()]);
        for _ in 0..2 {
            assert!(matches!(
                resolver.search_plan(&plan).resolve("good"),
                Err(LookupError::Unread { owner: RootOwner::Program, fault })
                    if fault.path() == cwd.as_std_path()
            ));
        }
        refused.lock().unwrap().clear();
        assert!(resolver.search_plan(&plan).resolve("good").is_err());
        (resolver.synchronize(&[shut.as_std_path().to_owned()])).unwrap();
        for name in ["good", "shut"] {
            assert!(matches!(
                resolver.search_plan(&plan).resolve(name),
                Ok(FilesystemProvider::Source { .. })
            ));
        }
    }

    /// A directory without rights. The host cannot remove one, so it opens again
    /// when the test ends, and when the test fails.
    #[cfg(unix)]
    struct Closed(PathBuf);

    #[cfg(unix)]
    impl Closed {
        fn new(directory: PathBuf) -> Self {
            fs::create_dir(&directory).unwrap();
            let closed = Self(directory);
            closed.give(0o000).unwrap();
            closed
        }

        fn give(&self, mode: u32) -> std::io::Result<()> {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&self.0, fs::Permissions::from_mode(mode))
        }
    }

    #[cfg(unix)]
    impl Drop for Closed {
        fn drop(&mut self) {
            let _ = self.give(0o700);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_path_that_the_host_refuses_is_a_fault_and_never_an_absent_module() {
        use std::os::unix::fs::symlink;
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let _closed = ["pkg", "root"].map(|name| Closed::new(cwd.join(name)));
        assert!(fs::read_dir(cwd.join("pkg")).is_err(), "this user is root");
        symlink("looped.py", cwd.join("looped.py")).unwrap();
        symlink("nothing", cwd.join("dangling.py")).unwrap();
        for root in [SearchRoot::program(&cwd), SearchRoot::toolchain(&cwd)] {
            let owner = root.owner;
            let plan = SearchPlan::new(vec![root.clone()]);
            let mut resolver = FilesystemResolver::new(&cwd, TargetMinor::Py315).unwrap();
            let search = resolver.search_plan(&plan);
            for name in ["pkg", "pkg.child", "looped"] {
                assert!(matches!(
                    search.resolve(name),
                    Err(LookupError::Unread { owner: of, .. }) if of == owner
                ));
            }
            assert_eq!(
                search.resolve("dangling").unwrap(),
                FilesystemProvider::Absent
            );
            let plan = SearchPlan::new(vec![root.join("root")]);
            assert!(matches!(
                resolver.search_plan(&plan).resolve("any"),
                Err(LookupError::Unread { owner: of, .. }) if of == owner
            ));
        }
    }

    /// CPython asks for each initializer by its path, so it imports a package that
    /// it may enter and not list. Only a child of the package needs the list.
    #[cfg(unix)]
    #[test]
    fn a_package_that_the_host_does_not_list_has_its_initializer() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let mut plan = SearchPlan::of_program([cwd.clone()]);
        plan.find_extensions(vec![".abi3.so".into(), ".so".into()]);
        let _entered =
            [("source", "__init__.py"), ("compiled", "__init__.so")].map(|(name, file)| {
                let package = Closed::new(cwd.join(name));
                package.give(0o700).unwrap();
                fs::write(package.0.join(file), "").unwrap();
                package.give(0o311).unwrap();
                assert!(fs::read_dir(&package.0).is_err(), "this user is root");
                package
            });
        let mut resolver = FilesystemResolver::new(&cwd, TargetMinor::Py315).unwrap();
        let search = resolver.search_plan(&plan);
        assert_eq!(
            search.resolve("source").unwrap(),
            FilesystemProvider::Source {
                file: cwd.join("source/__init__.py"),
                is_package: true,
                owner: RootOwner::Program,
            },
        );
        assert_eq!(
            search.resolve("compiled").unwrap(),
            FilesystemProvider::Extension(cwd.join("compiled/__init__.so")),
        );
        assert!(matches!(
            search.resolve("source.child"),
            Err(LookupError::Unread { fault, .. }) if fault.path() == cwd.join("source")
        ));
    }

    #[test]
    fn the_toolchain_owes_no_module_below_a_package_of_the_program() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let [project, lib] = ["project", "Lib"].map(|name| cwd.join(name));
        for package in ["whole", "file", "lost"] {
            fs::create_dir_all(lib.join(package)).unwrap();
            fs::write(lib.join(package).join("__init__.py"), "").unwrap();
        }
        fs::create_dir(&project).unwrap();
        fs::write(project.join("file.py"), "").unwrap();
        fs::remove_dir_all(lib.join("lost")).unwrap();
        let roots = vec![SearchRoot::program(project), SearchRoot::toolchain(lib)];
        let plan = SearchPlan::new(roots);
        let mut resolver = FilesystemResolver::new(&cwd, TargetMinor::Py315).unwrap();
        let search = resolver.search_plan(&plan);
        for (name, owes) in [
            ("whole", true),
            ("whole.child", true),
            ("file.child", false),
            ("lost.child", true),
        ] {
            assert_eq!(search.below_toolchain(name).unwrap(), owes, "{name}");
        }
    }

    #[test]
    fn active_lookups_register_only_distinct_used_scopes() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let private = cwd.join("private");
        let unused = cwd.join("unused");
        fs::create_dir_all(&private).unwrap();
        fs::create_dir_all(&unused).unwrap();
        let app = cwd.join("app.py");
        fs::write(&app, "pass\n").unwrap();
        let mut plan = SearchPlan::of_program([cwd.clone()]);
        plan.restrict_packages(
            ["alpha", "beta"].map(|name| (ModuleName::new(name).unwrap(), SearchExtent::Subtree)),
            vec![SearchRoot::program(private)],
        )
        .unwrap();
        plan.restrict_packages(
            [(ModuleName::new("unused").unwrap(), SearchExtent::Subtree)],
            vec![SearchRoot::program(unused)],
        )
        .unwrap();
        let mut resolver = FilesystemResolver::new(&cwd, TargetMinor::Py315).unwrap();

        let search = resolver.search_plan(&plan);
        for candidate in [
            "",
            ".child",
            "app.",
            "alpha..x",
            "alpha.bad:name",
            "bad/path",
            "bad\\path",
            "bad\0name",
        ] {
            assert_eq!(
                search.resolve(candidate).unwrap(),
                FilesystemProvider::Absent
            );
        }
        assert_eq!(search.default.resolver.contexts.borrow().len(), 0);
        assert_eq!(
            search.resolve("app").unwrap(),
            FilesystemProvider::Source {
                file: app,
                is_package: false,
                owner: RootOwner::Program,
            },
        );
        for name in ["alpha", "beta"] {
            assert_eq!(search.resolve(name).unwrap(), FilesystemProvider::Absent);
        }
        assert_eq!(search.default.resolver.contexts.borrow().len(), 2);
    }

    #[test]
    fn restricted_roots_follow_the_most_specific_package_scope() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let installed = cwd.join("installed");
        let checkout = cwd.join("checkout");
        for root in [&installed, &checkout] {
            fs::create_dir_all(root.join("test/tokenizedata")).unwrap();
            for relative in ["test/__init__.py", "test/tokenizedata/__init__.py"] {
                fs::write(root.join(relative), "pass\n").unwrap();
            }
        }
        for relative in ["test/tokenizedata/local.py", "test/tokenizedata_sibling.py"] {
            fs::write(checkout.join(relative), "pass\n").unwrap();
        }
        fs::write(installed.join("sys.pyi"), "pass\n").unwrap();
        fs::write(checkout.join("sys.py"), "pass\n").unwrap();
        let mut plan = SearchPlan::of_program([checkout.clone()]);
        plan.restrict_packages(
            [(ModuleName::new("sys").unwrap(), SearchExtent::Subtree)],
            vec![
                SearchRoot::toolchain(installed.clone()),
                SearchRoot::program(checkout.clone()),
            ],
        )
        .unwrap();
        plan.restrict_packages(
            [(ModuleName::new("test").unwrap(), SearchExtent::Subtree)],
            vec![SearchRoot::toolchain(installed.clone())],
        )
        .unwrap();
        plan.restrict_packages(
            [(
                ModuleName::new("test.tokenizedata").unwrap(),
                SearchExtent::Subtree,
            )],
            vec![
                SearchRoot::program(checkout.clone()),
                SearchRoot::toolchain(installed.clone()),
            ],
        )
        .unwrap();
        let mut resolver = FilesystemResolver::new(&cwd, TargetMinor::Py315).unwrap();
        let resolve = |resolver: &mut FilesystemResolver, name: &str| {
            resolver.search_plan(&plan).resolve(name).unwrap()
        };
        assert_eq!(
            resolve(&mut resolver, "test"),
            FilesystemProvider::Source {
                file: installed.join("test/__init__.py"),
                is_package: true,
                owner: RootOwner::Toolchain,
            }
        );
        assert_eq!(
            resolve(&mut resolver, "test.tokenizedata.local"),
            FilesystemProvider::Source {
                file: checkout.join("test/tokenizedata/local.py"),
                is_package: false,
                owner: RootOwner::Program,
            }
        );
        assert_eq!(
            resolve(&mut resolver, "test.tokenizedata_sibling"),
            FilesystemProvider::Absent
        );
        assert_eq!(
            resolve(&mut resolver, "sys"),
            FilesystemProvider::Source {
                file: checkout.join("sys.py"),
                is_package: false,
                owner: RootOwner::Program,
            }
        );
        let sdk_sys = installed.join("sys.py");
        fs::write(&sdk_sys, "pass\n").unwrap();
        resolver
            .synchronize(std::slice::from_ref(&sdk_sys))
            .unwrap();
        assert_eq!(
            resolve(&mut resolver, "sys"),
            FilesystemProvider::Source {
                file: sdk_sys,
                is_package: false,
                owner: RootOwner::Toolchain,
            }
        );
    }

    #[test]
    fn dotted_alias_selects_the_longest_prefix_and_observes_provider_changes() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let project = cwd.join("project");
        let broad = cwd.join("broad source");
        let vendor = cwd.join("narrow source");
        for directory in [
            project.join("logical/vendor"),
            broad.join("vendor"),
            vendor.clone(),
        ] {
            fs::create_dir_all(directory).unwrap();
        }
        let package = vendor.join("__init__.py");
        let ordinary_child = project.join("logical/vendor/data.py");
        let broader_child = broad.join("vendor/data.py");
        let alias_child = vendor.join("data.py");
        for path in [&package, &ordinary_child, &broader_child] {
            fs::write(path, "value = 1\n").unwrap();
        }

        let mut plan = SearchPlan::of_program([project]);
        plan.alias_package("logical", SearchRoot::program(broad.clone()))
            .unwrap();
        plan.alias_package("logical.vendor", SearchRoot::program("narrow source"))
            .unwrap();
        plan.alias_package("logical.vendor", SearchRoot::program(broad))
            .unwrap();
        // One alias can name a single module file.
        plan.alias_package("frozen_data", SearchRoot::program(vendor.join("data")))
            .unwrap();
        let mut resolver = FilesystemResolver::new(&cwd, TargetMinor::Py315).unwrap();
        let resolve = |resolver: &mut FilesystemResolver, name: &str| {
            resolver.search_plan(&plan).resolve(name).unwrap()
        };
        let source = |file: &Path, is_package| FilesystemProvider::Source {
            file: file.to_owned(),
            is_package,
            owner: RootOwner::Program,
        };
        assert_eq!(
            resolve(&mut resolver, "logical.vendor"),
            source(&package, true)
        );
        assert_eq!(
            resolve(&mut resolver, "logical.vendor.data"),
            source(&ordinary_child, false)
        );

        fs::write(&alias_child, "value = 2\n").unwrap();
        resolver
            .synchronize(std::slice::from_ref(&alias_child))
            .unwrap();
        assert_eq!(
            resolve(&mut resolver, "logical.vendor.data"),
            source(&alias_child, false)
        );
        assert_eq!(
            resolve(&mut resolver, "frozen_data"),
            source(&alias_child, false)
        );
        assert_eq!(
            resolve(&mut resolver, "frozen_data.value"),
            FilesystemProvider::Absent
        );

        fs::remove_file(&alias_child).unwrap();
        fs::remove_file(&package).unwrap();
        resolver.synchronize(&[alias_child, package]).unwrap();
        assert_eq!(
            resolve(&mut resolver, "logical.vendor"),
            FilesystemProvider::Namespace(vec![SearchRoot::program(vendor)])
        );
        assert_eq!(
            resolve(&mut resolver, "logical.vendor.data"),
            source(&ordinary_child, false)
        );
    }
}
