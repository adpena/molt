//! The Python support sources of admitted native artifacts.
//!
//! A native artifact's manifest pins the Python modules its C code enters
//! and the callable exports each one provides. Inside a native source
//! package (one whose artifacts own its code, such as NumPy) ordinary
//! imports of the package's sources are excluded, so each support source
//! lowers only the definitions its exports reach. That slice follows the
//! reached definitions' reads into the package's other support sources.
//! A runtime import, and any support source outside a native source
//! package, is complete source.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use molt_discovery::TargetMinor;
use molt_discovery::closed_world::program::{CanonicalProgramSyntax, ProgramSyntax};
use molt_discovery::filesystem::ModuleName;
use molt_discovery::support_slice::{support_binding_names, support_import_reads};
use molt_source_capture::SourceCapture;

use crate::backend_process::syntax_facts::CapturedSource;

use super::{absolute_path, digest, module_name, module_names, wire};

/// One support source: the file its manifest pins, and the definitions it
/// lowers. No roots means complete source.
pub(super) struct SupportSource {
    path: PathBuf,
    digest: [u8; 32],
    roots: Vec<String>,
}

/// The native artifact policy for one located source.
pub(super) enum NativeBinding<'a> {
    Ordinary,
    Support(&'a SupportSource),
    Excluded,
}

#[derive(Default)]
pub(super) struct NativeSupport {
    source_packages: Vec<ModuleName>,
    sources: BTreeMap<String, SupportSource>,
    /// Per artifact digest, the support sources a reached provider roots.
    roots: BTreeMap<[u8; 32], Vec<ModuleName>>,
}

impl NativeSupport {
    /// The policy for one revision. `runtime_imports` are the modules native
    /// code imports by name.
    pub(super) fn from_input(
        input: &wire::ProgramFilesystemInputs,
        runtime_imports: &BTreeSet<&str>,
        target: TargetMinor,
    ) -> Result<Self, String> {
        let source_packages = module_names(&input.native_source_packages)?;
        let mut exports: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut sources: BTreeMap<String, SupportSource> = BTreeMap::new();
        let mut owners: BTreeMap<String, BTreeSet<[u8; 32]>> = BTreeMap::new();
        for row in &input.native_support {
            module_name(&row.module)?;
            let artifact = digest(&row.artifact)?;
            let path = absolute_path(&row.path)?;
            let pinned = digest(&row.digest)?;
            let source = sources
                .entry(row.module.clone())
                .or_insert_with(|| SupportSource {
                    path: path.clone(),
                    digest: pinned,
                    roots: Vec::new(),
                });
            if source.path != path || source.digest != pinned {
                return Err(format!(
                    "native support source {} has two manifest pins",
                    row.module
                ));
            }
            owners
                .entry(row.module.clone())
                .or_default()
                .insert(artifact);
            exports
                .entry(row.module.clone())
                .or_default()
                .extend(row.exports.iter().cloned());
        }
        let policy = Self {
            source_packages,
            sources,
            roots: BTreeMap::new(),
        };
        let sliced = |name: &str| policy.owned(name) && !runtime_imports.contains(name);
        let slices = slice_roots(&policy.sources, &exports, &sliced, target);
        // A sliced source with no reached definition has nothing to lower; a
        // complete source runs when its artifact is reached only if native
        // code enters it.
        let mut roots: BTreeMap<[u8; 32], Vec<ModuleName>> = BTreeMap::new();
        for (module, artifacts) in &owners {
            let demanded = if sliced(module) {
                slices.contains_key(module)
            } else {
                runtime_imports.contains(module.as_str())
                    || exports.get(module).is_some_and(|names| !names.is_empty())
            };
            if demanded {
                for artifact in artifacts {
                    roots
                        .entry(*artifact)
                        .or_default()
                        .push(module_name(module)?);
                }
            }
        }
        let Self {
            source_packages,
            mut sources,
            ..
        } = policy;
        for (module, names) in slices {
            if let Some(source) = sources.get_mut(&module) {
                source.roots = names.into_iter().collect();
            }
        }
        Ok(Self {
            source_packages,
            sources,
            roots,
        })
    }

    fn owned(&self, name: &str) -> bool {
        self.source_packages.iter().any(|package| {
            let package = package.as_str();
            name == package
                || name
                    .strip_prefix(package)
                    .is_some_and(|suffix| suffix.starts_with('.'))
        })
    }

    /// Outside a native source package the export selects an artifact
    /// after discovery. A pinned support source always retains its own name.
    pub(super) fn provides_export(&self, name: &ModuleName) -> bool {
        !self.sources.contains_key(name.as_str()) && self.owned(name.as_str())
    }

    /// The support sources a reached artifact roots.
    pub(super) fn roots(&self, artifact: &[u8; 32]) -> &[ModuleName] {
        self.roots.get(artifact).map_or(&[], Vec::as_slice)
    }

    /// The policy for a located source. A support source must be the file
    /// its manifest pinned.
    pub(super) fn binding(&self, name: &str, path: &Path) -> Result<NativeBinding<'_>, String> {
        if let Some(source) = self.sources.get(name) {
            if source.path != path {
                return Err(format!(
                    "native support source {name} resolves to {}, not its manifest's {}",
                    path.display(),
                    source.path.display()
                ));
            }
            return Ok(NativeBinding::Support(source));
        }
        Ok(if self.owned(name) {
            NativeBinding::Excluded
        } else {
            NativeBinding::Ordinary
        })
    }
}

impl SupportSource {
    pub(super) fn digest(&self) -> [u8; 32] {
        self.digest
    }

    pub(super) fn roots(&self) -> &[String] {
        &self.roots
    }
}

struct Parsed {
    syntax: CanonicalProgramSyntax,
    bindings: BTreeSet<Box<str>>,
}

/// Each sliced support source's roots: its exports, closed over the names
/// its reached definitions read from the other sliced sources. A source
/// that cannot be read or parsed keeps its exports; its admission reports
/// the cause.
fn slice_roots(
    sources: &BTreeMap<String, SupportSource>,
    exports: &BTreeMap<String, BTreeSet<String>>,
    sliced: &impl Fn(&str) -> bool,
    target: TargetMinor,
) -> BTreeMap<String, BTreeSet<String>> {
    let mut roots: BTreeMap<String, BTreeSet<String>> = exports
        .iter()
        .filter(|(module, names)| sliced(module) && !names.is_empty())
        .map(|(module, names)| (module.clone(), names.clone()))
        .collect();
    let mut trees: BTreeMap<String, Option<Parsed>> = BTreeMap::new();
    let mut pending: Vec<String> = roots.keys().cloned().collect();
    while let Some(module) = pending.pop() {
        let package = if sources[&module].path.ends_with("__init__.py") {
            Some(module.as_str())
        } else {
            module.rsplit_once('.').map(|(package, _)| package)
        };
        let names: Vec<Box<str>> = roots[&module]
            .iter()
            .map(|name| name.as_str().into())
            .collect();
        let Some(parsed) = parse(&mut trees, sources, &module, target) else {
            continue;
        };
        let Ok(reads) = support_import_reads(parsed.syntax.tree(), &names, package) else {
            continue;
        };
        for (source, name) in reads {
            let source = source.to_string();
            if !sources.contains_key(&source) || !sliced(&source) {
                continue;
            }
            let binds = parse(&mut trees, sources, &source, target)
                .is_some_and(|parsed| parsed.bindings.contains(&name));
            if binds
                && roots
                    .entry(source.clone())
                    .or_default()
                    .insert(name.to_string())
            {
                pending.push(source);
            }
        }
    }
    roots
}

fn parse<'a>(
    trees: &'a mut BTreeMap<String, Option<Parsed>>,
    sources: &BTreeMap<String, SupportSource>,
    module: &str,
    target: TargetMinor,
) -> Option<&'a Parsed> {
    trees
        .entry(module.to_owned())
        .or_insert_with(|| {
            let source = &sources[module];
            let (capture, mut bytes) = SourceCapture::read(&source.path).ok()?;
            if capture.sha256() != &source.digest {
                return None;
            }
            let decoded = CapturedSource::decode(&mut bytes, capture.sha256()).ok()?;
            let syntax = ProgramSyntax::parse(&decoded.text, target)
                .ok()?
                .into_canonical();
            let bindings = support_binding_names(syntax.tree());
            Some(Parsed { syntax, bindings })
        })
        .as_ref()
}
