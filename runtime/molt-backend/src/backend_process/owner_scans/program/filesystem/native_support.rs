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
use std::sync::{Arc, OnceLock};

use molt_discovery::TargetMinor;
use molt_discovery::closed_world::program::{CanonicalProgramSyntax, ProgramSyntax};
use molt_discovery::filesystem::ModuleName;
use molt_discovery::support_slice::{support_binding_names, support_import_reads};
use molt_source_capture::SourceCapture;

use crate::backend_process::syntax_facts::CapturedSource;

use super::{absolute_path, digest, module_name, module_names, wire};

/// The manifest supplies the file. A sliced module also has a row in
/// SlicePlan, including when it has no exports of its own.
struct SupportSource {
    path: PathBuf,
    digest: [u8; 32],
}

pub(super) enum NativeBinding<'a> {
    Ordinary,
    Support {
        digest: [u8; 32],
        roots: &'a [String],
    },
    Excluded,
}

#[derive(Default)]
pub(super) struct NativeSupport {
    source_packages: Vec<ModuleName>,
    sources: BTreeMap<String, SupportSource>,
    /// All possible support roots, shared by the artifact's exported aliases.
    candidates: BTreeMap<[u8; 32], Vec<ModuleName>>,
    slices: Option<Box<SlicePlan>>,
}

struct SlicePlan {
    target: TargetMinor,
    exports: BTreeMap<String, BTreeSet<String>>,
    resolved: OnceLock<Result<Projection, String>>,
}

struct Projection {
    roots: BTreeMap<String, Vec<String>>,
    /// A file can influence another artifact without being a program module.
    captures: Arc<[SourceCapture]>,
}

impl NativeSupport {
    /// Validate every declaration eagerly. No source bytes are needed for
    /// provider queries or a program that never demands a slice.
    pub(super) fn from_input(
        input: &wire::ProgramFilesystemInputs,
        target: TargetMinor,
    ) -> Result<Self, String> {
        let mut policy = Self {
            source_packages: module_names(&input.native_source_packages)?,
            ..Default::default()
        };
        if input.native_support.is_empty() {
            return Ok(policy);
        }
        let complete: BTreeSet<_> = input
            .providers
            .iter()
            .flat_map(|row| row.runtime_imports.iter().map(String::as_str))
            .collect();
        let mut owners: BTreeMap<ModuleName, BTreeSet<[u8; 32]>> = BTreeMap::new();
        let mut exports: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for row in &input.native_support {
            let name = module_name(&row.module)?;
            let artifact = digest(&row.artifact)?;
            let path = absolute_path(&row.path)?;
            let pinned = digest(&row.digest)?;
            let source =
                policy
                    .sources
                    .entry(row.module.clone())
                    .or_insert_with(|| SupportSource {
                        path: path.clone(),
                        digest: pinned,
                    });
            if source.path != path || source.digest != pinned {
                return Err(format!(
                    "native support source {} has two manifest pins",
                    row.module
                ));
            }
            owners.entry(name).or_default().insert(artifact);
            exports
                .entry(row.module.clone())
                .or_default()
                .extend(row.exports.iter().cloned());
        }
        for (module, artifacts) in owners {
            let name = module.as_str();
            let runtime = complete.contains(name);
            if !policy.owned(name) || runtime {
                let names = exports
                    .remove(name)
                    .expect("each declaration has an export set");
                if !runtime && names.is_empty() {
                    continue;
                }
            }
            for artifact in artifacts {
                policy
                    .candidates
                    .entry(artifact)
                    .or_default()
                    .push(module.clone());
            }
        }
        if !exports.is_empty() {
            policy.slices = Some(Box::new(SlicePlan {
                target,
                exports,
                resolved: OnceLock::new(),
            }));
        }
        Ok(policy)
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

    fn pinned(&self, name: &str) -> bool {
        self.sources.contains_key(name)
    }

    /// A pinned source retains its own name even inside a native package.
    pub(super) fn provides_export(&self, name: &ModuleName) -> bool {
        !self.pinned(name.as_str()) && self.owned(name.as_str())
    }

    pub(super) fn has_candidates(&self, digest: &[u8; 32]) -> bool {
        self.candidates.contains_key(digest)
    }

    /// None denotes complete source. Some(empty) is a slice that no export
    /// needs. A direct Python import still binds it as a full source.
    fn slice_roots(&self, name: &str) -> Result<Option<&[String]>, String> {
        let Some(plan) = self
            .slices
            .as_ref()
            .filter(|plan| plan.exports.contains_key(name))
        else {
            return Ok(None);
        };
        let projection = plan
            .resolved
            .get_or_init(|| project(&self.sources, plan))
            .as_ref()
            .map_err(Clone::clone)?;
        Ok(Some(projection.roots.get(name).map_or(&[], Vec::as_slice)))
    }

    /// Retain only the inputs used to support this answer, never its syntax
    /// trees or a plan that could be applied to an unrelated selector.
    pub(super) fn captures(&self) -> Result<Option<Arc<[SourceCapture]>>, String> {
        match self.slices.as_ref().and_then(|plan| plan.resolved.get()) {
            Some(Ok(answer)) => Ok(Some(Arc::clone(&answer.captures))),
            Some(Err(error)) => Err(error.clone()),
            None => Ok(None),
        }
    }

    pub(super) fn require_image_source(&self, name: &str) -> Result<(), String> {
        if self.pinned(name) {
            return Err(format!(
                "image does not support native support source {name}"
            ));
        }
        Ok(())
    }

    pub(super) fn roots(
        &self,
        digest: &[u8; 32],
    ) -> impl Iterator<Item = Result<&ModuleName, String>> {
        self.candidates
            .get(digest)
            .into_iter()
            .flatten()
            .filter_map(|name| match self.slice_roots(name.as_str()) {
                Ok(Some([])) => None,
                Ok(_) => Some(Ok(name)),
                Err(error) => Some(Err(error)),
            })
    }

    pub(super) fn binding(&self, name: &str, path: &Path) -> Result<NativeBinding<'_>, String> {
        if let Some(source) = self.sources.get(name) {
            if source.path != path {
                return Err(format!(
                    "native support source {name} resolves to {}, not its manifest's {}",
                    path.display(),
                    source.path.display()
                ));
            }
            return Ok(NativeBinding::Support {
                digest: source.digest,
                roots: self.slice_roots(name)?.unwrap_or_default(),
            });
        }
        Ok(if self.owned(name) {
            NativeBinding::Excluded
        } else {
            NativeBinding::Ordinary
        })
    }
}

struct Parsed {
    capture: SourceCapture,
    syntax: CanonicalProgramSyntax,
    bindings: BTreeSet<Box<str>>,
}

/// Close all exports together. An export can reach a definition whose
/// manifest belongs to a different artifact. Never publish a partial answer.
fn project(
    sources: &BTreeMap<String, SupportSource>,
    plan: &SlicePlan,
) -> Result<Projection, String> {
    let mut roots = plan.exports.clone();
    let mut trees = BTreeMap::new();
    let mut pending: BTreeSet<_> = roots
        .iter()
        .filter(|(_, names)| !names.is_empty())
        .map(|(name, _)| name.clone())
        .collect();
    while let Some(module) = pending.pop_first() {
        let package = if sources[&module].path.ends_with("__init__.py") {
            Some(module.as_str())
        } else {
            module.rsplit_once('.').map(|(package, _)| package)
        };
        let names: Vec<Box<str>> = roots[&module]
            .iter()
            .map(|name| name.as_str().into())
            .collect();
        let parsed = parse(&mut trees, sources, &module, plan.target)?;
        let reads =
            support_import_reads(parsed.syntax.tree(), &names, package).map_err(|missing| {
                format!("native support source {module} does not bind {missing:?}")
            })?;
        for (source, name) in reads {
            let Some(names) = roots.get_mut(source.as_ref()) else {
                continue;
            };
            if !names.contains(name.as_ref())
                && parse(&mut trees, sources, &source, plan.target)?
                    .bindings
                    .contains(&name)
            {
                names.insert(name.into());
                pending.insert(source.into());
            }
        }
    }
    Ok(Projection {
        roots: roots
            .into_iter()
            .map(|(name, set)| (name, set.into_iter().collect()))
            .collect(),
        captures: trees.into_values().map(|parsed| parsed.capture).collect(),
    })
}

fn parse<'a>(
    trees: &'a mut BTreeMap<String, Parsed>,
    sources: &BTreeMap<String, SupportSource>,
    module: &str,
    target: TargetMinor,
) -> Result<&'a Parsed, String> {
    use std::collections::btree_map::Entry;
    match trees.entry(module.to_owned()) {
        Entry::Occupied(entry) => Ok(entry.into_mut()),
        Entry::Vacant(entry) => {
            let source = &sources[module];
            let (capture, mut bytes) = SourceCapture::read(&source.path)
                .map_err(|error| format!("native support source {module}: {error}"))?;
            if capture.sha256() != &source.digest {
                return Err(format!(
                    "native support source {module} differs from its manifest pin"
                ));
            }
            let decoded = CapturedSource::decode(&mut bytes, capture.sha256())
                .map_err(|error| format!("native support source {module}: {error:?}"))?;
            let syntax = ProgramSyntax::parse(&decoded.text, target)
                .map_err(|error| format!("native support source {module}: {error:?}"))?
                .into_canonical();
            let bindings = support_binding_names(syntax.tree());
            Ok(entry.insert(Parsed {
                capture,
                syntax,
                bindings,
            }))
        }
    }
}
