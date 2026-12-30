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

/// Only a finite set of writes can justify a per-name decision. Escaped
/// writes are a subset of those names, with sites for diagnostics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ForeignWrites {
    Named {
        names: Vec<Box<str>>,
        escaped: Vec<(Box<str>, Site)>,
    },
    /// Caller-owned text starts open with no source site.
    Open(Option<Site>),
}

impl ForeignWrites {
    pub fn names(&self) -> Option<&[Box<str>]> {
        match self {
            Self::Named { names, .. } => Some(names),
            Self::Open(_) => None,
        }
    }
}

/// One module's namespace premise over the closed graph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamespacePremise {
    pub foreign_writes: ForeignWrites,
    pub member_writes: MemberMask,
    pub entry_member_writes: MemberMask,
    pub noncanonical_imports: Vec<String>,
    pub opaque_activation_sources: Option<Vec<SourceKey>>,
    pub namespace_reflected: bool,
    pub code_rebinding: bool,
    /// Classes of this module on which reached code may store a name that
    /// class creation selects.
    pub replaced_hooks: Vec<SourceKey>,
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
        let mut changed = !self.member_writes.contains(incoming.member_writes)
            || !self
                .entry_member_writes
                .contains(incoming.entry_member_writes)
            || (!self.code_rebinding && incoming.code_rebinding)
            || frame_locals;
        self.member_writes |= incoming.member_writes;
        self.entry_member_writes |= incoming.entry_member_writes;
        self.code_rebinding |= incoming.code_rebinding;
        use ForeignWrites::{Named, Open};
        match (&mut self.foreign_writes, incoming.foreign_writes) {
            (
                Named { names, escaped },
                Named {
                    names: more,
                    escaped: rows,
                },
            ) => {
                changed |= union(names, more);
                if !rows.is_empty() {
                    escaped.extend(rows);
                    escaped.sort_unstable();
                    escaped.dedup_by(|a, b| a.0 == b.0);
                }
            }
            (held @ Named { .. }, incoming @ Open(_)) => {
                *held = incoming;
                changed = true;
            }
            (Open(site @ None), Open(first)) => *site = first,
            (Open(_), _) => {}
        }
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

/// A computed key subsumes every named store. Only another computed key
/// can change the witness. Traversal order must not choose the diagnostic.
#[derive(Clone, Debug)]
enum TargetWrites {
    Named(BTreeSet<Box<str>>),
    Computed(Site),
}

impl Default for TargetWrites {
    fn default() -> Self {
        Self::Named(BTreeSet::new())
    }
}

impl TargetWrites {
    fn record(&mut self, name: Option<&str>, site: Site) {
        match (self, name) {
            (Self::Named(names), Some(name)) => {
                names.insert(name.into());
            }
            (Self::Computed(_), Some(_)) => {}
            (Self::Computed(first), None) if *first <= site => {}
            (target, None) => *target = Self::Computed(site),
        }
    }

    fn may_write(&self, name: &str) -> bool {
        match self {
            Self::Named(names) => names.contains(name),
            Self::Computed(_) => true,
        }
    }
}

/// The joined writes of every reached writer, keyed by the resolved target
/// module `K`.
#[derive(Clone, Debug)]
pub struct GraphWrites<K> {
    by_target: BTreeMap<K, TargetWrites>,
    /// Names written into a namespace a computed `sys.modules` key reaches.
    any_module: TargetWrites,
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
    /// Rows named from a finite string set, with their writer, joined by
    /// name until `settle` finds the graph voids their premises (HF-1306).
    conditional: Vec<(Box<str>, K, WriteRow)>,
}

impl<K> Default for GraphWrites<K> {
    fn default() -> Self {
        Self {
            by_target: BTreeMap::new(),
            any_module: TargetWrites::default(),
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
                match module {
                    None => self.any_module.record(name, site),
                    Some(module) => {
                        // Only an admitted module can have a target premise.
                        if let Some(target) = resolve(module) {
                            self.by_target.entry(target).or_default().record(name, site);
                        }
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
    /// predicate used by `premise` for escaped writes). A builtin the set calls
    /// holds only while no write reaches it: neither `builtins` nor any module
    /// namespace, which could shadow it, may receive that name.
    fn voids(&self, premises: &crate::string_set::SetPremises, native_code: bool) -> bool {
        if premises.local && (self.frame_locals.is_some() || native_code) {
            return true;
        }
        premises.builtins.iter().any(|&name| {
            self.members
                .intersects(canonical_member_writes_of(Some("builtins"), Some(name)))
                || self.any_module.may_write(name)
                || self.by_target.values().any(|writes| writes.may_write(name))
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
        let foreign_writes = match (self.by_target.get(target), &self.any_module) {
            (Some(TargetWrites::Computed(a)), TargetWrites::Computed(b)) => {
                ForeignWrites::Open(Some(a.min(b).clone()))
            }
            (Some(TargetWrites::Computed(site)), _) | (_, TargetWrites::Computed(site)) => {
                ForeignWrites::Open(Some(site.clone()))
            }
            (named, TargetWrites::Named(any)) => {
                let mut names = inputs.children.clone();
                if let Some(TargetWrites::Named(local)) = named {
                    names.extend(local.iter().cloned());
                }
                names.extend(any.iter().cloned());
                let escaped = if self.escaped.as_ref().is_none_or(|set| set.contains(target)) {
                    // Ordinary stores take precedence over a possible frame-local
                    // store of the same name. Both maps are already ordered.
                    let mut rows = self.member_stores.clone();
                    if frame_locals_writer.is_some() {
                        for (name, site) in &self.local_definition_stores {
                            rows.entry(name.clone()).or_insert_with(|| site.clone());
                        }
                    }
                    names.extend(rows.keys().cloned());
                    rows.into_iter().collect()
                } else {
                    Vec::new()
                };
                ForeignWrites::Named {
                    names: names.into_iter().collect(),
                    escaped,
                }
            }
        };
        let mut noncanonical = inputs.noncanonical_imports.clone();
        noncanonical.extend(self.redirects.canonical_redirected().map(Into::into));
        let stored = |identity: IdentityWrite| {
            site(self.member_stores.get(identity.attribute()))
                .or_else(|| site(self.computed_member_writes.get(&identity)))
        };
        NamespacePremise {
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

    fn writes<'a>(rows: impl IntoIterator<Item = (&'a str, &'a str)>) -> super::NamespacePremise {
        use crate::TargetMinor;
        use crate::closed_world::program::ProgramSource;
        use crate::namespace_summary::namespace_summary;
        let mut graph = super::GraphWrites::default();
        for (module, text) in rows {
            let source = ProgramSource::parse(text, TargetMinor::Py315).unwrap();
            let summary = namespace_summary(source.tree(), None, TargetMinor::Py315);
            for row in &summary.foreign_writes {
                graph.add((module, &module), row, |module| {
                    (module == "value").then_some("value")
                });
            }
        }
        graph.premise(
            &"value",
            super::PremiseInputs {
                children: &Default::default(),
                noncanonical_imports: &Default::default(),
                opaque_activation_sources: None,
                replaced_hooks: Vec::new(),
                native_code: false,
            },
        )
    }

    #[test]
    fn named_store_cannot_claim_the_computed_writer() {
        for receiver in ["value", "sys.modules[key]"] {
            let computed = format!("import sys, value\nsetattr({receiver}, name, 0)\n");
            let named = format!("import sys, value\nsetattr({receiver}, 'known', 0)\n");
            let a = ("a", named.as_str());
            let z = ("z", computed.as_str());
            for order in [[z, a], [a, z]] {
                let super::ForeignWrites::Open(Some(site)) = writes(order).foreign_writes else {
                    panic!("missing computed writer for {receiver}");
                };
                assert_eq!(site.to_string(), "z:2", "{receiver}");
            }
        }
    }

    #[test]
    fn opening_a_module_replaces_the_named_escape_proof_for_this_revision() {
        use super::ForeignWrites;
        let named = || writes([("client", "import value\ncall(value)\nobj.useful = 1\n")]);
        let computed = || writes([("other", "import value\nsetattr(value, name, 0)\n")]);
        let mut held = named();
        let ForeignWrites::Named { names, escaped } = &held.foreign_writes else {
            panic!("expected a finite writer");
        };
        assert!(names.iter().any(|name| name.as_ref() == "useful"));
        assert_eq!(escaped[0].0.as_ref(), "useful");
        assert_eq!(escaped[0].1.to_string(), "client:3");
        assert!(held.admit(computed()));
        assert!(!held.admit(named()));
        assert_eq!(held.foreign_writes, computed().foreign_writes);
        // A caller may own the namespace before any source supplies a site.
        let mut caller = held;
        caller.foreign_writes = ForeignWrites::Open(None);
        assert!(!caller.admit(computed()));
        assert_eq!(caller.foreign_writes, computed().foreign_writes);
        assert!(named().foreign_writes.names().is_some());
    }
}
