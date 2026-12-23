//! Graph namespace facts over one closed program (HF-226, bedrock §13).
//!
//! [`crate::namespace_summary`] reports each source's own write rows. This
//! module joins the rows of the reached writers. It answers two questions.
//! Which names can code outside a module write into its namespace (the
//! module's [`NamespacePremise`])? Which writers can change what an import
//! yields ([`ImportRedirects`])? Both answers are pure functions of the
//! reached rows and the caller's module resolution; no filesystem work
//! happens here. Design: `docs/design/verified_namespace_premises.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::SourceKey;
use crate::catalog_generated::{
    ANY_CANONICAL_MODULE_IDENTITY, CANONICAL_IMPORT_MODULES, CANONICAL_OWNER_WRITES,
    CANONICAL_WILDCARD_WRITES, IMPORT_SPEC_ATTRIBUTES, IMPORT_SPEC_INITIALIZING, IdentityWrite,
    NO_IDENTITIES, NO_INVALID_MEMBERS, canonical_import_identity, canonical_member_identities,
    canonical_member_writes,
};
use crate::namespace_summary::{StringBound, WriteConstruct, WriteRow};
use molt_python_identity::{IdentityMask, MemberMask, PythonMember};

/// A writer's first line in its module. Sites order by module, then line.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Site {
    pub module: Box<str>,
    pub line: u32,
}

impl fmt::Display for Site {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.module, self.line)
    }
}

/// The first code that may perform a write, or a native extension, whose
/// C code may perform any write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Writer {
    Site(Site),
    NativeExtension,
}

impl fmt::Display for Writer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Site(site) => site.fmt(f),
            Self::NativeExtension => f.write_str("a native extension module"),
        }
    }
}

/// One site that may change what an import yields. `site` is `module:line`,
/// or `<native extension>`; `construct` says what the writer does.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ImportWriter {
    pub site: String,
    pub construct: String,
}

impl ImportWriter {
    /// A native extension module's C code can write the module dictionary
    /// (`PyImport_GetModuleDict`) and swallow any import failure (B2c).
    pub fn native_extension() -> Self {
        Self {
            site: "<native extension>".into(),
            construct: "a native extension module".into(),
        }
    }
}

/// The module a guarded import names: unknown, exact, or bounded.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ImportKey {
    Unbounded,
    Name(Box<str>),
    Bound(StringBound),
}

/// Whether reading the changed spec can itself execute Python. Even an
/// inert flag is a writer for closed import lowering (bedrock D2b).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SpecEffect {
    InitializationFlag,
    Unknown,
}

/// The program's one answer to "can `import M` yield something other than
/// the registry's `M`?" (bedrock §13, IC1). Every part is a sorted set, so
/// equal facts compare equal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportRedirects {
    /// Writers that redirect every import.
    pub global_writers: BTreeSet<ImportWriter>,
    /// Exact `sys.modules` keys with their writers.
    pub key_writers: BTreeSet<(Box<str>, ImportWriter)>,
    /// Computed `sys.modules` keys' bounds with their writers.
    pub bound_writers: BTreeSet<(StringBound, ImportWriter)>,
    /// Imports under a swallowing handler, with the modules whose bodies have
    /// completed whenever the import runs.
    pub guarded: BTreeSet<(ImportKey, ImportWriter, Vec<Box<str>>)>,
    /// Spec writers of one module, or of every module (`None`).
    pub spec_writers: BTreeMap<(Option<Box<str>>, ImportWriter), SpecEffect>,
    /// Spec-attribute stores on receivers that are not syntactically modules.
    pub spec_member_stores: BTreeSet<ImportWriter>,
    /// Modules whose values escape; `None` when some value escapes unbounded.
    pub escaped: Option<BTreeSet<Box<str>>>,
    /// Writers of `builtins.__import__`; each is also a global writer.
    pub import_hook_writers: BTreeSet<ImportWriter>,
}

impl Default for ImportRedirects {
    fn default() -> Self {
        Self {
            global_writers: BTreeSet::new(),
            key_writers: BTreeSet::new(),
            bound_writers: BTreeSet::new(),
            guarded: BTreeSet::new(),
            spec_writers: BTreeMap::new(),
            spec_member_stores: BTreeSet::new(),
            escaped: Some(BTreeSet::new()),
            import_hook_writers: BTreeSet::new(),
        }
    }
}

/// `module` and each dotted ancestor: `a.b.c`, `a.b`, `a`.
fn ancestors(module: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(module), |name| {
        name.rsplit_once('.').map(|(parent, _)| parent)
    })
}

impl ImportRedirects {
    /// Whether some writer can change what `import module` yields.
    pub fn redirects(&self, module: &str) -> bool {
        !self.global_writers.is_empty()
            || ancestors(module).any(|name| {
                self.key_writers.iter().any(|(key, _)| &**key == name)
                    || self
                        .bound_writers
                        .iter()
                        .any(|(bound, _)| bound.admits(name))
            })
    }

    /// The canonical providers some writer redirects. The binding flow
    /// treats them as noncanonical (M7).
    pub fn canonical_redirected(&self) -> impl Iterator<Item = &'static str> + '_ {
        CANONICAL_IMPORT_MODULES
            .iter()
            .copied()
            .filter(|name| self.redirects(name))
    }
}

/// The canonical identity a dotted module or member spelling names.
fn spelling_identity(spelling: &str) -> IdentityMask {
    if let Some(identity) = canonical_import_identity(spelling) {
        return identity.mask();
    }
    let Some((owner, member)) = spelling.rsplit_once('.') else {
        return NO_IDENTITIES;
    };
    let Some(owner) = canonical_import_identity(owner) else {
        return NO_IDENTITIES;
    };
    canonical_member_identities(member)
        .iter()
        .filter(|(base, _, _)| *base == owner)
        .fold(NO_IDENTITIES, |mask, (_, identity, _)| {
            mask.union(identity.mask())
        })
}

/// The canonical members a write of `name` on `base` can change.
fn member_write_mask(base: IdentityMask, name: &str) -> MemberMask {
    let mut members = NO_INVALID_MEMBERS;
    for &(owner, guards) in canonical_member_writes(name)
        .iter()
        .chain(CANONICAL_WILDCARD_WRITES)
    {
        if base.intersects(owner.mask()) {
            for guard in guards {
                members |= guard.mask();
            }
        }
    }
    members
}

/// The canonical members a summarized write can change. `module` is the
/// receiver's dotted spelling (`None`: a computed `sys.modules` key);
/// `name` is `None` when computed.
pub fn canonical_member_writes_of(module: Option<&str>, name: Option<&str>) -> MemberMask {
    let base = module.map_or(ANY_CANONICAL_MODULE_IDENTITY, spelling_identity);
    if base.is_empty() {
        return NO_INVALID_MEMBERS;
    }
    match name {
        // A computed name writes some member of the receiver: only the
        // owners the receiver names (every owner for a computed module).
        None => CANONICAL_OWNER_WRITES
            .iter()
            .filter(|(owner, _)| base.intersects(owner.mask()))
            .fold(NO_INVALID_MEMBERS, |members, (_, guards)| members | *guards),
        Some(name) => member_write_mask(base, name),
    }
}

/// A `sys.modules` entry redirects only acquisitions of its provider.
fn import_binding_mask(row: &WriteRow) -> MemberMask {
    let canonical = match (&row.name, &row.key_bound) {
        (_, Some(bound)) => CANONICAL_IMPORT_MODULES
            .iter()
            .any(|name| bound.admits(name)),
        (Some(name), None) => canonical_import_identity(name).is_some(),
        (None, None) => true,
    };
    if canonical {
        PythonMember::IMPORT_HOOKS.mask()
    } else {
        NO_INVALID_MEMBERS
    }
}

/// One module's namespace premise over the closed graph. `foreign_writes`
/// lists the names code outside the module writes into its namespace;
/// `None` when a written name is computed. The writer fields name the first
/// site that may perform each identity-sensitive write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamespacePremise {
    pub foreign_writes: Option<Vec<Box<str>>>,
    /// The first site that writes a computed name into this module's
    /// namespace when `foreign_writes` is `None`.
    pub foreign_writer: Option<Writer>,
    pub member_writes: MemberMask,
    pub entry_member_writes: MemberMask,
    pub noncanonical_imports: Vec<String>,
    pub opaque_activation_sources: Option<Vec<SourceKey>>,
    pub namespace_reflected: bool,
    pub code_rebinding: bool,
    /// Classes of this module on which reached code may store a name that
    /// class creation selects.
    pub replaced_hooks: Vec<SourceKey>,
    /// Names stored through an escaped value of this module, each with its
    /// first writer, sorted by name.
    pub escape_writes: Vec<(Box<str>, Site)>,
    pub instance_class_writer: Option<Writer>,
    pub frame_locals_writer: Option<Writer>,
    pub cell_writer: Option<Writer>,
}

impl NamespacePremise {
    /// Widen only within a revision. A writer exposed by a weakened
    /// assumption must stay visible even if a later scan loses its witness.
    /// A fresh revision starts from its source inputs again.
    pub fn admit(&mut self, incoming: Self) -> bool {
        fn union<T: Ord>(held: &mut Vec<T>, incoming: Vec<T>) -> bool {
            if incoming.is_empty() {
                return false;
            }
            // An external seed is a sequence. Its length is not the
            // cardinality of its set until duplicates have been removed.
            held.sort_unstable();
            held.dedup();
            let size = held.len();
            held.extend(incoming);
            held.sort_unstable();
            held.dedup();
            held.len() != size
        }
        fn open<T: Ord>(held: &mut Option<Vec<T>>, incoming: Option<Vec<T>>) -> bool {
            if let Some(names) = held {
                if let Some(more) = incoming {
                    return union(names, more);
                }
                *held = None;
                return true;
            }
            false
        }
        // Writer locations and visibility are publication facts. They do
        // not change the transfer and therefore cannot trigger a rescan.
        self.namespace_reflected |= incoming.namespace_reflected;
        self.foreign_writer = self.foreign_writer.take().or(incoming.foreign_writer);
        self.instance_class_writer = self
            .instance_class_writer
            .take()
            .or(incoming.instance_class_writer);
        self.cell_writer = self.cell_writer.take().or(incoming.cell_writer);
        // The site of a frame-locals writer is a publication fact. Its
        // existence opens every class body a callback runs under.
        let frame_locals =
            self.frame_locals_writer.is_none() && incoming.frame_locals_writer.is_some();
        self.frame_locals_writer = self
            .frame_locals_writer
            .take()
            .or(incoming.frame_locals_writer);
        if !incoming.escape_writes.is_empty() {
            self.escape_writes.extend(incoming.escape_writes);
            self.escape_writes.sort_unstable();
            self.escape_writes.dedup_by(|a, b| a.0 == b.0);
        }
        let mut changed = !self.member_writes.contains(incoming.member_writes)
            || !self
                .entry_member_writes
                .contains(incoming.entry_member_writes)
            || (!self.code_rebinding && incoming.code_rebinding)
            || frame_locals;
        self.member_writes |= incoming.member_writes;
        self.entry_member_writes |= incoming.entry_member_writes;
        self.code_rebinding |= incoming.code_rebinding;
        changed |= open(&mut self.foreign_writes, incoming.foreign_writes);
        changed |= union(
            &mut self.noncanonical_imports,
            incoming.noncanonical_imports,
        );
        changed |= union(&mut self.replaced_hooks, incoming.replaced_hooks);
        changed |= open(
            &mut self.opaque_activation_sources,
            incoming.opaque_activation_sources,
        );
        changed
    }
}

/// The per-module inputs of a premise that are not graph writes.
pub struct PremiseInputs<'a> {
    /// The package's child modules, whose imports bind names in it.
    pub children: &'a BTreeSet<Box<str>>,
    pub noncanonical_imports: &'a BTreeSet<Box<str>>,
    pub opaque_activation_sources: Option<Vec<SourceKey>>,
    pub replaced_hooks: Vec<SourceKey>,
    /// A native extension's C code can perform any write.
    pub native_code: bool,
}

/// The joined writes of every reached writer, keyed by the resolved target
/// module `K`.
#[derive(Clone, Debug)]
pub struct GraphWrites<K> {
    /// Target -> names written into it; `None` when a name is computed.
    by_target: BTreeMap<K, Option<BTreeSet<Box<str>>>>,
    /// Names written into a namespace a computed `sys.modules` key reaches.
    any_module: Option<BTreeSet<Box<str>>>,
    members: MemberMask,
    /// Targets whose namespace mapping a reflection reaches; `None` when one
    /// reaches any module's.
    reflected: Option<BTreeSet<K>>,
    code_rebinding: bool,
    member_stores: BTreeMap<Box<str>, Site>,
    local_definition_stores: BTreeMap<Box<str>, Site>,
    computed_member_writes: BTreeMap<IdentityWrite, Site>,
    /// A member store on an unresolved receiver may name a creation hook.
    stores_creation_hook: bool,
    /// Targets whose module value escapes; `None` when an unknown one does.
    escaped: Option<BTreeSet<K>>,
    frame_locals: Option<Site>,
    redirects: ImportRedirects,
    /// The first row that writes a computed name into each target.
    target_writers: BTreeMap<K, Site>,
    /// The first row that writes a computed name through a computed
    /// `sys.modules` key or reflection.
    any_module_writer: Option<Site>,
    /// Rows named from a finite string set, with their writer, joined by
    /// name until `settle` finds the graph voids their premises (HF-1306).
    conditional: Vec<(Box<str>, K, WriteRow)>,
}

impl<K> Default for GraphWrites<K> {
    fn default() -> Self {
        Self {
            by_target: BTreeMap::new(),
            any_module: Some(BTreeSet::new()),
            members: NO_INVALID_MEMBERS,
            reflected: Some(BTreeSet::new()),
            code_rebinding: false,
            member_stores: BTreeMap::new(),
            local_definition_stores: BTreeMap::new(),
            computed_member_writes: BTreeMap::new(),
            stores_creation_hook: false,
            escaped: Some(BTreeSet::new()),
            frame_locals: None,
            redirects: ImportRedirects::default(),
            target_writers: BTreeMap::new(),
            any_module_writer: None,
            conditional: Vec::new(),
        }
    }
}

/// Keep the first site by (module, line).
fn keep_first<N: Ord>(sites: &mut BTreeMap<N, Site>, name: N, site: Site) {
    match sites.get(&name) {
        Some(known) if *known <= site => {}
        _ => {
            sites.insert(name, site);
        }
    }
}

impl<K: Ord + Clone> GraphWrites<K> {
    pub fn redirects(&self) -> &ImportRedirects {
        &self.redirects
    }

    /// Join one reached row of `writer` (its name and resolved target).
    /// `resolve` maps a dotted spelling to an admitted module, if any.
    pub fn add(&mut self, writer: (&str, &K), row: &WriteRow, resolve: impl Fn(&str) -> Option<K>) {
        let site = Site {
            module: writer.0.into(),
            line: row.line,
        };
        let import_writer = |construct: String| ImportWriter {
            site: site.to_string(),
            construct,
        };
        if row.name_premises.is_some() {
            self.conditional
                .push((writer.0.into(), writer.1.clone(), row.clone()));
        }
        let name = row.name.as_deref();
        let module = row.module.as_deref();
        let redirects = &mut self.redirects;
        match row.construct {
            WriteConstruct::Attribute
            | WriteConstruct::Setattr
            | WriteConstruct::Namespace
            | WriteConstruct::Forward { .. }
                if name.is_none_or(|name| IMPORT_SPEC_ATTRIBUTES.contains(&name)) =>
            {
                redirects.spec_writers.insert(
                    (
                        module.map(Into::into),
                        import_writer(format!(
                            "{} store of {}",
                            row.construct.name(),
                            name.unwrap_or("a name")
                        )),
                    ),
                    SpecEffect::Unknown,
                );
            }
            WriteConstruct::MemberStore if name == Some(IMPORT_SPEC_INITIALIZING) => {
                let key = (
                    None,
                    import_writer(format!("a {IMPORT_SPEC_INITIALIZING} store")),
                );
                // Distinct writes may share a source line. One unknown
                // value suffices to lose the proof for that location.
                if row.stores_boolean {
                    redirects
                        .spec_writers
                        .entry(key)
                        .or_insert(SpecEffect::InitializationFlag);
                } else {
                    redirects.spec_writers.insert(key, SpecEffect::Unknown);
                }
            }
            WriteConstruct::MemberStore
                if name.is_some_and(|name| IMPORT_SPEC_ATTRIBUTES.contains(&name)) =>
            {
                redirects.spec_member_stores.insert(import_writer(format!(
                    "a store of {}",
                    name.unwrap_or_default()
                )));
            }
            _ => {}
        }
        match row.construct {
            WriteConstruct::ModuleEscape => {
                if let Some(escaped) = &mut redirects.escaped {
                    match module {
                        Some(module) => {
                            escaped.insert(module.into());
                        }
                        None => redirects.escaped = None,
                    }
                }
            }
            WriteConstruct::OwnModuleEscape => {
                if let Some(escaped) = &mut redirects.escaped {
                    escaped.insert(writer.0.into());
                }
            }
            _ => {}
        }
        match row.construct {
            WriteConstruct::GuardedImport => {
                let key = match (&row.key_bound, module) {
                    (Some(bound), _) => ImportKey::Bound(bound.clone()),
                    (None, Some(module)) => ImportKey::Name(module.into()),
                    (None, None) => ImportKey::Unbounded,
                };
                redirects.guarded.insert((
                    key,
                    import_writer("an import under a swallowing handler".into()),
                    row.initialized.clone(),
                ));
            }
            WriteConstruct::FrameLocals => {
                if self.frame_locals.as_ref().is_none_or(|known| site < *known) {
                    self.frame_locals = Some(site);
                }
            }
            WriteConstruct::ComputedMemberStore => {
                self.stores_creation_hook = true;
                for identity in IdentityWrite::ALL {
                    if row
                        .key_bound
                        .as_ref()
                        .is_none_or(|bound| bound.admits(identity.attribute()))
                    {
                        keep_first(&mut self.computed_member_writes, identity, site.clone());
                    }
                }
            }
            WriteConstruct::MemberStore => {
                if let Some(name) = name {
                    self.stores_creation_hook |=
                        crate::closed_world::transfer::is_creation_hook(name);
                    keep_first(&mut self.member_stores, name.into(), site);
                }
            }
            WriteConstruct::LocalDefinitionStore => {
                if let Some(name) = name {
                    keep_first(&mut self.local_definition_stores, name.into(), site);
                }
            }
            WriteConstruct::ModuleEscape | WriteConstruct::OwnModuleEscape => {
                let target = match (row.construct, module) {
                    (WriteConstruct::OwnModuleEscape, _) => Some(writer.1.clone()),
                    (_, Some(module)) => match resolve(module) {
                        Some(target) => Some(target),
                        None => return,
                    },
                    _ => None,
                };
                match (&mut self.escaped, target) {
                    (Some(escaped), Some(target)) => {
                        escaped.insert(target);
                    }
                    (escaped, None) => {
                        *escaped = None;
                    }
                    (None, Some(_)) => {}
                }
            }
            WriteConstruct::Code => self.code_rebinding = true,
            WriteConstruct::Reflection => match module {
                None => {
                    self.reflected = None;
                }
                Some(module) => {
                    if let (Some(reflected), Some(target)) = (&mut self.reflected, resolve(module))
                    {
                        reflected.insert(target);
                    }
                }
            },
            WriteConstruct::ImportBinding => {
                self.members |= import_binding_mask(row);
                match (name, &row.key_bound) {
                    (Some(key), _) => {
                        redirects.key_writers.insert((
                            key.into(),
                            import_writer(format!("sys.modules['{key}'] write")),
                        ));
                    }
                    (_, Some(bound)) => {
                        redirects.bound_writers.insert((
                            bound.clone(),
                            import_writer(format!(
                                "sys.modules write of a key '{}'...'{}'",
                                &*bound.prefix, &*bound.suffix
                            )),
                        ));
                    }
                    (None, None) => {
                        redirects.global_writers.insert(import_writer(
                            "sys.modules write of an unbounded key".into(),
                        ));
                    }
                }
            }
            WriteConstruct::Attribute
            | WriteConstruct::Setattr
            | WriteConstruct::Namespace
            | WriteConstruct::Forward { .. }
            | WriteConstruct::ImportHooks => {
                let written = canonical_member_writes_of(module, name);
                self.members |= written;
                let import_state = PythonMember::SYS_MODULES.mask()
                    | PythonMember::IMPORT_HOOKS.mask()
                    | PythonMember::BUILTINS_IMPORT.mask();
                if written.intersects(import_state) {
                    let member_writer = import_writer(format!(
                        "write of {}.{}",
                        module.unwrap_or("None"),
                        name.unwrap_or("None")
                    ));
                    if written.intersects(PythonMember::BUILTINS_IMPORT.mask()) {
                        redirects.import_hook_writers.insert(member_writer.clone());
                    }
                    redirects.global_writers.insert(member_writer);
                }
                let Some(module) = module else {
                    match (&mut self.any_module, name) {
                        (Some(names), Some(name)) => {
                            names.insert(name.into());
                        }
                        (any_module, _) => {
                            *any_module = None;
                            if self
                                .any_module_writer
                                .as_ref()
                                .is_none_or(|known| site < *known)
                            {
                                self.any_module_writer = Some(site);
                            }
                        }
                    }
                    return;
                };
                // Not an admitted module: an attribute of some object, or a
                // module outside this graph's sources.
                let Some(target) = resolve(module) else {
                    return;
                };
                let names = self
                    .by_target
                    .entry(target.clone())
                    .or_insert_with(|| Some(BTreeSet::new()));
                match (names, name) {
                    (Some(names), Some(name)) => {
                        names.insert(name.into());
                    }
                    (names, _) => {
                        *names = None;
                        keep_first(&mut self.target_writers, target, site);
                    }
                }
            }
        }
    }

    /// Join, as computed names, the set-named rows whose premises the
    /// graph voids, to a fixpoint. The join is monotone: a named write is
    /// part of the same row's computed-name write, so nothing is retracted.
    /// Call after the last `add` and before any read. Returns the premises
    /// the graph voided, so a reader of the unsettled rows reads a voided
    /// set's name as computed.
    pub fn settle(
        &mut self,
        native_code: bool,
        resolve: impl Fn(&str) -> Option<K>,
    ) -> BTreeSet<crate::string_set::SetPremises> {
        let mut voided_premises = BTreeSet::new();
        loop {
            let (voided, held): (Vec<_>, Vec<_>) = std::mem::take(&mut self.conditional)
                .into_iter()
                .partition(|(_, _, row)| {
                    row.name_premises
                        .as_ref()
                        .is_some_and(|premises| self.voids(premises, native_code))
                });
            self.conditional = held;
            if voided.is_empty() {
                return voided_premises;
            }
            for (writer, key, row) in voided {
                voided_premises.extend(row.name_premises.clone());
                let widened = WriteRow {
                    name: None,
                    name_premises: None,
                    construct: match row.construct {
                        WriteConstruct::MemberStore | WriteConstruct::LocalDefinitionStore => {
                            WriteConstruct::ComputedMemberStore
                        }
                        construct => construct,
                    },
                    ..row
                };
                self.add((&writer, &key), &widened, &resolve);
            }
        }
    }

    /// Whether the graph voids a finite string set's premises. A set that
    /// reads a local holds only while no frame-locals writer exists (the
    /// predicate `premise` gives `escape_writes`). A builtin the set calls
    /// holds only while no write reaches it: neither `builtins` nor any module
    /// namespace, which could shadow it, may receive that name.
    fn voids(&self, premises: &crate::string_set::SetPremises, native_code: bool) -> bool {
        if premises.local && (self.frame_locals.is_some() || native_code) {
            return true;
        }
        premises.builtins.iter().any(|&name| {
            self.members
                .intersects(canonical_member_writes_of(Some("builtins"), Some(name)))
                || self
                    .any_module
                    .as_ref()
                    .is_none_or(|names| names.contains(name))
                || self
                    .by_target
                    .values()
                    .any(|names| names.as_ref().is_none_or(|names| names.contains(name)))
        })
    }

    /// Whether a reached member store on a receiver the summary cannot name
    /// may replace a name that class creation selects.
    pub fn stores_creation_hook(&self, native_code: bool) -> bool {
        self.stores_creation_hook || native_code
    }

    /// The premise of `target`, a module the graph admitted.
    pub fn premise(&self, target: &K, inputs: PremiseInputs<'_>) -> NamespacePremise {
        let native = inputs.native_code.then_some(Writer::NativeExtension);
        let site = |site: Option<&Site>| site.cloned().map(Writer::Site);
        let frame_locals_writer = site(self.frame_locals.as_ref()).or(native.clone());
        let escapes = self
            .escaped
            .as_ref()
            .is_none_or(|escaped| escaped.contains(target));
        let mut escape_writes = BTreeMap::new();
        if escapes {
            if frame_locals_writer.is_some() {
                escape_writes.extend(
                    self.local_definition_stores
                        .iter()
                        .map(|(name, site)| (name.clone(), site.clone())),
                );
            }
            escape_writes.extend(
                self.member_stores
                    .iter()
                    .map(|(name, site)| (name.clone(), site.clone())),
            );
        }
        let foreign_writer = [
            self.target_writers.get(target),
            self.any_module_writer.as_ref(),
        ]
        .into_iter()
        .flatten()
        .min()
        .cloned()
        .map(Writer::Site);
        let foreign_writes = match (self.by_target.get(target), &self.any_module) {
            (Some(None), _) | (_, None) => None,
            (named, Some(any_module)) => {
                let mut names: BTreeSet<Box<str>> = inputs.children.clone();
                names.extend(named.into_iter().flatten().flatten().cloned());
                names.extend(any_module.iter().cloned());
                names.extend(escape_writes.keys().cloned());
                Some(names.into_iter().collect())
            }
        };
        let mut noncanonical = inputs.noncanonical_imports.clone();
        noncanonical.extend(self.redirects.canonical_redirected().map(Into::into));
        let stored = |identity: IdentityWrite| {
            site(self.member_stores.get(identity.attribute()))
                .or_else(|| site(self.computed_member_writes.get(&identity)))
        };
        NamespacePremise {
            foreign_writer: foreign_writes.is_none().then_some(foreign_writer).flatten(),
            foreign_writes,
            member_writes: self.members,
            entry_member_writes: self.members,
            noncanonical_imports: noncanonical.into_iter().map(Into::into).collect(),
            opaque_activation_sources: inputs.opaque_activation_sources,
            namespace_reflected: self
                .reflected
                .as_ref()
                .is_none_or(|reflected| reflected.contains(target)),
            code_rebinding: self.code_rebinding || inputs.native_code,
            replaced_hooks: inputs.replaced_hooks,
            escape_writes: escape_writes.into_iter().collect(),
            instance_class_writer: stored(IdentityWrite::InstanceClass).or(native.clone()),
            cell_writer: stored(IdentityWrite::CellContents)
                .or_else(|| site(self.frame_locals.as_ref()))
                .or(native),
            frame_locals_writer,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::canonical_member_writes_of;
    use molt_python_identity::PythonMember;

    /// A computed-name write changes only members of the receiver it names:
    /// a write on `sys` cannot rebind `builtins.__import__`, while a write
    /// on `builtins` or on a computed module can.
    #[test]
    fn computed_name_writes_only_the_receivers_members() {
        let import = PythonMember::BUILTINS_IMPORT.mask();
        assert!(!canonical_member_writes_of(Some("sys"), None).intersects(import));
        assert!(!canonical_member_writes_of(Some("builtins.classmethod"), None).intersects(import));
        assert!(canonical_member_writes_of(Some("builtins"), None).intersects(import));
        assert!(canonical_member_writes_of(None, None).intersects(import));
    }
}
