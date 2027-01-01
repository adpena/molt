//! The bound image: what one closed solve hands to every later stage.
//!
//! Both projections consume a completed solver. No later stage holds a solver table,
//! a solver value number or a spelling: a module is its place among the
//! module names in sorted order, a body is its place in the module's extent,
//! and a site is one operation of the extent. The ids are dense and belong
//! to one image: a store keys a module by its name and the digest of its
//! source, never by an id. The node of the shared syntax tree joins a body
//! or a site with the fragment that the front end lowered from the same tree.
//!
//! One function, [`Image::read`], answers what code generation asks about a
//! site. A site reads an answer, never a set, so a set that grows without a
//! change of the answer changes nothing downstream.
//!
//! A site of the source makes one object here, and a loop can run the site
//! many times. So one member proves one body or one type. It never proves
//! one run-time object.

use std::sync::Arc;

pub use super::effects::AbsenceWalk;
use super::{Kind, Solver, SourceId};
use crate::closed_world::program::ProgramSource;
use crate::flow::extent::Op;
use crate::flow::{NONE, Names, STAR};
use crate::tree::NodeId;
#[cfg(test)]
use crate::value::Scalar;

/// A module of the image: its place among the module names in sorted order.
/// The order in which the solve loaded the modules is the order of a
/// worklist, so it names nothing ([`Image::loaded`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModuleId(pub u32);

/// A body: ordinal 0 is the module body, ordinal `n + 1` is function `n` of
/// the module's extent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BodyId {
    pub module: ModuleId,
    pub ordinal: u32,
}

/// A class statement of a module's extent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ClassId {
    pub module: ModuleId,
    pub ordinal: u32,
}

/// A name of the image. The text is for a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NameId(pub u32);

/// A global of a module.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CellId {
    pub module: ModuleId,
    pub name: NameId,
}

/// One operation of a module's extent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SiteId {
    pub module: ModuleId,
    pub op: u32,
}

/// What a site refers to in the source, and the operand its answer is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Reference {
    /// A read of a global: the value it gives.
    Global,
    /// A read of an attribute: the receiver.
    Attribute,
    /// A call: the callee.
    Call,
    /// An import: the module or the member it gives.
    Import,
}

pub const REFERENCES: [Reference; 4] = [
    Reference::Global,
    Reference::Attribute,
    Reference::Call,
    Reference::Import,
];

/// The one thing that every member of a site's set is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Module(ModuleId),
    /// A function, or a method bound to any receiver: the code is this body.
    Body(BodyId),
    Class(ClassId),
    /// An instance of this class.
    Instance(ClassId),
}

/// What a site reads. Each answer changes only when the site must change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// No object arrives: the site does not run, or it raises.
    Nothing,
    /// Every member is this.
    One(Target),
    /// More than one target, and each member is a target.
    Many,
    /// Known members, and one of them is no target: a constant, a container
    /// or a native object.
    Value,
    /// Unseen code can supply the value.
    Open,
}

pub const ANSWERS: usize = 5;

impl Answer {
    pub fn column(self) -> usize {
        match self {
            Answer::Nothing => 0,
            Answer::One(_) => 1,
            Answer::Many => 2,
            Answer::Value => 3,
            Answer::Open => 4,
        }
    }
}

/// Why the image cannot list the module names at this operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportCause {
    /// The operation can dispatch on an unseen object.
    Open,
    /// The operation can run native code without an effect summary.
    Native,
    Export,
    Target,
    Anchor,
}
/// A concrete import always needs a source witness. Potential dispatch
/// effects can be counted without retaining a row per site.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportSites {
    Required,
    All,
}

impl ImportCause {
    pub fn requires_name(self) -> bool {
        match self {
            Self::Open | Self::Native => false,
            Self::Export | Self::Target | Self::Anchor => true,
        }
    }

    pub(super) const ALL: [Self; 5] = [
        Self::Open,
        Self::Native,
        Self::Export,
        Self::Target,
        Self::Anchor,
    ];
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct UnlistableImport {
    /// No source site for a root of the embedding environment.
    pub site: Option<SiteId>,
    pub cause: ImportCause,
}

/// An import that finds no module: one row for each name and operation.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct AbsentImport {
    /// The module that the error names: the first absent one of the path.
    pub name: Box<str>,
    /// The operation that asks. `None`: a root or the runtime asks.
    pub site: Option<SiteId>,
}

/// An explicit program root is required even where a guest import of
/// the same name could be caught.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RootRefusal {
    Absent,
    Invalid,
    Excluded,
    Namespace,
}

/// Publication requires a completed solve over one admitted provider
/// revision. A guest import error is distinct from a failed source read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImageRefusal {
    Unfinished,
    /// The caller attempted to change the request after solving began.
    Extended,
    ConflictingProvider(Box<str>),
    ConflictingMember {
        owner: Box<str>,
        name: Box<str>,
    },
    MissingRoot(Box<str>, RootRefusal),
    SourceFailure {
        module: Box<str>,
        reason: Box<str>,
    },
    Bottom(super::Bottom),
    /// The tables of the solve need more memory than there is.
    Exhausted(crate::flow::room::Exhausted),
}

struct Body {
    node: Option<NodeId>,
    live: bool,
}

struct Provider {
    name: Box<str>,
    /// `None`: a namespace package.
    source: Option<Arc<ProgramSource>>,
    /// The search's own id of the source.
    id: Option<SourceId>,
    /// After the start, something asked for the module by its name.
    asked: bool,
    /// Move the operation locations out of the extent for import diagnostics.
    nodes: Vec<NodeId>,
}

struct Module {
    /// Unseen code holds the namespace: every global has an unseen writer.
    held: bool,
    /// A store with a key that is not one known text reached the namespace
    /// while the solver ran. `foreign` can lack its site: the receiver of a
    /// store can lose a held object when it becomes open.
    rest: bool,
    bodies: Vec<Body>,
    /// The first region of each function, sorted, with its body ordinal.
    starts: Vec<(u32, u32)>,
    /// The region bounds of the extent, as operation indexes.
    regions: Vec<u32>,
    /// Each live reference, sorted by operation, with the global it names.
    sites: Vec<(u32, Reference, Answer, u32)>,
    /// `(name, operation)` of each live store of the module's code to one of
    /// its own globals, sorted.
    writers: Vec<(u32, u32)>,
    /// `(name, writer)` of each live store from any code through an
    /// attribute of the module object or through its namespace mapping,
    /// sorted. The name is `NONE` when the key is not one known text.
    foreign: Vec<(u32, SiteId)>,
}

/// Site answers, scope writers and body reachability are consumed together.
/// An image without this projection has no read or specialization API.
pub struct Bindings {
    modules: Vec<Module>,
    names: Names,
    /// Runtime import obligations, sorted by native and requested name.
    native_imports: Vec<(u32, u32)>,
    /// Stores through the globals of an unknown frame: each writes every
    /// module.
    every: usize,
    /// The module in which each global read continues.
    builtins: Option<ModuleId>,
    /// Live stores of seen code whose receiver can be an object that unseen
    /// code made or gave back. No row of a module names them.
    open_stores: usize,
}

/// Code that loads globals dynamically needs the providers and all import
/// obligations, but cannot specialize a call from an unexamined site.
pub struct ProvidersOnly;

/// Both consumers use the same module IDs and the same publication checks.
pub struct Image<F = Bindings> {
    providers: Vec<Provider>,
    facts: F,
    loaded: Vec<ModuleId>,
    /// The imports of modules that have no source here: a native module, or
    /// a missing one. Sorted, without repeats.
    absent: Vec<AbsentImport>,
    absence_walk: AbsenceWalk,
    /// Modules whose source does not parse: the import raises.
    invalid: Vec<Box<str>>,
    /// Modules that the search kept out for each use that asked.
    excluded: Vec<Box<str>>,
    /// Those of them that have no rule in the solve: unseen code. Sorted.
    open_natives: Vec<Box<str>>,
    unlistable: Vec<UnlistableImport>,
    import_counts: [usize; ImportCause::ALL.len()],
}

impl Solver<'_> {
    /// End the solve and give the bound image. A solve that a limit ended
    /// gives a refusal.
    pub fn seal(self) -> Result<Image, ImageRefusal> {
        self.seal_with(ImportSites::All, Self::bindings)
    }

    /// Seal the provider graph without expanding the solved value sets.
    pub fn seal_providers(self, sites: ImportSites) -> Result<Image<ProvidersOnly>, ImageRefusal> {
        self.seal_with(sites, |_, _, _| ProvidersOnly)
    }

    fn seal_with<F>(
        mut self,
        sites: ImportSites,
        project: impl FnOnce(&mut Self, &[u32], &[u32]) -> F,
    ) -> Result<Image<F>, ImageRefusal> {
        use super::Completion;
        match self.completion {
            Completion::Fresh | Completion::Running => return Err(ImageRefusal::Unfinished),
            Completion::Extended => return Err(ImageRefusal::Extended),
            Completion::ConflictingMember(owner, name) => {
                return Err(ImageRefusal::ConflictingMember {
                    owner: self.names.text(owner).into(),
                    name: self.names.text(name).into(),
                });
            }
            Completion::ConflictingProvider(name) => {
                return Err(ImageRefusal::ConflictingProvider(
                    self.names.text(name).into(),
                ));
            }
            Completion::SourceFailure(name, reason) => {
                return Err(ImageRefusal::SourceFailure {
                    module: self.names.text(name).into(),
                    reason,
                });
            }
            Completion::MissingRoot(name, why) => {
                return Err(ImageRefusal::MissingRoot(self.names.text(name).into(), why));
            }
            Completion::Exhausted(why) => return Err(ImageRefusal::Exhausted(why)),
            Completion::Settled => {}
        }
        if let Some(&site) = self.report.bottom.first() {
            return Err(ImageRefusal::Bottom(site));
        }
        // `rank[m]` is the id of the solver's module `m`.
        let mut order: Vec<u32> = (0..self.modules.len() as u32).collect();
        let name = |module: u32| self.names.text(self.modules[module as usize].name);
        order.sort_unstable_by(|&a, &b| name(a).cmp(name(b)));
        let mut rank = vec![0; order.len()];
        for (id, &module) in order.iter().enumerate() {
            rank[module as usize] = id as u32;
        }
        let rank = rank.as_slice();
        let (asked, absence_walk) = self.effects.absences();
        let mut absent: Vec<_> = asked
            .into_iter()
            .map(|(name, site)| AbsentImport {
                name: self.names.text(name).into(),
                site: site.map(|(index, op)| SiteId {
                    module: ModuleId(rank[index as usize]),
                    op,
                }),
            })
            .collect();
        absent.sort_unstable();
        absent.dedup();
        let mut invalid: Vec<Box<str>> = (self.report.invalid.iter())
            .map(|name| name.as_str().into())
            .collect();
        invalid.sort_unstable();
        invalid.dedup();
        let mut excluded: Vec<Box<str>> = (self.report.excluded.iter())
            .map(|name| name.as_str().into())
            .collect();
        excluded.sort_unstable();
        excluded.dedup();
        let mut open_natives: Vec<Box<str>> = (self.report.unmodelled.iter())
            .map(|&name| self.names.text(name).into())
            .collect();
        open_natives.sort_unstable();
        let mut import_counts = [0; ImportCause::ALL.len()];
        // Emit in UnlistableImport order, without sorting the full trace.
        let unlistable = self
            .effects
            .sites_in(order.iter().copied())
            .filter(|&(_, cause)| {
                import_counts[cause as usize] += 1;
                sites == ImportSites::All || cause.requires_name()
            })
            .map(|(origin, cause)| UnlistableImport {
                site: origin.map(|(index, op)| SiteId {
                    module: ModuleId(rank[index as usize]),
                    op,
                }),
                cause,
            })
            .collect();
        let providers = order
            .iter()
            .map(|&index| {
                let module = &mut self.modules[index as usize];
                // Only temporary transfer frames borrow the extent. The work
                // list is drained, so transfer its location column directly.
                let extent = std::rc::Rc::get_mut(&mut module.extent)
                    .expect("no transfer holds the extent after settlement");
                Provider {
                    name: self.names.text(module.name).into(),
                    id: module.origin.as_ref().map(|&(_, id)| id),
                    source: module.origin.take().map(|(source, _)| source),
                    asked: self.demand.asked(module.name),
                    nodes: std::mem::take(&mut extent.op_nodes),
                }
            })
            .collect();
        Ok(Image {
            providers,
            facts: project(&mut self, &order, rank),
            loaded: rank.iter().copied().map(ModuleId).collect(),
            absent,
            absence_walk,
            invalid,
            excluded,
            open_natives,
            unlistable,
            import_counts,
        })
    }

    fn bindings(&mut self, order: &[u32], rank: &[u32]) -> Bindings {
        let mut members = Vec::new();
        let mut modules = Vec::with_capacity(self.modules.len());
        let mut foreign: Vec<Vec<(u32, SiteId)>> = vec![Vec::new(); self.modules.len()];
        let mut open_stores = 0;
        for (id, &index) in order.iter().enumerate() {
            let module = &self.modules[index as usize];
            let extent = &module.extent;
            let live = |region: u32| self.live[(module.region + region) as usize];
            let mut bodies = vec![Body {
                node: None,
                live: live(0),
            }];
            bodies.extend(extent.functions.iter().map(|function| Body {
                node: Some(function.node),
                live: live(function.region),
            }));
            let mut starts: Vec<(u32, u32)> = extent
                .functions
                .iter()
                .enumerate()
                .map(|(ordinal, function)| (function.region, ordinal as u32 + 1))
                .collect();
            starts.sort_unstable();
            let (mut sites, mut writers) = (Vec::new(), Vec::new());
            for region in 0..extent.regions.len() - 1 {
                if !live(region as u32) {
                    continue;
                }
                for at in extent.regions[region]..extent.regions[region + 1] {
                    let site = SiteId {
                        module: ModuleId(id as u32),
                        op: at,
                    };
                    let objects = |value: u32, members: &mut Vec<u32>| {
                        let value = self.root(module.value + value);
                        self.sets.full(value).members(members);
                    };
                    let read = match extent.ops[at as usize] {
                        Op::Global { name, dst } => Some((Reference::Global, dst, name)),
                        Op::Attribute { object, .. } => Some((Reference::Attribute, object, NONE)),
                        Op::Call { callee, .. } => Some((Reference::Call, callee, NONE)),
                        Op::Import { dst, .. } | Op::ImportFrom { dst, .. } => {
                            Some((Reference::Import, dst, NONE))
                        }
                        Op::SetGlobal { name, .. } => {
                            writers.push((name, at));
                            None
                        }
                        Op::SetAttribute { object, name, .. } => {
                            objects(object, &mut members);
                            open_stores += usize::from(members.contains(&STAR));
                            for &object in &members {
                                if self.kind[object as usize] == Kind::Module {
                                    let target = rank[self.a[object as usize] as usize];
                                    foreign[target as usize].push((name, site));
                                }
                            }
                            None
                        }
                        Op::SetItem { object, key, .. } => {
                            objects(object, &mut members);
                            open_stores += usize::from(members.contains(&STAR));
                            let spaces: Vec<u32> = members
                                .iter()
                                .map(|&object| {
                                    (self.kind[object as usize], self.a[object as usize])
                                })
                                .filter(|&(kind, of)| {
                                    kind == Kind::Space
                                        && of != NONE
                                        && self.kind[of as usize] == Kind::Module
                                })
                                .map(|(_, of)| rank[self.a[of as usize] as usize])
                                .collect();
                            if !spaces.is_empty() {
                                objects(key, &mut members);
                                let name = self.store_name(&members);
                                for target in spaces {
                                    foreign[target as usize].push((name.unwrap_or(NONE), site));
                                }
                            }
                            None
                        }
                        _ => None,
                    };
                    if let Some((reference, value, name)) = read {
                        objects(value, &mut members);
                        sites.push((at, reference, self.answer(&members, rank), name));
                    }
                }
            }
            writers.sort_unstable();
            debug_assert_eq!(self.a[module.object as usize], index);
            modules.push(Module {
                held: self.stored(module.object),
                rest: (self.cells.get(&(module.object, self.words.rest)))
                    .is_some_and(|&cell| !self.sets.full(self.root(cell)).is_empty()),
                bodies,
                starts,
                regions: extent.regions.clone(),
                sites,
                writers,
                foreign: Vec::new(),
            });
        }
        for (module, mut rows) in modules.iter_mut().zip(foreign) {
            rows.sort_unstable();
            rows.dedup();
            module.foreign = rows;
        }
        // Which modeled natives ran depends on the work order. Keep their
        // observable import requests, including those for absent modules.
        let mut native_imports: Vec<_> = self.demand.natives().collect();
        native_imports.sort_unstable_by_key(|&(native, name)| {
            (self.names.text(native), self.names.text(name))
        });
        Bindings {
            modules,
            every: self.broadcasts.count,
            builtins: (self.builtins != NONE)
                .then(|| ModuleId(rank[self.a[self.builtins as usize] as usize])),
            open_stores,
            names: std::mem::take(&mut self.names),
            native_imports,
        }
    }

    /// A store is narrow when all payloads share one exact string.
    /// A group and a literal with different origins can have the same key.
    fn store_name(&self, members: &[u32]) -> Option<u32> {
        let mut name = None;
        for &member in members {
            if !self.all_text(member, |text| {
                text.as_utf8()
                    .and_then(|text| self.names.find(text))
                    .is_some_and(|key| *name.get_or_insert(key) == key)
            }) {
                return None;
            }
        }
        name
    }

    /// The answer for a set of objects.
    fn answer(&self, members: &[u32], rank: &[u32]) -> Answer {
        let mut answer = Answer::Nothing;
        for &object in members {
            if object == STAR {
                return Answer::Open;
            }
            answer = match (self.target(object, rank), answer) {
                (None, _) | (_, Answer::Value) => Answer::Value,
                (Some(target), Answer::Nothing) => Answer::One(target),
                (Some(target), Answer::One(prior)) if prior == target => answer,
                (Some(_), _) => Answer::Many,
            };
        }
        answer
    }

    /// What an object is, as ids of the image. `None`: an object that has no
    /// id here (a constant, a container, a native).
    fn target(&self, object: u32, rank: &[u32]) -> Option<Target> {
        let (kind, a) = (self.kind[object as usize], self.a[object as usize]);
        match kind {
            Kind::Module => Some(Target::Module(ModuleId(rank[a as usize]))),
            Kind::Function => {
                let row = &self.functions[a as usize];
                Some(Target::Body(BodyId {
                    module: ModuleId(rank[row.module as usize]),
                    ordinal: row.local + 1,
                }))
            }
            Kind::Bound if a != NONE => self
                .target(a, rank)
                .filter(|row| matches!(row, Target::Body(_))),
            Kind::Class => Some(Target::Class(self.class(a, rank))),
            Kind::Instance if a != NONE && self.kind[a as usize] == Kind::Class => {
                Some(Target::Instance(self.class(self.a[a as usize], rank)))
            }
            _ => None,
        }
    }

    fn class(&self, class: u32, rank: &[u32]) -> ClassId {
        let row = &self.classes[class as usize];
        ClassId {
            module: ModuleId(rank[row.module as usize]),
            ordinal: row.local,
        }
    }
}

impl<F> Image<F> {
    /// The modules, in the order of their names.
    pub fn modules(&self) -> impl Iterator<Item = ModuleId> {
        (0..self.providers.len() as u32).map(ModuleId)
    }

    /// The modules in the order in which the solve loaded them. It is the
    /// order of a worklist. No run has it, and no id depends on it.
    pub fn loaded(&self) -> &[ModuleId] {
        &self.loaded
    }

    /// The name of a module, for a message.
    pub fn name(&self, module: ModuleId) -> &str {
        &self.providers[module.0 as usize].name
    }

    /// The source whose tree gives the nodes of this module. `None`: a
    /// namespace package, which has no body, no site and no node.
    pub fn source(&self, module: ModuleId) -> Option<&Arc<ProgramSource>> {
        self.providers[module.0 as usize].source.as_ref()
    }

    /// The id that the search gave with the source of this module. The
    /// search keeps what it knows of a source under it: the file name that
    /// the module reports and the root that gave it.
    pub fn source_id(&self, module: ModuleId) -> Option<SourceId> {
        self.providers[module.0 as usize].id
    }

    /// After the start of the program, code, a native or unseen code asked
    /// for this module by its name. `false` only for a module that the build
    /// started and that nothing imports.
    ///
    /// CPython runs the first file of a program as `__main__`. An import of
    /// that file by its own name runs the body again as a second module. A
    /// stage that gives the first module one row must know of that import.
    pub fn asked(&self, module: ModuleId) -> bool {
        self.providers[module.0 as usize].asked
    }

    /// Counts are complete for either projection, including environment roots.
    pub fn import_count(&self, cause: ImportCause) -> usize {
        self.import_counts[cause as usize]
    }

    /// All required witnesses and any requested potential dispatch sites.
    pub fn unlistable(&self) -> &[UnlistableImport] {
        &self.unlistable
    }

    /// The imports of modules that have no source here. Rows of one name are
    /// adjacent.
    pub fn absent(&self) -> &[AbsentImport] {
        &self.absent
    }

    /// Each name of [`Self::absent`] once.
    pub fn absent_names(&self) -> impl Iterator<Item = &str> {
        (self.absent.chunk_by(|a, b| a.name == b.name)).map(|rows| &*rows[0].name)
    }

    pub fn absence_walk(&self) -> AbsenceWalk {
        self.absence_walk
    }

    /// Modules with a source that the search kept out for each use that
    /// asked. An import of one raises and binds nothing.
    pub fn excluded(&self) -> &[Box<str>] {
        &self.excluded
    }

    /// The native operations that live code can reach and that have no rule
    /// in the solve, by name. Each one is unseen code, and each needs a fact
    /// of its own before a site that it can reach reads less than `Open`.
    pub fn open_natives(&self) -> &[Box<str>] {
        &self.open_natives
    }

    /// Modules whose source does not parse. An import of one raises and
    /// binds nothing, so a build that reaches one has a program that fails
    /// there.
    pub fn invalid(&self) -> &[Box<str>] {
        &self.invalid
    }

    /// The node of the site in the module's tree.
    pub fn site_node(&self, site: SiteId) -> NodeId {
        self.providers[site.module.0 as usize].nodes[site.op as usize]
    }
}

impl Image {
    /// The bodies of a module. The module body is first.
    pub fn bodies(&self, module: ModuleId) -> impl Iterator<Item = BodyId> {
        (0..self.facts.modules[module.0 as usize].bodies.len() as u32)
            .map(move |ordinal| BodyId { module, ordinal })
    }

    /// The definition of a body. `None`: the module body.
    pub fn node(&self, body: BodyId) -> Option<NodeId> {
        self.facts.modules[body.module.0 as usize].bodies[body.ordinal as usize].node
    }

    /// Reach: can this body run?
    pub fn reach(&self, body: BodyId) -> bool {
        self.facts.modules[body.module.0 as usize].bodies[body.ordinal as usize].live
    }

    /// The live references of a module, in the order of the extent.
    pub fn sites(&self, module: ModuleId) -> impl Iterator<Item = (SiteId, Reference)> {
        self.facts.modules[module.0 as usize]
            .sites
            .iter()
            .map(move |&(op, reference, ..)| (SiteId { module, op }, reference))
    }

    /// What the site reads. `None`: the site is no live reference.
    pub fn read(&self, site: SiteId) -> Option<Answer> {
        let sites = &self.facts.modules[site.module.0 as usize].sites;
        let at = sites.binary_search_by_key(&site.op, |row| row.0).ok()?;
        Some(sites[at].2)
    }

    /// The body whose code holds the site.
    pub fn body(&self, site: SiteId) -> BodyId {
        let module = &self.facts.modules[site.module.0 as usize];
        let region = module.regions.partition_point(|&start| start <= site.op) as u32 - 1;
        let before = module.starts.partition_point(|row| row.0 <= region);
        BodyId {
            module: site.module,
            ordinal: before.checked_sub(1).map_or(0, |at| module.starts[at].1),
        }
    }

    /// Which native operation requested which module, including failed requests.
    pub fn native_imports(&self) -> impl Iterator<Item = (&str, &str)> {
        self.facts
            .native_imports
            .iter()
            .map(|&(native, name)| (self.facts.names.text(native), self.facts.names.text(name)))
    }

    /// Each global with a live named store, including globals without a reader.
    /// Both indexes are grouped by interned name. A foreign store can add
    /// a global only if the module has no store of its own to that global.
    pub fn stored_cells(&self, module: ModuleId) -> impl Iterator<Item = CellId> {
        let rows = &self.facts.modules[module.0 as usize];
        let own = rows.writers.chunk_by(|a, b| a.0 == b.0).map(|run| run[0].0);
        let foreign = rows
            .foreign
            .chunk_by(|a, b| a.0 == b.0)
            .map(|run| run[0].0)
            .take_while(|&key| key != NONE)
            .filter(|key| rows.writers.binary_search_by_key(key, |row| row.0).is_err());
        own.chain(foreign).map(move |key| CellId {
            module,
            name: NameId(key),
        })
    }

    /// The text of a name, for a message.
    pub fn text(&self, name: NameId) -> &str {
        self.facts.names.text(name.0)
    }

    /// The global that a read of a global names.
    pub fn global(&self, site: SiteId) -> Option<CellId> {
        let sites = &self.facts.modules[site.module.0 as usize].sites;
        let at = sites.binary_search_by_key(&site.op, |row| row.0).ok()?;
        (sites[at].3 != NONE).then(|| CellId {
            module: site.module,
            name: NameId(sites[at].3),
        })
    }

    /// Each live store of seen code to the global: the module's own stores,
    /// then stores through the module object or its namespace mapping. A
    /// store with a key that is not one known text writes every global, so
    /// it is in each answer. [`Image::unseen_writer`] has the rest.
    pub fn writers(&self, cell: CellId) -> impl Iterator<Item = SiteId> {
        let module = &self.facts.modules[cell.module.0 as usize];
        let run = |rows: &[(u32, u32)], name: u32| {
            let start = rows.partition_point(|row| row.0 < name);
            start..start + rows[start..].partition_point(|row| row.0 == name)
        };
        let own = module.writers[run(&module.writers, cell.name.0)]
            .iter()
            .map(move |row| SiteId {
                module: cell.module,
                op: row.1,
            });
        let from = |name: u32| {
            let start = module.foreign.partition_point(|row| row.0 < name);
            module.foreign[start..]
                .iter()
                .take_while(move |row| row.0 == name)
                .map(|row| row.1)
        };
        own.chain(from(cell.name.0)).chain(from(NONE))
    }

    /// The live stores of seen code through the namespace of this module
    /// with a key that is not one known text. Each can write every global of
    /// the module.
    pub fn wide_stores(&self, module: ModuleId) -> impl Iterator<Item = SiteId> {
        let rows = &self.facts.modules[module.0 as usize].foreign;
        rows[rows.partition_point(|row| row.0 < NONE)..]
            .iter()
            .map(|row| row.1)
    }

    /// Can unseen code write the globals of this module?
    pub fn unseen_writer(&self, module: ModuleId) -> bool {
        self.facts.modules[module.0 as usize].held
    }

    /// Is each writer of each global of this module a listed site? No unseen
    /// code writes the namespace, no store has a key that is not one known
    /// text, and no store goes through the globals of an unknown frame.
    ///
    /// The list has seen code only. A native that takes the module object
    /// and stores an attribute of it has no row here yet.
    pub fn closed(&self, module: ModuleId) -> bool {
        let row = &self.facts.modules[module.0 as usize];
        !row.held && !row.rest && self.wide_stores(module).next().is_none() && self.facts.every == 0
    }

    /// Did a store with a key that is not one known text reach this
    /// namespace? It can be a store that [`Image::wide_stores`] lacks.
    pub fn any_name_stored(&self, module: ModuleId) -> bool {
        self.facts.modules[module.0 as usize].rest
    }

    /// The whole-image row: what the solve bound and what it left open.
    pub fn row(&self) -> Row {
        let mut row = Row {
            modules: self.facts.modules.len(),
            absent: self.absent.len(),
            invalid: self.invalid.len(),
            excluded: self.excluded.len(),
            native_imports: self.facts.native_imports.len(),
            open_natives: self.open_natives.len(),
            every_stores: self.facts.every,
            open_stores: self.facts.open_stores,
            ..Row::default()
        };
        let builtins_closed = self.facts.builtins.is_none_or(|module| self.closed(module));
        for module in self.modules() {
            row.held_namespaces += usize::from(self.unseen_writer(module));
            let closed = self.closed(module);
            row.closed_namespaces += usize::from(closed);
            for body in self.bodies(module) {
                row.bodies += 1;
                row.live_bodies += usize::from(self.reach(body));
            }
            let own = &self.facts.modules[module.0 as usize];
            row.global_stores += own.writers.len();
            let named = own.foreign.partition_point(|row| row.0 < NONE);
            row.foreign_stores += named;
            row.wide_stores += own.foreign.len() - named;
            for cell in self.stored_cells(module) {
                row.stored_globals += 1;
                row.closed_stored_globals += usize::from(closed);
                row.rebound_globals += usize::from(self.writers(cell).nth(1).is_some());
            }
            for (site, reference) in self.sites(module) {
                let answer = self.read(site).expect("a listed site");
                row.references[reference as usize][answer.column()] += 1;
                // A global read continues in the builtins.
                if reference == Reference::Global && closed && builtins_closed {
                    row.closed_globals[answer.column()] += 1;
                }
                row.bound_by_name += usize::from(match reference {
                    Reference::Global => self.unseen_writer(module),
                    Reference::Attribute => !matches!(answer, Answer::One(_)),
                    Reference::Import => !matches!(
                        answer,
                        Answer::One(Target::Module(_) | Target::Body(_) | Target::Class(_))
                    ),
                    Reference::Call => false,
                });
            }
        }
        row
    }
}

/// Counts of one image. `references[kind][answer]` follows [`REFERENCES`]
/// and [`Answer::column`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Row {
    pub modules: usize,
    pub absent: usize,
    pub invalid: usize,
    pub excluded: usize,
    /// Distinct native operation and import name pairs.
    pub native_imports: usize,
    /// Native operations with no rule in the solve. Each is unseen code.
    pub open_natives: usize,
    pub bodies: usize,
    pub live_bodies: usize,
    /// Modules whose globals unseen code can write.
    pub held_namespaces: usize,
    /// Live stores of a module's code to its own globals.
    pub global_stores: usize,
    /// Live stores to a named global through a module object or its mapping.
    pub foreign_stores: usize,
    /// Live stores through a module's mapping with a key that is not one
    /// known text: each writes every global of that module.
    pub wide_stores: usize,
    /// Stores through the globals of an unknown frame.
    pub every_stores: usize,
    /// Live attribute and item stores whose receiver reads `Open`. Under the
    /// sound arm unseen code already stores to each cell it holds, so they
    /// add nothing. An arm that takes stores from unseen code must count
    /// them: such a store can reach each object that unseen code holds.
    pub open_stores: usize,
    pub stored_globals: usize,
    /// Modules with a complete list of writers ([`Image::closed`]).
    pub closed_namespaces: usize,
    /// Stored globals of those modules.
    pub closed_stored_globals: usize,
    /// Live global reads in those modules, by answer, when the builtins are
    /// such a module too.
    pub closed_globals: [usize; ANSWERS],
    /// Globals with more than one live store of seen code.
    pub rebound_globals: usize,
    pub references: [[usize; ANSWERS]; 4],
    /// References that still need a lookup by name at run time: a global of
    /// a module whose namespace unseen code can write, an attribute whose
    /// receiver is not one target, and an import that does not give one
    /// module, body or class.
    pub bound_by_name: usize,
}

#[cfg(test)]
pub(super) mod tests {
    use std::time::Duration;

    use super::*;
    use crate::TargetMinor;
    use crate::flow::solve::{
        Load, Loaded, NativeMember, NativeRead, SolveOptions, SourceId, Sources, Use,
    };

    /// A program of a few modules, and builtins with no name. A module with
    /// no source binds an open value, and every global read continues in the
    /// builtins, so without this empty source each read is open.
    ///
    /// The search admits `ext` only when the entry module imports it.
    pub(crate) struct Program<'a>(pub(crate) &'a str);

    const MAIN: SourceId = SourceId(0);

    #[test]
    fn opening_promotes_the_copy_and_exposes_the_whole_row_once() {
        use crate::flow::solve::{ANY, Pending, WorkOrder};
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            let mut sources = Program("");
            let mut solver = Solver::new(&mut sources, &[], SolveOptions { order, limit: None });
            solver.settle();
            let value = solver.value();
            let held = solver.held_values;
            let near = solver.scalar(Scalar::Str("near".into()));
            // Reserving object IDs is not evidence of publication.
            for _ in 0..u64::BITS {
                solver.object(Kind::Container, solver.words.list, NONE);
            }
            let far = solver.scalar(Scalar::Str("far".into()));
            assert_ne!(near >> 6, far >> 6);
            solver.add(value, near);
            solver.add(value, far);
            assert!(solver.queued[value as usize] == Pending::Copy);
            solver.open(value);
            let offered = solver.sets.words_joined;
            solver.open(value);
            assert_eq!(solver.sets.words_joined, offered);
            solver.add(value, ANY);
            assert_eq!(solver.escapes, [held, value]);
            assert!(solver.queued[value as usize] == Pending::Escape);
            for object in [STAR, ANY, near, far] {
                assert!(solver.sets.contains(held, object));
                assert!(!solver.held[object as usize]);
            }
            solver.settle();
            assert!(solver.escapes.is_empty() && solver.queue.is_empty());
            assert!(!solver.held[(near + 1) as usize]);
            for object in [STAR, ANY, near, far] {
                assert!(solver.held[object as usize]);
                assert!(solver.sets.contains(value, object));
            }
        }
    }

    #[test]
    fn argument_projection_separates_readers_and_retains_late_names() {
        use crate::flow::solve::{ANY, Constraint, WorkOrder};
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            let mut program = Program("");
            let mut solver = Solver::new(&mut program, &[], SolveOptions { order, limit: None });
            solver.settle();
            let first = solver.value();
            let second = solver.value();
            let left = solver.value();
            let right = solver.value();
            let near = solver.scalar(Scalar::Str("near".into()));
            let carrier = solver.object(Kind::Container, solver.words.list, NONE);
            for _ in 0..u64::BITS {
                solver.object(Kind::Container, solver.words.list, NONE);
            }
            let far = solver.scalar(Scalar::Str("far".into()));
            solver.add(first, carrier);
            solver.add(second, near);
            solver.settle();
            solver.watch(first, Constraint::ImportArgument { dst: left });
            solver.watch(second, Constraint::ImportArgument { dst: right });
            solver.settle();
            assert!(solver.sets.contains(left, STAR));
            assert!(solver.sets.contains(left, carrier));
            assert!(!solver.sets.contains(left, near));
            assert!(!solver.sets.contains(right, STAR));
            assert!(!solver.sets.contains(right, carrier));
            assert!(solver.sets.contains(right, near));
            solver.add(first, near);
            solver.add(first, far);
            solver.add(second, ANY);
            solver.settle();
            for object in [STAR, carrier, near, far] {
                assert!(solver.sets.contains(left, object));
            }
            assert!(solver.sets.contains(right, STAR));
            assert!(solver.sets.contains(right, near));
            assert!(!solver.sets.contains(right, far));
            assert!(!solver.sets.contains(right, ANY));
        }
    }

    #[test]
    fn first_exposure_keeps_the_original_destination_and_transition_cost() {
        use crate::flow::solve::{ANY, ExposureCause, OpenOperation, ProcessExposure};
        let mut sources = Program("\nx = 1\n");
        let mut solver = Solver::new(&mut sources, &[], SolveOptions::default());
        solver.solve(&["__main__".into()]);
        let module = solver
            .modules
            .iter()
            .find(|m| solver.names.text(m.name) == "__main__")
            .unwrap();
        let local = module
            .extent
            .origins
            .iter()
            .position(|&node| module.tree().line(node) == 2)
            .unwrap();
        let dst = module.value + local as u32;
        solver.give(STAR);
        solver.give(ANY);
        let charged = solver.cost();
        assert!(charged > 0);
        let cause = ExposureCause::Open(OpenOperation::Operator);
        assert!(solver.expose_process(cause, dst));
        assert!(solver.complete_sink());
        // A transfer resuming after the first transition cannot claim it.
        let outer = NameId(solver.names.id("outer"));
        assert!(!solver.expose_process(ExposureCause::Native(outer), solver.void));
        assert_eq!(
            solver.first_exposure(),
            Some(ProcessExposure {
                cause: ExposureCause::Open(OpenOperation::Operator),
                destination: Some(("__main__", 2)),
                charged,
            })
        );
    }

    #[test]
    fn a_known_result_still_publishes_allocations_and_native_operands() {
        use crate::flow::solve::{ANY, Pass, WorkOrder};
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            let mut sources = Program("");
            let mut solver = Solver::new(&mut sources, &[], SolveOptions { order, limit: None });
            let held = solver.held_values;
            let allocations = solver.allocated;
            let early = solver.scalar(Scalar::Str("early".into()));
            let discarded = solver.scalar(Scalar::Str("discarded".into()));
            solver.give(early);
            solver.give(early);
            assert!(solver.sets.contains(allocations, early));
            assert!(solver.sets.contains(held, early));
            assert!(!solver.held[early as usize]);
            solver.add(solver.void, discarded);
            assert!(solver.sets.contains(allocations, discarded));
            assert!(!solver.sets.contains(held, discarded));
            let dst = solver.value();
            solver.open(dst);
            solver.settle();
            let offered = solver.sets.words_joined;
            solver.give(early);
            assert_eq!(solver.sets.words_joined, offered);
            assert!(solver.held[early as usize] && solver.sets.delta(held).is_empty());
            let first = solver.names.id("first");
            let second = solver.names.id("second");
            let empty = solver.pass(&[]);
            assert_eq!(solver.first_exposure(), None);
            solver.apply_native_effect(first, NONE, empty, dst, NONE);
            let charged = solver.first_exposure().unwrap().charged;
            assert!(solver.sets.is_empty(allocations));
            assert!(solver.sets.contains(held, discarded));
            let receiver = solver.scalar(Scalar::Str("receiver".into()));
            let later = solver.scalar(Scalar::Str("later".into()));
            solver.add(solver.void, later);
            let argument = solver.value();
            let args = solver.pass(&[(Pass::Positional, argument)]);
            solver.apply_native_effect(second, receiver, args, dst, NONE);
            assert!(solver.process_held() && !solver.complete_sink());
            assert!(!solver.sets.contains(held, ANY));
            solver.add(argument, ANY);
            solver.settle();
            assert!(solver.complete_sink());
            let witness = solver.first_exposure().unwrap();
            assert_eq!(
                witness.cause,
                crate::flow::solve::ExposureCause::Native("first")
            );
            assert_eq!(witness.charged, charged);
            for name in [first, second] {
                assert!(solver.report.unmodelled.contains(&name));
            }
            for object in [early, discarded, later, STAR, receiver, ANY] {
                assert!(solver.held[object as usize]);
            }
        }
    }

    #[test]
    fn reciprocal_copies_do_not_walk_the_fanout() {
        use crate::flow::solve::{ANY, COPY, WorkOrder};
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            let mut sources = Program("");
            let mut solver = Solver::new(&mut sources, &[], SolveOptions { order, limit: None });
            let [from, hub] = std::array::from_fn(|_| solver.value());
            solver.edge(from, hub, COPY);
            solver.edge(hub, from, COPY);
            let leaves: Vec<_> = (0..1024).map(|_| solver.value()).collect();
            for &leaf in &leaves {
                solver.edge(hub, leaf, COPY);
            }
            solver.add(from, ANY);
            solver.try_cycle(from, hub);
            assert_ne!(solver.root(from), solver.root(hub));
            solver.add(hub, ANY);
            solver.try_cycle(from, hub);
            assert_eq!(solver.root(from), solver.root(hub));
            assert_eq!(solver.report.cycle_visits, 1);
            solver.settle();
            for leaf in leaves {
                assert_ne!(solver.root(leaf), solver.root(hub));
                assert!(solver.sets.contains(solver.root(leaf), ANY));
            }
        }
    }

    #[test]
    fn a_covered_forward_can_contract_its_source_mid_delivery() {
        use crate::flow::solve::{ANY, COPY, WorkOrder};
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            let mut sources = Program("");
            let mut solver = Solver::new(&mut sources, &[], SolveOptions { order, limit: None });
            let [src, hub, late] = std::array::from_fn(|_| solver.value());
            solver.edge(src, hub, COPY);
            solver.edge(hub, src, COPY);
            solver.edge(src, late, COPY);
            for _ in 0..4 {
                let leaf = solver.value();
                solver.edge(hub, leaf, COPY);
            }
            solver.add(src, ANY);
            solver.add(hub, ANY);
            let mut delta = Vec::new();
            solver.sets.take_delta(src, &mut delta);
            assert!(solver.forward(Some(src), &[hub, late], &delta));
            assert_eq!(solver.root(src), hub);
            assert!(solver.sets.contains(solver.root(late), ANY));
            assert_eq!(solver.report.cycles, 1);
        }
    }

    #[test]
    fn a_retired_copy_target_can_still_close_a_cycle() {
        use crate::flow::solve::{ANY, COPY};
        let mut sources = Program("");
        let mut solver = Solver::new(&mut sources, &[], SolveOptions::default());
        let [from, alias, hub] = std::array::from_fn(|_| solver.value());
        solver.edge(from, hub, COPY);
        solver.edge(hub, alias, COPY);
        solver.merge(from, alias);
        assert_eq!(solver.root(alias), from);
        solver.add(from, ANY);
        solver.add(hub, ANY);
        solver.try_cycle(from, hub);
        assert_eq!(solver.root(from), solver.root(hub));
    }

    #[test]
    fn exhausted_search_covers_internal_starts_until_the_boundary_grows() {
        use crate::flow::solve::{ANY, COPY, WorkOrder};
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            let mut sources = Program("");
            let mut solver = Solver::new(&mut sources, &[], SolveOptions { order, limit: None });
            let [first, second, last, a, b, gap] = std::array::from_fn(|_| solver.value());
            for (src, dst) in [
                (first, a),
                (second, b),
                (last, a),
                (a, b),
                (b, a),
                (b, gap),
                (gap, last),
            ] {
                solver.edge(src, dst, COPY);
            }
            for v in [first, second, last, a, b] {
                solver.add(v, ANY);
            }
            solver.try_cycle(first, a);
            let visits = solver.report.cycle_visits;
            assert!(visits > 0);
            let unrelated = solver.value();
            solver.add(unrelated, ANY);
            solver.try_cycle(second, b);
            assert_eq!(visits, solver.report.cycle_visits);
            solver.add(gap, ANY);
            solver.try_cycle(last, a);
            for v in [a, b, gap] {
                assert_eq!(solver.root(v), solver.root(last));
            }
            for v in [first, second] {
                assert_ne!(solver.root(v), solver.root(last));
            }
        }
    }

    #[test]
    fn a_new_exit_reopens_a_previously_exhausted_cycle() {
        use crate::flow::solve::{ANY, COPY};
        let mut sources = Program("");
        let mut solver = Solver::new(&mut sources, &[], SolveOptions::default());
        let [first, last, a, b] = std::array::from_fn(|_| solver.value());
        for (src, dst) in [(first, a), (last, a), (a, b), (b, a)] {
            solver.edge(src, dst, COPY);
        }
        for v in [first, last, a, b] {
            solver.add(v, ANY);
        }
        solver.try_cycle(first, a);
        solver.edge(b, last, COPY);
        solver.try_cycle(last, a);
        assert_eq!(solver.root(last), solver.root(a));
        assert_eq!(solver.root(last), solver.root(b));
        assert_ne!(solver.root(last), solver.root(first));
    }

    #[test]
    fn a_new_edge_from_a_leaf_reopens_its_ancestors() {
        use crate::flow::solve::{ANY, COPY};
        let mut sources = Program("");
        let mut solver = Solver::new(&mut sources, &[], SolveOptions::default());
        let [first, second, root, middle, leaf] = std::array::from_fn(|_| solver.value());
        for (src, dst) in [
            (first, root),
            (second, root),
            (root, middle),
            (middle, leaf),
        ] {
            solver.edge(src, dst, COPY);
        }
        // The middle vertex has yet to receive the root's delta.
        for value in [first, second, root] {
            solver.add(value, ANY);
        }
        solver.try_cycle(first, root);
        let visits = solver.report.cycle_visits;
        solver.try_cycle(second, root);
        assert_eq!(solver.report.cycle_visits, visits);
        solver.add(middle, ANY);
        solver.add(leaf, ANY);
        solver.edge(leaf, root, COPY);
        solver.try_cycle(leaf, root);
        assert_eq!(solver.root(root), solver.root(leaf));
        assert_eq!(solver.root(middle), solver.root(leaf));
        assert_ne!(solver.root(first), solver.root(leaf));
    }

    #[test]
    fn cycle_candidates_are_rechecked_when_a_late_value_closes_the_path() {
        use crate::flow::solve::{ANY, COPY, WorkOrder};
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            let mut sources = Program("");
            let mut solver = Solver::new(&mut sources, &[], SolveOptions { order, limit: None });
            let [src, early, late, shared] = std::array::from_fn(|_| solver.value());
            for via in [early, late] {
                solver.edge(src, via, COPY);
                solver.edge(via, shared, COPY);
            }
            solver.edge(shared, src, COPY);
            for value in [src, early] {
                solver.add(value, ANY);
            }
            // The first pair is unequal. The second search visits the
            // shared vertex but cannot yet follow its return edge.
            solver.try_cycle(src, late);
            solver.try_cycle(src, early);
            assert_ne!(solver.root(src), solver.root(shared));
            for value in [late, shared] {
                solver.add(value, ANY);
            }
            solver.try_cycle(src, late);
            assert_eq!(solver.root(src), solver.root(shared));
            assert_eq!(solver.root(src), solver.root(late));
        }
    }

    #[test]
    fn contraction_preserves_both_histories_and_resolves_moved_targets() {
        use crate::flow::solve::COPY;
        let mut program = Program("");
        let mut solver = Solver::new(&mut program, &[], SolveOptions::default());
        let [left, right, last, alias, sink, other] = std::array::from_fn(|_| solver.value());
        let earlier: [u32; 3] = std::array::from_fn(|_| solver.value());
        let later: [u32; 6] = std::array::from_fn(|_| solver.value());
        let [a, b] =
            std::array::from_fn(|_| solver.object(Kind::Container, solver.words.object, NONE));
        for (value, object) in [(left, a), (right, b)] {
            solver.add(value, object);
            solver.sets.take_delta(value, &mut Vec::new());
        }
        for dst in earlier {
            solver.edge(left, dst, COPY);
        }
        for dst in [alias, other, left] {
            solver.edge(right, dst, COPY);
        }
        for dst in later {
            solver.edge(last, dst, COPY);
        }
        // The old right row contains the raw alias. The admission key
        // for the moved edge is sink. The self edge already sees the union.
        solver.merge(sink, alias);
        solver.merge(left, right);
        assert_eq!(solver.root(right), left);
        assert_eq!(
            solver.edges.targets(left),
            &[earlier[0], earlier[1], earlier[2], other, sink]
        );
        assert!(solver.edges.targets(right).is_empty());
        let words = solver.sets.words_joined;
        solver.edge(left, alias, COPY);
        assert_eq!(solver.sets.words_joined, words);

        solver.merge(last, left);
        assert_eq!(solver.root(left), last);
        assert!(solver.catch_up());
        for dst in later {
            assert!(solver.sets.contains(dst, a) && solver.sets.contains(dst, b));
        }
        assert!(!solver.sets.contains(sink, a));
        assert!(solver.catch_up());
        for dst in [sink, other] {
            assert!(solver.sets.contains(dst, a) && solver.sets.contains(dst, b));
        }
        for dst in earlier {
            assert!(!solver.sets.contains(dst, b));
        }
        assert!(solver.catch_up());
        for dst in earlier {
            assert!(solver.sets.contains(dst, a) && solver.sets.contains(dst, b));
        }
        assert!(!solver.catch_up());

        // The same destination was connected before contraction. One
        // subscription carries its entire history, including future bits.
        let [producer, reader, dst] = std::array::from_fn(|_| solver.value());
        solver.add(producer, a);
        solver.sets.take_delta(producer, &mut Vec::new());
        solver.edge(producer, dst, COPY);
        solver.edge(producer, reader, COPY);
        solver.edge(reader, dst, COPY);
        solver.edge(reader, producer, COPY);
        solver.try_cycle(producer, reader);
        assert_eq!(solver.root(reader), solver.root(producer));
        assert!(!solver.catch_up());
        solver.add(producer, b);
        solver.settle();
        assert!(solver.sets.contains(solver.root(dst), a));
        assert!(solver.sets.contains(solver.root(dst), b));
    }

    #[test]
    fn replay_shares_new_effects_but_keeps_prior_reader_histories_private() {
        for replay in [false, true] {
            check_reader_histories(replay);
        }
    }

    fn check_reader_histories(replay: bool) {
        use crate::flow::solve::{Constraint, effects::Origin};
        let mut program = Program("a=1\nb=2\nc=3\n");
        let mut solver = Solver::new(&mut program, &[], SolveOptions::default());
        solver.solve(&["__main__".into()]);
        let module = solver
            .modules
            .iter()
            .position(|m| solver.names.text(m.name) == "__main__")
            .unwrap();
        assert!(solver.modules[module].extent.ops.len() >= 3);
        let name = solver.names.id("field");
        let dst = solver.value();
        let row = Constraint::Attribute {
            name,
            dst,
            from: NONE,
        };
        let mut ids = Vec::new();
        let root = solver.value();
        solver.now = solver.modules[module].region;
        for site in 0..3 {
            let src = solver.value();
            let (id, _) = solver.constraints.register(src, row, solver.now);
            solver.site = site;
            solver.requester(id);
            solver.merge(root, src);
            ids.push(id);
        }
        solver.site = NONE;
        solver.now = NONE;
        solver.origin = Some(Origin::Watch(ids[1]));
        solver.unlistable(ImportCause::Target);
        solver.origin = None;
        let news = [crate::flow::sets::singleton(STAR)];
        let before = solver.fed;
        if replay {
            for id in ids {
                solver.missed.push(([Vec::new(), vec![id]], news.to_vec()));
            }
            while solver.catch_up() {}
        } else {
            solver.deliver(&ids, &news);
        }
        // Three subscribers, one independent first transfer and one
        // shared transfer. Prior effects must never reach either peer.
        assert_eq!(solver.fed - before, 2);
        solver.settle();
        for site in 0..3 {
            let has = |cause| {
                solver
                    .effects
                    .sites()
                    .any(|(at, c)| at == Some((module as u32, site)) && c == cause)
            };
            assert!(has(ImportCause::Open));
            assert_eq!(has(ImportCause::Target), site == 1);
        }
    }

    #[test]
    fn one_delivery_partitions_bindings_without_sharing_receivers() {
        use crate::flow::solve::{COPY, WorkOrder};
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            for open in [false, true] {
                let mut sources = Program("");
                let mut solver =
                    Solver::new(&mut sources, &[], SolveOptions { order, limit: None });
                let ty = solver.words.list;
                let name = solver.names.id("append");
                let method = solver.member_name(NativeRead::Method(ty), name);
                let found = solver.value();
                let original = solver.object(Kind::Container, ty, NONE);
                let bound = solver.unique(Kind::Native, method, original);
                let unbound = solver.unique(Kind::Native, method, NONE);
                let readers: [_; 2] = std::array::from_fn(|_| {
                    let receiver = solver.object(Kind::Container, ty, NONE);
                    let dst = solver.value();
                    solver.bind(found, name, receiver, NONE, dst, NONE);
                    (receiver, dst)
                });
                let ordinary = solver.value();
                solver.edge(found, ordinary, COPY);
                let mut plain = vec![bound];
                for _ in 0..130 {
                    plain.push(solver.object(Kind::Container, ty, NONE));
                }
                if open {
                    solver.add(found, STAR);
                }
                for &object in &plain {
                    solver.add(found, object);
                }
                solver.add(found, unbound);
                solver.settle();
                assert!(solver.sets.contains(solver.root(ordinary), unbound));
                let expected =
                    readers.map(|(receiver, _)| solver.unique(Kind::Native, method, receiver));
                for (index, (_, dst)) in readers.into_iter().enumerate() {
                    let dst = solver.root(dst);
                    for &object in &plain {
                        assert!(solver.sets.contains(dst, object));
                    }
                    assert!(solver.sets.contains(dst, expected[index]));
                    assert!(!solver.sets.contains(dst, expected[1 - index]));
                    assert!(!solver.sets.contains(dst, unbound));
                    assert_eq!(solver.sets.contains(dst, STAR), open);
                }
            }
        }
    }

    #[test]
    fn binding_preserves_existing_native_receivers_and_binds_only_unbound_methods() {
        let mut sources = Program("");
        let mut solver = Solver::new(&mut sources, &[], SolveOptions::default());
        let ty = solver.words.list;
        let name = solver.names.id("append");
        let native = solver.member_name(NativeRead::Method(ty), name);
        let [first, second] = std::array::from_fn(|_| solver.object(Kind::Container, ty, NONE));
        let found = solver.value();
        let dst = solver.value();
        let bound = solver.unique(Kind::Native, native, first);
        let method = solver.unique(Kind::Native, native, NONE);
        solver.add(found, bound);
        solver.add(found, method);
        solver.bind(found, name, second, NONE, dst, NONE);
        solver.settle();
        let expected = solver.unique(Kind::Native, native, second);
        let result = solver.root(dst);
        assert!(solver.sets.contains(result, bound));
        assert!(solver.sets.contains(result, expected));
        assert!(!solver.sets.contains(result, method));
    }

    #[test]
    fn a_second_merge_keeps_the_open_receiver_of_a_late_delivery() {
        use crate::flow::solve::{Constraint, WorkOrder};
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            let mut sources = Program("");
            let mut solver = Solver::new(&mut sources, &[], SolveOptions { order, limit: None });
            let object = solver.object(Kind::Container, solver.words.object, NONE);
            let [left, right, last] = std::array::from_fn(|_| solver.value());
            let mut sent = Vec::new();
            for value in [left, right, last] {
                solver.open(value);
                solver.sets.take_delta(value, &mut sent);
            }
            let dst = solver.value();
            solver.watch(left, Constraint::Contents { dst });
            // Two readers make the last representative survive the second merge.
            for _ in 0..2 {
                let dst = solver.value();
                solver.watch(last, Constraint::Contents { dst });
            }
            for value in [left, right, last] {
                solver.add(value, object);
            }
            // Only right has forwarded the concrete member. Its history
            // has to reach left's reader after both copy cycles collapse.
            solver.sets.take_delta(right, &mut sent);
            assert!(!sent.is_empty());
            solver.merge(left, right);
            solver.merge(last, left);
            assert_eq!(solver.root(left), last);
            assert!(solver.sets.full(left).is_empty());
            assert!(solver.catch_up());
            while solver.catch_up() {}
            assert!(solver.sets.contains(last, STAR));
            let rest = solver.cell(object, solver.words.rest);
            assert!(solver.edges.targets(rest).contains(&dst));
            // A projected container exposes its operands. A closed receiver
            // would enumerate all keys and send the contents to the heap.
            assert_eq!(solver.every[object as usize], NONE);
        }
    }

    macro_rules! witness {
        ($path:literal) => {
            include_str!(concat!(
                "../../../../../tests/harness/corpus/fixtures/discovery/",
                $path,
                ".py"
            ))
        };
    }

    // These programs execute every function they define on CPython. In
    // particular the caller of a callback need not have a source body.
    #[test]
    fn external_calls_keep_the_entry_bodies_they_run() {
        for text in [
            witness!("native_calls_chained_traceback"),
            witness!("native_calls_raise_from_callback"),
            witness!("native_calls_json_default_nested"),
            witness!("discovery_subclasses_walk"),
            witness!("discovery_lazy_import_error_at_use"),
        ] {
            let solved = image(text, None).unwrap();
            let main = solved
                .modules()
                .find(|&m| solved.name(m) == "__main__")
                .unwrap();
            let mut functions = solved.bodies(main).skip(1).peekable();
            assert!(functions.peek().is_some());
            for body in functions {
                assert!(solved.reach(body), "{text} lost {body:?}");
            }
        }
    }

    #[test]
    fn keyed_namespace_stores_keep_conditional_imports() {
        for (text, expected) in [
            (witness!("class_body_reads_stored_module_flag"), "colorsys"),
            (witness!("module_flag_read_by_key"), "colorsys"),
        ] {
            // The in-memory builtins source is empty. Supply the callable
            // that produces the module mapping, as the interpreter does.
            let members = [NativeMember::callable("globals")];
            let mut sources = Program(text);
            let mut solver = Solver::new(&mut sources, &members, SolveOptions::default());
            solver.solve(&["__main__".to_owned()]);
            let solved = solver.seal().unwrap();
            assert!(
                solved.modules().any(|m| solved.name(m) == expected),
                "{text}"
            );
        }
    }

    #[test]
    fn a_package_store_changes_the_requested_leaf_but_does_not_close_the_namespace() {
        use crate::flow::solve::WorkOrder;

        const ENTRY: &str = "package_store_pkg.first.entry";
        struct Package(&'static str);
        impl Sources for Package {
            fn load(&mut self, name: &str, usage: Use) -> Load {
                let mut result =
                    Program(witness!("relative_import_after_package_store")).load(name, usage);
                if name == ENTRY
                    && let Load::Source(entry) = &mut result
                {
                    entry.source =
                        Arc::new(ProgramSource::parse(self.0, TargetMinor::Py315).unwrap());
                }
                result
            }
        }

        let written = witness!("package_store_pkg/first/entry");
        // Blank the write without moving the import. Operation numbers
        // change across the edit, so compare names and source lines.
        let plain = &written[written.find('\n').unwrap()..];
        let members = [NativeMember::callable("globals")];
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            for (text, stored) in [(plain, false), (written, true)] {
                let mut sources = Package(text);
                let mut solver =
                    Solver::new(&mut sources, &members, SolveOptions { order, limit: None });
                solver.solve(&["__main__".into()]);
                let image = solver.seal().unwrap();
                let asked = |name| {
                    image
                        .modules()
                        .any(|m| image.name(m) == name && image.asked(m))
                };
                assert!(asked("package_store_pkg.first.leaf"));
                assert_eq!(asked("package_store_pkg.second.leaf"), stored, "{order:?}");

                let entry = image.modules().find(|&m| image.name(m) == ENTRY).unwrap();
                let tree = image.source(entry).unwrap().tree();
                let line = |site: SiteId| {
                    assert_eq!(site.module, entry);
                    tree.line(image.site_node(site))
                };
                let writers = image
                    .stored_cells(entry)
                    .filter(|cell| image.text(cell.name) == "__package__")
                    .flat_map(|cell| image.writers(cell))
                    .map(line)
                    .collect::<Vec<_>>();
                let expected: &[u32] = if stored { &[1] } else { &[] };
                assert_eq!(writers, expected, "{order:?}: {text}");
                assert!(image.wide_stores(entry).next().is_none());
                assert!(image.unseen_writer(entry));
                assert!(
                    image.sites(entry).any(|(site, kind)| {
                        kind == Reference::Import
                            && line(site) == 3
                            && image.unlistable().iter().any(|issue| {
                                issue.cause == ImportCause::Anchor && issue.site == Some(site)
                            })
                    }),
                    "{order:?}: {text}"
                );
            }
        }
    }

    // CPython enters each of these modules. The name, or the store that
    // guards the import, passes through a native member, a second path to
    // one local, a container or a method. The work order changes nothing.
    /// The open name absorbs `.dom` before the import sees it.
    #[test]
    fn a_relative_name_beside_an_open_name_keeps_its_import() {
        use crate::flow::solve::WorkOrder;
        let mut found = Vec::new();
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            let mut sources = Program(witness!("relative_name_beside_open_name"));
            let options = SolveOptions { order, limit: None };
            let mut solver = Solver::new(&mut sources, &[], options);
            solver.solve(&["__main__".to_owned()]);
            let solved = solver.seal().unwrap();
            let dom = solved.modules().any(|m| solved.name(m) == "xml.dom");
            found.push((order, dom));
        }
        assert!(found.iter().all(|row| row.1), "{found:?}");
    }

    #[test]
    fn a_known_name_reaches_its_import_in_both_work_orders() {
        use crate::flow::solve::WorkOrder;
        let members = [
            descriptor("list", "__class__", "object"),
            descriptor("str", "__class__", "object"),
            descriptor("type", "__name__", "type"),
            method("type", "__or__", "type"),
            method("type", "mro", "type"),
            NativeMember::callable("list"),
            NativeMember::callable("locals"),
            NativeMember::callable("print"),
        ];
        for text in [
            witness!("native_instance_class_identity"),
            witness!("native_class_name"),
            witness!("frame_locals_store"),
            witness!("closure_cell_store"),
            witness!("class_body_locals_store"),
            witness!("class_union_truth"),
            witness!("metaclass_search_order"),
            witness!("import_names_from_tuple"),
            witness!("import_name_through_method"),
            witness!("relative_dynamic_import"),
        ] {
            let (_, row) = text.split_once("# discovery-enters: ").unwrap();
            let expected: Vec<&str> = row.lines().next().unwrap().split(' ').collect();
            let mut hashes = Vec::new();
            for order in [WorkOrder::Oldest, WorkOrder::Newest] {
                let mut sources = Program(text);
                let options = SolveOptions { order, limit: None };
                let mut solver = Solver::new(&mut sources, &members, options);
                solver.solve(&["__main__".to_owned()]);
                hashes.push(solver.fingerprint());
                let solved = solver.seal().unwrap();
                for name in &expected {
                    assert!(
                        solved.modules().any(|m| solved.name(m) == *name),
                        "{order:?} lost {name} of {text}"
                    );
                }
            }
            assert_eq!(hashes[0], hashes[1], "{text}");
            assert_eq!(hashes[0].unkeyed, 0, "{text}");
        }
    }

    impl Sources for Program<'_> {
        fn load(&mut self, name: &str, usage: Use) -> Load {
            let (text, id) = match name {
                "__main__" | "named_entry" => (self.0, MAIN),
                "builtins" => ("", SourceId(1)),
                "sys" => ("", SourceId(30)),
                "pair" => ("data = ('visitor', 'bisect', 'helper')", SourceId(31)),
                "first_exports" => ("__all__ = ('child',)", SourceId(32)),
                "other_exports" => ("__all__ = ('data',)", SourceId(33)),
                "helper" => ("import ext\n", SourceId(2)),
                "copyreg" if usage == Use::Native => ("", SourceId(29)),
                "visitor" => ("import ext.child\n", SourceId(26)),
                "ext.child" => ("", SourceId(27)),
                "ext" if usage == Use::Import(MAIN) => ("", SourceId(3)),
                "ext" => return Load::Excluded,
                "bad" => ("def (:\n", SourceId(4)),
                "ns" => return Load::Namespace,
                "ns.child" => ("", SourceId(5)),
                "pkg" => ("from . import child\n", SourceId(6)),
                "own" => (
                    "__package__ = f'{__name__}'\nfrom . import child\n",
                    SourceId(7),
                ),
                "pkg.child" => ("", SourceId(8)),
                "own.child" => ("", SourceId(9)),
                "sent" => (
                    "def load():\n    global __package__\n    __package__ = yield\n    from . import child\ng = load()\nnext(g)\ng.send('other')\n",
                    SourceId(10),
                ),
                "sent.child" => ("", SourceId(11)),
                "caller" => ("from __main__ import load\nload('helper')\n", SourceId(14)),
                "package_store_pkg" => (witness!("package_store_pkg/__init__"), SourceId(16)),
                "package_store_pkg.first" => {
                    (witness!("package_store_pkg/first/__init__"), SourceId(17))
                }
                "package_store_pkg.second" => {
                    (witness!("package_store_pkg/second/__init__"), SourceId(18))
                }
                "package_store_pkg.first.entry" => {
                    (witness!("package_store_pkg/first/entry"), SourceId(19))
                }
                "package_store_pkg.first.leaf" => {
                    (witness!("package_store_pkg/first/leaf"), SourceId(20))
                }
                "package_store_pkg.second.leaf" => {
                    (witness!("package_store_pkg/second/leaf"), SourceId(21))
                }
                "climb" => ("from ..colorsys import blue\n", SourceId(25)),
                "passer" => (
                    "def apply(fn, name):\n    print('bisect')\n    return fn(name, 'xml')\n",
                    SourceId(28),
                ),
                "colorsys" => ("", SourceId(12)),
                "bisect" => ("", SourceId(22)),
                "xml" => ("", SourceId(23)),
                "xml.dom" => ("", SourceId(24)),
                "importlib" => (
                    "def import_module(name, package=None):\n    return bootstrap(name, package)\n",
                    SourceId(13),
                ),
                _ => return Load::Absent,
            };
            match ProgramSource::parse(text, TargetMinor::Py315) {
                Ok(source) => Load::Source(Loaded {
                    runtime_imports: &[],
                    source: Arc::new(source),
                    is_package: matches!(
                        name,
                        "pkg"
                            | "ext"
                            | "climb"
                            | "own"
                            | "sent"
                            | "xml"
                            | "package_store_pkg"
                            | "package_store_pkg.first"
                            | "package_store_pkg.second"
                    ),
                    id,
                }),
                Err(_) => Load::Invalid,
            }
        }
    }

    fn image(text: &'static str, limit: Option<Duration>) -> Result<Image, ImageRefusal> {
        let mut sources = Program(text);
        let options = SolveOptions {
            limit,
            ..SolveOptions::default()
        };
        let mut solver = Solver::new(&mut sources, &[], options);
        solver.solve(&["__main__".to_owned()]);
        solver.seal()
    }

    const IMPORTER: [NativeMember<'static>; 1] = [NativeMember::callable("__import__")];

    fn method(
        owner: &'static str,
        name: &'static str,
        definer: &'static str,
    ) -> NativeMember<'static> {
        NativeMember::attribute(owner, name, NativeRead::Method(definer))
    }

    fn descriptor(
        owner: &'static str,
        name: &'static str,
        definer: &'static str,
    ) -> NativeMember<'static> {
        NativeMember::attribute(owner, name, NativeRead::Descriptor(definer))
    }

    /// No statement asks for these modules. The runtime takes them after the
    /// body of the bootstrap, and it raises when the image lacks one.
    #[test]
    fn an_image_with_the_bootstrap_holds_the_modules_of_its_completion() {
        struct Bootstrap;
        const MODULES: [&str; 9] = [
            "__main__",
            "builtins",
            "sys",
            "_imp",
            "_thread",
            "_warnings",
            "_weakref",
            "_frozen_importlib",
            "_frozen_importlib_external",
        ];
        impl Sources for Bootstrap {
            fn load(&mut self, name: &str, _: Use) -> Load {
                let Some(id) = MODULES.iter().position(|module| *module == name) else {
                    return Load::Absent;
                };
                let text = match name {
                    "__main__" => "import _frozen_importlib\n",
                    "_frozen_importlib" => "def _setup(sys_module, _imp_module): pass\n",
                    "_frozen_importlib_external" => "def _set_bootstrap_module(module): pass\n",
                    _ => "",
                };
                Load::Source(Loaded {
                    runtime_imports: &[],
                    source: Arc::new(ProgramSource::parse(text, TargetMinor::Py315).unwrap()),
                    is_package: false,
                    id: SourceId(id as u32),
                })
            }
        }
        let mut sources = Bootstrap;
        let mut solver = Solver::new(&mut sources, &[], SolveOptions::default());
        solver.solve(&["__main__".to_owned()]);
        let image = solver.seal().unwrap();
        for name in MODULES {
            assert!(
                image.modules().any(|module| image.name(module) == name),
                "the image lacks {name}"
            );
        }
    }

    // Inspect the acquisition before calling a native can expose the
    // frame to arbitrary writes. Merely checking the root set would
    // miss a second, unused native acquired from the namespace argument.
    #[test]
    fn flat_spreads_replay_iteratively() {
        use crate::flow::solve::WorkOrder;
        let text = format!(
            "from _intrinsics import require_intrinsic as get\na=()\nget({0}'molt_runtime_active_runtime')\n__import__({0}'xml.dom')",
            "*a,".repeat(4096),
        );
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            let mut sources = Program(&text);
            let mut solver =
                Solver::new(&mut sources, &IMPORTER, SolveOptions { order, limit: None });
            solver.solve(&["__main__".into()]);
            assert!(solver.kind.iter().enumerate().any(|(index, kind)| {
                *kind == Kind::Native
                    && solver.names.text(solver.a[index]) == "molt_runtime_active_runtime"
            }));
            assert_eq!(solver.fingerprint().unkeyed, 0);
            let image = solver.seal().unwrap();
            assert!(image.modules().any(|id| image.name(id) == "xml.dom"));
            assert!(
                !image
                    .unlistable()
                    .iter()
                    .any(|site| site.cause == ImportCause::Target)
            );
        }
    }

    #[test]
    fn the_first_nonempty_spread_supplies_the_acquired_identity() {
        use crate::flow::solve::WorkOrder;
        for text in [
            "from _intrinsics import require_intrinsic as get\nargs=('molt_runtime_active_runtime',)\nget(*args, 'molt_copyreg_reduce_ex')",
            "from _intrinsics import require_intrinsic as get\ndef relay(*xs): get(*xs, 'molt_copyreg_reduce_ex')\nrelay('molt_runtime_active_runtime')",
            "from _intrinsics import require_intrinsic as get\ndef relay(dummy,*xs): get(*xs, 'molt_copyreg_reduce_ex')\na=()\nrelay(*a,'molt_runtime_active_runtime','molt_runtime_active_runtime')",
            "from _intrinsics import require_intrinsic as get\ndef relay(dummy,*xs): get(*xs, 'molt_copyreg_reduce_ex')\na=('molt_copyreg_reduce_ex','molt_runtime_active_runtime')\nrelay(*a)",
            "from _intrinsics import require_intrinsic as get\ndef relay(dummy,*xs): get(*xs, 'molt_copyreg_reduce_ex')\na=[]\nrelay(*a,'molt_runtime_active_runtime','molt_runtime_active_runtime')",
        ] {
            for order in [WorkOrder::Oldest, WorkOrder::Newest] {
                let mut sources = Program(text);
                let mut solver =
                    Solver::new(&mut sources, &[], SolveOptions { order, limit: None });
                solver.solve(&["__main__".into()]);
                let selected = |name: &str| {
                    solver.kind.iter().enumerate().any(|(index, kind)| {
                        *kind == Kind::Native && solver.names.text(solver.a[index]) == name
                    })
                };
                assert!(selected("molt_runtime_active_runtime"));
                assert!(!selected("molt_copyreg_reduce_ex"), "{text}, {order:?}");
                assert_eq!(solver.fingerprint().unkeyed, 0);
                solver.seal().unwrap();
            }
        }
    }

    #[test]
    fn compiler_members_bind_without_registry_reads_and_keep_native_demand() {
        use crate::flow::solve::WorkOrder;
        use molt_codegen_abi::RuntimeRoot;
        let members = [NativeMember::callable("print")];
        let root = RuntimeRoot::Copyreg.name();
        let selected = Some(("molt_copyreg_reduce_ex", root));
        for (text, expected) in [
            (
                "from _intrinsics import load_intrinsic as get\nargs=()\nif get(*args) is None:\n    import unreachable",
                None,
            ),
            (
                "from _intrinsics import require_intrinsic as get\nkw={'name':'molt_copyreg_reduce_ex','name':'molt_runtime_active_runtime'}\nget(**kw)()",
                None,
            ),
            (
                "from _intrinsics import require_intrinsic as get\ndef relay(**kw): get(**kw)()\nrelay(name='molt_runtime_active_runtime', namespace='molt_copyreg_reduce_ex')",
                None,
            ),
            (
                "from _intrinsics import require_intrinsic as get\ndef relay(name, **kw): get(name)()\nd={}\nrelay(name='molt_runtime_active_runtime', **d)\nd['name']='molt_copyreg_reduce_ex'",
                None,
            ),
            (
                "from _intrinsics import require_intrinsic as get\ndef relay(**kw): get(**kw)()\nd={}\nrelay(**d, name='molt_runtime_active_runtime')\nd['name']='molt_copyreg_reduce_ex'",
                None,
            ),
            (
                "from _intrinsics import require_intrinsic as get\ndef relay(**kw): get(**kw)(None,0)\nd={}\nrelay(**d, name='molt_runtime_active_runtime')\nd['name']='molt_copyreg_reduce_ex'\nrelay(**d)",
                selected,
            ),
            (
                "from _intrinsics import require_intrinsic as get\ndef relay(**kw): get(**kw)()\nd={'name':'molt_runtime_active_runtime','namespace':'molt_copyreg_reduce_ex'}\nrelay(**d)",
                None,
            ),
            (
                "from _intrinsics import require_intrinsic as get\ndef relay(name,namespace=None): get(name)()\nd={'name':'molt_runtime_active_runtime','namespace':'molt_copyreg_reduce_ex'}\nrelay(**d)",
                None,
            ),
            (
                "from _intrinsics import require_intrinsic as get\ndef relay(name, **kw):\n    kw['name']='molt_copyreg_reduce_ex'\n    get(**kw)(None,0)\nd={'name':None}\nrelay(**d)",
                selected,
            ),
            (
                "from _intrinsics import require_intrinsic as get\ndef relay(*xs): get(*xs)()\nrelay('molt_runtime_active_runtime','molt_copyreg_reduce_ex')",
                None,
            ),
            (
                "from _intrinsics import require_intrinsic as get\ndef relay(*xs): get(*xs, 'molt_copyreg_reduce_ex')(None,0)\ndef forward(*xs): relay(*xs)\nforward('molt_runtime_active_runtime')\nforward()",
                selected,
            ),
            (
                "def cb(*xs):\n    from _intrinsics import require_intrinsic as get\n    get(*xs, 'molt_copyreg_reduce_ex')(None,0)\nprint(cb)",
                selected,
            ),
            (
                "from _intrinsics import require_intrinsic as get\ndef relay(**kw): get(**kw)(None,0)\ndef forward(**kw): relay(**kw)\nd={}\nforward(**d)\nd['name']='molt_copyreg_reduce_ex'",
                selected,
            ),
            (
                "from _intrinsics import require_intrinsic as get\ndef relay(name, **kw): get(**kw)(None,0)\nd={'name':'molt_copyreg_reduce_ex','namespace':None}\nrelay(**d)",
                None,
            ),
            (
                "from _intrinsics import require_intrinsic as get\ndef relay(name, /, **kw): get(**kw)(None,0)\nd={'name':'molt_copyreg_reduce_ex'}\nrelay(None, **d)",
                selected,
            ),
            (
                "from _intrinsics import require_intrinsic as get\nclass A:\n    def __init__(self, f, kw): f(kw['name'])(None,0)\ndef relay(**kw):\n    a=print(1)\n    a=A\n    a(get,kw)\nrelay(**{'name':'molt_copyreg_reduce_ex'})",
                selected,
            ),
            (
                "from _intrinsics import require_intrinsic as get\nargs=()\nget(*args)",
                None,
            ),
            (
                "from _intrinsics import require_intrinsic as get\nkw={}\nget(**kw)",
                None,
            ),
            (
                "from _intrinsics import require_intrinsic as get\nkw={'namespace':None}\nget(**kw)",
                None,
            ),
            (
                "from _intrinsics import require_intrinsic as get\nargs=()\nget(*args, 'molt_copyreg_reduce_ex')(None,0)",
                selected,
            ),
            (
                "from _intrinsics import require_intrinsic as get\na=()\na=('molt_runtime_active_runtime',)\nb=('molt_copyreg_reduce_ex',)\nget(*a,*b)(None,0)",
                selected,
            ),
            (
                "from _intrinsics import require_intrinsic as get\nclass A:\n    def __init__(self, args): args[0] = 'molt_copyreg_reduce_ex'\na=print(1)\na=A\nargs=['unused']\na(args)\nget(*args)(None, 0)",
                selected,
            ),
            (
                "from _intrinsics import require_intrinsic as get\nclass A:\n    def __init__(self, f, args):\n        args[0] = 'molt_copyreg_reduce_ex'\n        f(*args)(None,0)\na=print(1)\na=A\na(get, ['unused'])",
                selected,
            ),
            (
                "from _intrinsics import require_intrinsic as get\nclass A:\n    def __init__(self, f, kw): f(**kw)(None,0)\ndef relay(**kw):\n    a=print(1)\n    a=A\n    a(get,kw)\nrelay(name='molt_copyreg_reduce_ex')",
                selected,
            ),
            (
                "from _intrinsics import require_intrinsic as get\nkw={'namespace':'molt_copyreg_reduce_ex','name':'molt_runtime_active_runtime'}\nget(**kw)()",
                None,
            ),
            (
                "from _intrinsics import require_intrinsic as get\nkw={'name':'unused'}\nkw['name']='molt_copyreg_reduce_ex'\nget(**kw)(None,0)",
                selected,
            ),
            (
                "from _intrinsics import require_intrinsic as get\nkw={'name':'molt_runtime_active_runtime'}\nkw['namespace']='molt_copyreg_reduce_ex'\nget(**kw)()",
                None,
            ),
            (
                "from _intrinsics import require_intrinsic as get\nargs=('molt_copyreg_reduce_ex',)\nget(*args)",
                None,
            ),
            (
                "from _intrinsics import require_intrinsic as get\nkw={'namespace':'molt_copyreg_reduce_ex'}\nget(**kw, name='molt_runtime_active_runtime')()",
                None,
            ),
            (
                "from _intrinsics import require_intrinsic as get\nargs=('molt_runtime_active_runtime','molt_copyreg_reduce_ex')\nget(*args)()",
                None,
            ),
            (
                "from _intrinsics import require_intrinsic as get\nget(**{'name':'molt_copyreg_reduce_ex', 'name':'molt_runtime_active_runtime'})()",
                None,
            ),
            (
                "from _intrinsics import require_intrinsic as get\nargs = print(1)\nargs = ['unused']\nargs[0] = 'molt_copyreg_reduce_ex'\nget(*args)(None, 0)",
                selected,
            ),
            (
                "from _intrinsics import require_intrinsic as get\nclass A:\n    def __init__(self, f, args): f(*args)(None, 0)\na = print(1)\na = A\na(get, ('molt_copyreg_reduce_ex',))",
                selected,
            ),
            (
                "from _intrinsics import require_intrinsic as get\nget(*('molt_copyreg_reduce_ex',))",
                None,
            ),
            (
                "from _intrinsics import require_intrinsic as get\nget(*('molt_runtime_active_runtime', 'molt_copyreg_reduce_ex'))()",
                None,
            ),
            (
                "from _intrinsics import require_intrinsic as get\nget(**{'namespace': 'molt_copyreg_reduce_ex', 'name': 'molt_runtime_active_runtime'})()",
                None,
            ),
            (
                "from _intrinsics import require_intrinsic as get\nalias = get\nalias('molt_copyreg_reduce_ex')(None, 0)",
                selected,
            ),
            (
                "from pkg._intrinsics import _load_intrinsic as get\nget(namespace=None, name='molt_copyreg_reduce_ex')(None, 0)",
                selected,
            ),
            (
                "def f():\n    from _intrinsics import _require_intrinsic as get\n    return get('molt_copyreg_reduce_ex')\nprint(f())",
                selected,
            ),
            (
                "from _intrinsics import require_intrinsic as get\nget('molt_copyreg_reduce_ex')",
                None,
            ),
            (
                "from _intrinsics import require_intrinsic as get\nget()",
                None,
            ),
            (
                "from _intrinsics import other\nif other:\n    import unreachable",
                None,
            ),
            (
                "from _intrinsics import require_intrinsic as get\nf = print(1)\nf = get\nf('molt_copyreg_reduce_ex')(None, 0)",
                selected,
            ),
            (
                "from _intrinsics import require_intrinsic as get\nclass A:\n    def __init__(self, f): f('molt_copyreg_reduce_ex')(None, 0)\na = print(1)\na = A\na(get)",
                selected,
            ),
            (
                "from _intrinsics import require_intrinsic as get\nget(*('molt_copyreg_reduce_ex',))(None, 0)",
                selected,
            ),
            (
                "from _intrinsics import require_intrinsic as get\nget(**{'name': 'molt_copyreg_reduce_ex'})(None, 0)",
                selected,
            ),
        ] {
            for order in [WorkOrder::Oldest, WorkOrder::Newest] {
                let run = |sources| {
                    let mut solver =
                        Solver::new(sources, &members, SolveOptions { order, limit: None });
                    solver.solve(&["__main__".into()]);
                    solver
                };
                let mut sources = Program(text);
                let solved = run(&mut sources);
                assert_eq!(solved.fingerprint().unkeyed, 0, "{text}, {order:?}");
                let image = solved
                    .seal()
                    .unwrap_or_else(|e| panic!("{text} {order:?}: {e:?}"));
                assert!(
                    image.absent().is_empty(),
                    "{text}, {order:?}: {:?}",
                    image.absent()
                );
                assert!(image.invalid().is_empty(), "{text}, {order:?}");
                assert!(
                    image.native_imports().eq(expected),
                    "{text}, {order:?}: {:?}",
                    image.native_imports().collect::<Vec<_>>()
                );
                assert_eq!(
                    image.modules().any(|m| image.name(m) == root),
                    expected.is_some(),
                    "{text}, {order:?}"
                );
                let mut other = Program(text);
                let projected = run(&mut other)
                    .seal_providers(ImportSites::Required)
                    .unwrap();
                assert_eq!(projected.loaded(), image.loaded());
                assert_eq!(projected.absent(), image.absent());
            }
        }
    }

    #[test]
    fn compiler_member_declarations_preserve_real_module_requests_and_optional_results() {
        use crate::flow::solve::WorkOrder;
        for (text, target) in [
            (
                "from _intrinsics import require_intrinsic as get\nclass Args:\n    def __iter__(self):\n        import iterated\n        yield None\nget('molt_runtime_active_runtime', *Args())",
                "iterated",
            ),
            (
                "from _intrinsics import require_intrinsic as get\nclass Kw:\n    def keys(self):\n        import expanded\n        return []\nget(name='molt_runtime_active_runtime', **Kw())",
                "expanded",
            ),
            (
                "from _intrinsics import load_intrinsic as get\nif get('missing') is None:\n    import fallback",
                "fallback",
            ),
            (
                "from _intrinsics import require_intrinsic as get\nimport _intrinsics",
                "_intrinsics",
            ),
            (
                "lazy from _intrinsics import require_intrinsic as get\nget",
                "_intrinsics",
            ),
            ("from _intrinsics import *", "_intrinsics"),
        ] {
            for order in [WorkOrder::Oldest, WorkOrder::Newest] {
                let mut sources = Program(text);
                let mut solver =
                    Solver::new(&mut sources, &[], SolveOptions { order, limit: None });
                solver.solve(&["__main__".into()]);
                let image = solver.seal().unwrap();
                assert!(image.absent_names().eq([target]), "{text}, {order:?}");
            }
        }
    }

    #[test]
    fn admitted_members_carry_runtime_imports_to_calls_and_escapes() {
        use crate::flow::solve::WorkOrder;
        use molt_codegen_abi::RuntimeRoot;
        let root = RuntimeRoot::Copyreg.name();
        // A list inherits the two descriptors from object. Reading an
        // ordinary descriptor binds it. Only a call or escape activates it.
        let member = |owner, name| method(owner, name, "object");
        let members = [
            member("list", "__reduce__"),
            member("list", "__reduce_ex__"),
            member("object", "__reduce__"),
            member("object", "__reduce_ex__"),
            member("object", "__new__"),
            NativeMember::callable("print"),
            NativeMember::callable("object"),
        ];
        let reduce = Some(("object.__reduce__", root));
        let extended = Some(("object.__reduce_ex__", root));
        for (text, expected) in [
            ("ref = [].__reduce_ex__", None),
            ("def __reduce__(): return 42\n__reduce__()", None),
            ("def unused(): return [].__reduce__()", None),
            ("class C: pass\nC().__reduce__()", reduce),
            ("object().__reduce_ex__(0)", extended),
            ("object.__reduce_ex__(object(), 0)", extended),
            ("f = object.__reduce__\nf(object())", reduce),
            ("[].__reduce_ex__(0)", extended),
            ("ref = [].__reduce__\nref()", reduce),
            ("def f(): return [].__reduce__\nf()()", reduce),
            ("print([].__reduce__)", reduce),
        ] {
            let mut previous = None;
            for order in [WorkOrder::Oldest, WorkOrder::Newest] {
                let mut sources = Program(text);
                let mut solver =
                    Solver::new(&mut sources, &members, SolveOptions { order, limit: None });
                solver.solve(&["__main__".into()]);
                let image = solver.seal().unwrap();
                assert!(
                    image.native_imports().eq(expected),
                    "{text}, {order:?}: {:?}",
                    image.native_imports().collect::<Vec<_>>()
                );
                assert_eq!(
                    image.modules().any(|m| image.name(m) == root),
                    expected.is_some(),
                    "{text}, {order:?}"
                );
                if let Some(before) = previous.replace(image.open_natives().to_vec()) {
                    assert_eq!(before, image.open_natives(), "{text}");
                }
            }
        }
    }

    #[test]
    fn a_join_of_native_results_retains_each_implementation() {
        use crate::flow::extent::Run;
        use crate::flow::solve::{NativeDemand, WorkOrder};
        use molt_codegen_abi::RuntimeRoot;
        // CPython 3.15: set defines its own reduction, tuple inherits it.
        let mut members = [("tuple", "object"), ("set", "set")]
            .map(|(owner, definer)| method(owner, "__reduce__", definer));
        for reverse in [false, true] {
            if reverse {
                members.reverse();
            }
            for order in [WorkOrder::Oldest, WorkOrder::Newest] {
                for escaped in [true, false] {
                    let mut sources = Program("pass");
                    let mut solver =
                        Solver::new(&mut sources, &members, SolveOptions { order, limit: None });
                    solver.solve(&["__main__".into()]);
                    let value = solver.object(Kind::Container, solver.words.result, NONE);
                    let name = solver.names.id("__reduce__");
                    if escaped {
                        solver.give(value);
                        solver.demand_native(name, NativeDemand::Slot);
                    } else {
                        solver.slot(value, name, Run::default(), solver.void, NONE);
                    }
                    solver.settle();
                    let image = solver.seal().unwrap();
                    assert!(
                        image
                            .native_imports()
                            .eq([("object.__reduce__", RuntimeRoot::Copyreg.name())]),
                        "reverse={reverse}, {order:?}, escaped={escaped}"
                    );
                    assert!(
                        image
                            .open_natives()
                            .iter()
                            .any(|n| n.as_ref() == "set.__reduce__")
                    );
                }
            }
        }
    }

    #[test]
    fn a_shared_definition_has_one_read_mode_before_solving() {
        use crate::flow::solve::WorkOrder;
        let a = method("list", "__reduce__", "object");
        let b = descriptor("tuple", "__reduce__", "object");
        for members in [[a, b], [b, a]] {
            for order in [WorkOrder::Oldest, WorkOrder::Newest] {
                let mut sources = Program("pass");
                let mut solver =
                    Solver::new(&mut sources, &members, SolveOptions { order, limit: None });
                solver.observe_natives();
                solver.support(&["builtins"]);
                solver.solve(&["__main__".into()]);
                assert!(solver.modules.is_empty());
                assert!(
                    matches!(solver.seal(), Err(ImageRefusal::ConflictingMember{owner,name})
                    if &*owner == "object" && &*name == "__reduce__")
                );
            }
        }
    }

    #[test]
    fn a_partial_native_base_cannot_prove_an_unlisted_name_is_absent() {
        use crate::flow::solve::Constraint;
        let mut sources = Program("pass");
        let members = [method("object", "__reduce__", "object")];
        let mut solver = Solver::new(&mut sources, &members, SolveOptions::default());
        solver.solve(&["__main__".into()]);
        let base = solver.unique(Kind::Native, solver.words.object, NONE);
        let dst = solver.value();
        let bases = solver.only(base);
        solver.watch(
            bases,
            Constraint::Inherit {
                name: solver.words.new,
                dst,
            },
        );
        solver.settle();
        assert!(solver.sets.contains(solver.root(dst), STAR));
    }

    #[test]
    fn metaclass_methods_keep_the_class_at_each_read() {
        use crate::flow::solve::WorkOrder;

        // Only one of the two aliases is called. A body ID alone cannot
        // distinguish its bound class from the other method's receiver.
        let source = r#"
class M(type):
    def load(cls, key): return __import__(f'xml.{key}')
class A(metaclass=M): pass
class B(metaclass=M): pass
first = A.load
second = B.load
first('dom')
"#;
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            let mut sources = Program(source);
            let mut solver =
                Solver::new(&mut sources, &IMPORTER, SolveOptions { order, limit: None });
            solver.solve(&["__main__".into()]);
            let mut reads = Vec::new();
            for module in &solver.modules {
                for &op in &module.extent.ops {
                    let Op::Attribute { name, dst, .. } = op else {
                        continue;
                    };
                    if solver.names.text(name) != "load" {
                        continue;
                    }
                    let mut receivers = Vec::new();
                    for bound in solver.sets.full(solver.root(module.value + dst)).objects() {
                        if solver.kind[bound as usize] != Kind::Bound {
                            continue;
                        }
                        let value = solver.root(solver.b[bound as usize]);
                        for object in solver.sets.full(value).objects() {
                            if solver.kind[object as usize] == Kind::Class {
                                let class = &solver.classes[solver.a[object as usize] as usize];
                                let owner = &solver.modules[class.module as usize];
                                let row = &owner.extent.classes[class.local as usize];
                                receivers.push(solver.names.text(row.name));
                            }
                        }
                    }
                    reads.push(receivers);
                }
            }
            assert_eq!(reads, [["A"], ["B"]], "{order:?}");
            assert_eq!(solver.fingerprint().unkeyed, 0);
            let image = solver.seal().unwrap();
            assert!(
                image.modules().any(|id| image.name(id) == "xml.dom"),
                "{order:?}"
            );
        }
    }

    #[test]
    fn an_inherited_member_alone_survives_an_open_receiver() {
        use crate::flow::solve::WorkOrder;
        use molt_codegen_abi::RuntimeRoot;
        let members = [
            method("list", "__reduce__", "object"),
            NativeMember::callable("print"),
        ];
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            let mut sources = Program("a = print(42)\na = []\na.__reduce__()");
            let mut solver =
                Solver::new(&mut sources, &members, SolveOptions { order, limit: None });
            solver.solve(&["__main__".into()]);
            assert!(
                solver
                    .seal()
                    .unwrap()
                    .native_imports()
                    .eq([("object.__reduce__", RuntimeRoot::Copyreg.name())]),
                "{order:?}"
            );
        }
    }

    #[test]
    fn a_runtime_import_requires_a_source_even_after_a_caught_import() {
        use crate::flow::solve::Access;
        use molt_codegen_abi::RuntimeRoot;
        struct Missing {
            program: &'static str,
            reason: Option<RootRefusal>,
            loads: usize,
        }
        impl Sources for Missing {
            fn access(&self, _: Use) -> Access {
                Access::Independent
            }
            fn load(&mut self, name: &str, usage: Use) -> Load {
                if name == RuntimeRoot::Copyreg.name() {
                    self.loads += 1;
                    return match self.reason {
                        Some(RootRefusal::Absent) => Load::Absent,
                        Some(RootRefusal::Invalid) => Load::Invalid,
                        Some(RootRefusal::Excluded) => Load::Excluded,
                        Some(RootRefusal::Namespace) => Load::Namespace,
                        None => Load::Failed("provider vanished".into()),
                    };
                }
                Program(self.program).load(name, usage)
            }
        }
        for why in [
            Some(RootRefusal::Absent),
            Some(RootRefusal::Invalid),
            Some(RootRefusal::Excluded),
            Some(RootRefusal::Namespace),
            None,
        ] {
            let members = [
                method("list", "__reduce__", "object"),
                NativeMember::callable("print"),
            ];
            // Selection alone does not activate a native root, even
            // when loading that root would fail for the provider.
            let mut unused = Missing {
                program: "from _intrinsics import require_intrinsic as get\nget(*('molt_copyreg_reduce_ex',))",
                reason: why,
                loads: 0,
            };
            let mut solver = Solver::new(&mut unused, &members, SolveOptions::default());
            solver.solve(&["__main__".into()]);
            solver.seal_providers(ImportSites::Required).unwrap();
            assert_eq!(unused.loads, 0);
            for (program, required) in [
                (
                    "from _intrinsics import require_intrinsic as get\nget('molt_copyreg_reduce_ex')(None, 0)",
                    true,
                ),
                (
                    "try:\n    import copyreg\nexcept ImportError:\n    pass",
                    false,
                ),
                (
                    "try:\n    import copyreg\nexcept ImportError:\n    pass\n[].__reduce__()",
                    true,
                ),
                ("[].__reduce__()\nimport copyreg", true),
                ("a = print(42)\na = []\na.__reduce__()", true),
            ] {
                let mut provider = Missing {
                    program,
                    reason: why,
                    loads: 0,
                };
                let mut solver = Solver::new(&mut provider, &members, SolveOptions::default());
                solver.solve(&["__main__".into()]);
                match solver.seal_providers(ImportSites::Required) {
                    Ok(_) if !required && why.is_some() => {}
                    Err(ImageRefusal::MissingRoot(name, actual)) if required => {
                        assert_eq!(name.as_ref(), RuntimeRoot::Copyreg.name());
                        assert_eq!(Some(actual), why);
                    }
                    Err(ImageRefusal::SourceFailure { module, reason }) if why.is_none() => {
                        assert_eq!(module.as_ref(), RuntimeRoot::Copyreg.name());
                        assert_eq!(reason.as_ref(), "provider vanished");
                    }
                    _ => panic!("missing native obligation: {why:?}"),
                }
                assert_eq!(provider.loads, 1);
            }
        }
    }

    #[test]
    fn generated_native_entries_admit_every_declared_root_once() {
        use molt_codegen_abi::RuntimeRoot;
        use std::collections::BTreeSet;
        struct Registry;
        impl Sources for Registry {
            fn load(&mut self, name: &str, usage: Use) -> Load {
                if usage == Use::Native {
                    return match RuntimeRoot::ALL
                        .into_iter()
                        .find(|root| root.name() == name)
                    {
                        Some(root) => Load::Source(Loaded {
                            runtime_imports: &[],
                            source: Arc::new(ProgramSource::parse("", TargetMinor::Py315).unwrap()),
                            id: SourceId(2 + u32::from(root.index())),
                            is_package: RuntimeRoot::ALL.iter().any(|child| {
                                (child.name().strip_prefix(name))
                                    .is_some_and(|tail| tail.starts_with('.'))
                            }),
                        }),
                        None => Load::Namespace,
                    };
                }
                Program("").load(name, usage)
            }
        }
        let mut sources = Registry;
        let mut solver = Solver::new(&mut sources, &[], SolveOptions::default());
        solver.solve(&["__main__".into()]);
        let mut expected = BTreeSet::new();
        for root in RuntimeRoot::ALL {
            for &symbol in root.declared_by() {
                let entry = solver.names.id(symbol);
                solver.reach(entry);
                solver.reach(entry);
                expected.insert((symbol, root.name()));
            }
        }
        let image = solver.seal().unwrap();
        let roots = RuntimeRoot::ALL.map(RuntimeRoot::name);
        assert!(
            image
                .native_imports()
                .filter(|(_, target)| roots.contains(target))
                .eq(expected)
        );
    }

    #[test]
    fn write_only_names_and_native_imports_survive_sealing() {
        use molt_codegen_abi::RuntimeRoot;
        let mut sources = Program("x = 1\nx = 2\n");
        let mut solver = Solver::new(&mut sources, &[], SolveOptions::default());
        solver.solve(&["__main__".into()]);
        let root = RuntimeRoot::Copyreg;
        let native = root.declared_by()[0];
        let id = solver.names.id(native);
        solver.reach(id);
        solver.reach(id);
        let image = solver.seal().unwrap();
        assert!(image.native_imports().eq([(native, root.name())]));
        assert_eq!(image.row().native_imports, 1);
        let mut cells = image.stored_cells(ModuleId(0));
        let cell = cells.next().unwrap();
        assert_eq!(image.text(cell.name), "x");
        assert_eq!(image.writers(cell).count(), 2);
        assert_eq!(cells.next(), None);
    }

    #[test]
    fn import_signatures_keep_expanded_roles_and_prove_only_stable_bindings() {
        use crate::flow::solve::WorkOrder;
        let cases = [
            ("__import__(*(p := ('xml', None, None, ('dom',))))", false),
            ("a=()\nb=('xml.dom',)\n__import__(*a, *b)", false),
            (
                "p=('bisect',)\ntry: __import__(*p, name='bisect')\nexcept TypeError: import xml.dom",
                false,
            ),
            (
                "p=('bisect',None,None,None,0,1)\ntry: __import__(*p)\nexcept TypeError: import xml.dom",
                false,
            ),
            (
                "args=('dom',{'__name__':'xml.entry'},None,('x',),1)\n__import__(*args)",
                true,
            ),
            (
                "args=('dom',{'__name__':'xml','__path__':[]},None,('x',),1)\n__import__(*args)",
                true,
            ),
            ("more=()\n__import__(*('xml.dom',*more),'bisect')", true),
            (
                "def invoke(*args): return __import__(*args,'xml.dom')\ninvoke('colorsys')\ninvoke()",
                true,
            ),
            ("kw={'fromlist':('dom',)}\n__import__('xml',**kw)", true),
            ("a=['xml',None]\n__import__(*a,None,('dom',))", true),
            (
                "def invoke(args): return __import__(*args)\ninvoke(('xml',None,None,('dom',)))\ninvoke(['colorsys'])",
                true,
            ),
        ];
        for (text, unresolved) in cases {
            for order in [WorkOrder::Oldest, WorkOrder::Newest] {
                let mut sources = Program(text);
                let mut solver =
                    Solver::new(&mut sources, &IMPORTER, SolveOptions { order, limit: None });
                solver.solve(&["__main__".into()]);
                assert_eq!(solver.fingerprint().unkeyed, 0, "{text} {order:?}");
                let image = solver.seal().unwrap();
                let loaded = |name| image.modules().any(|id| image.name(id) == name);
                assert!(loaded("xml.dom") && !loaded("bisect"), "{text} {order:?}");
                assert!(
                    !image
                        .absent_names()
                        .any(|name| name.starts_with("xml.entry")),
                    "{text} {order:?}"
                );
                assert_eq!(
                    image
                        .unlistable()
                        .iter()
                        .any(|site| site.cause == ImportCause::Target && site.site.is_some()),
                    unresolved,
                    "{text} {order:?}"
                );
            }
        }
    }

    #[test]
    fn expanded_import_names_survive_the_open_site() {
        use crate::flow::solve::WorkOrder;
        let text = "def load(*items, **kw): return __import__(*items, **kw)\ndef relay(**kwargs): return load(**kwargs)\nrelay(name='helper')\nrelay(name='visitor')";
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            let mut sources = Program(text);
            let mut solver =
                Solver::new(&mut sources, &IMPORTER, SolveOptions { order, limit: None });
            solver.solve(&["__main__".into()]);
            let image = solver.seal().unwrap();
            for name in ["helper", "visitor"] {
                assert!(
                    image.modules().any(|module| image.name(module) == name),
                    "{name} {order:?}"
                );
            }
            assert!(
                image
                    .unlistable()
                    .iter()
                    .any(|site| site.cause == ImportCause::Target)
            );
        }
    }

    #[test]
    fn sparse_keyword_readers_share_real_fields_and_keep_their_own_effects() {
        use crate::flow::solve::{Constraint, WorkOrder, effects::Origin};
        let direct = "def small(x=0,y=0,**kw): pass\ndef wide(a,b,c=0,d=0,e=0,f=0,**kw): pass\nd={'a':1,'b':2}\nsmall(**d)\nwide(**d)\nwide(**d)";
        let relay = "def one(x,**kw): pass\ndef both(x,a,b): pass\ndef relay(**kw):\n    one(**kw)\n    both(**kw)\nd={'a':1,'b':2}\nrelay(x=0,**d)";
        for (text, expected) in [
            (direct, &[true, true, true][..]),
            (relay, &[false, true][..]),
        ] {
            for order in [WorkOrder::Oldest, WorkOrder::Newest] {
                let mut sources = Program(text);
                let mut solver =
                    Solver::new(&mut sources, &[], SolveOptions { order, limit: None });
                solver.solve(&["__main__".into()]);
                let (id, object) = solver
                    .constraints
                    .iter()
                    .enumerate()
                    .find_map(|(id, (_, row))| match row {
                        Constraint::Key { space, .. } => Some((id as u32, space)),
                        _ => None,
                    })
                    .unwrap();
                let module = solver.displays[&object] as usize;
                let mut fields: Vec<_> = solver
                    .cell_values(object)
                    .into_iter()
                    .filter(|&(name, _)| name != solver.words.rest)
                    .map(|(name, _)| solver.names.text(name))
                    .collect();
                fields.sort_unstable();
                assert_eq!(fields, ["a", "b"], "{order:?}");

                // Hash and equality can independently open all calls.
                // Trace a distinct cause through the actual key watcher
                // to isolate the subscribers to this projection.
                let row = &solver.modules[module];
                let calls: Vec<_> = row
                    .extent
                    .ops
                    .iter()
                    .enumerate()
                    .filter_map(|(op, row)| {
                        matches!(row, Op::Call { arguments, .. } if arguments.length == 1)
                            .then_some((module as u32, op as u32))
                    })
                    .collect();
                assert_eq!(calls.len(), expected.len());
                let cause = ImportCause::Target;
                assert!(!solver.effects.sites().any(|(_, c)| c == cause));
                let outer = solver.origin.replace(Origin::Watch(id));
                solver.unlistable(cause);
                solver.origin = outer;
                solver.settle();
                for (call, &needs_effect) in calls.into_iter().zip(expected) {
                    assert_eq!(
                        solver
                            .effects
                            .sites()
                            .any(|(at, c)| at == Some(call) && c == cause),
                        needs_effect,
                        "unexpected effect at {call:?} under {order:?} in {text}"
                    );
                }
            }
        }
    }

    // A key such as "package" in a forwarded mapping is not itself
    // the package to import. Keep the value and the actual fromlist.
    #[test]
    fn only_the_bound_keyword_value_can_name_the_import() {
        use crate::flow::solve::WorkOrder;
        for text in [
            "def load(package, **rest): __import__(package, None, None, ['*'])\ndef forward(**kw):\n    kw['package']='bisect'\n    load(**kw)\nforward(other='bad')",
            "def load(package, **rest): __import__(package, None, None, ['*'])\nd={'package':'bisect','other':'bad'}\nload(**d)",
            "def choose(a,b,c,d): return c\nleft={'a':'bad','b':'bad'}\nright={'d':'bad'}\nalias=right\nalias['c']='bisect'\n__import__(choose(**left,**right))",
            "def choose(a,b,c,d): return c\ndef route(**kw): return choose(**kw)\ndef relay(**kw): return route(**kw)\nleft={'a':'bad','b':'bad'}\nright={'d':'bad'}\n__import__(relay(**left,c='bisect',**right))",
            "def choose(name,*,a=0,b=0,c=0,**rest): return name\ndef relay(**kw): return choose(**kw)\nargs={'a':'bad','c':'bad'}\n__import__(relay(name='bisect',**args))",
            "def choose(a,b): return b\ndef assign(kw): kw['b']='bisect'\nargs={'a':'bad'}\nassign(args)\n__import__(choose(**args))",
        ] {
            for order in [WorkOrder::Oldest, WorkOrder::Newest] {
                let mut sources = Program(text);
                let mut solver =
                    Solver::new(&mut sources, &IMPORTER, SolveOptions { order, limit: None });
                solver.solve(&["__main__".into()]);
                let image = solver.seal().unwrap();
                assert!(
                    image.modules().any(|m| image.name(m) == "bisect"),
                    "{text}, {order:?}"
                );
                assert!(
                    image.absent().is_empty(),
                    "{text}, {order:?}: {:?}",
                    image.absent()
                );
                assert!(image.invalid().is_empty(), "{text}, {order:?}");
            }
        }
    }

    #[test]
    fn import_witnesses_follow_name_order_even_when_loaded_backwards() {
        use crate::flow::solve::WorkOrder;
        use ImportCause::{Anchor, Export, Native, Open, Target};

        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            for demand in [ImportSites::Required, ImportSites::All] {
                let mut sources = Program("import helper\n");
                let mut solver =
                    Solver::new(&mut sources, &IMPORTER, SolveOptions { order, limit: None });
                solver.solve(&["named_entry".into()]);
                let index = |name| {
                    solver
                        .modules
                        .iter()
                        .position(|m| solver.names.text(m.name) == name)
                        .unwrap() as u32
                };
                let (entry, helper) = (index("named_entry"), index("helper"));
                assert!(entry < helper);

                // Isolate sealing from transfer. The empty builtins module
                // has no source effects. Only Open implies a second cause.
                solver.effects = Default::default();
                solver.unlistable(Native);
                solver.unlistable_statement(entry, 0, Anchor);
                solver.unlistable_statement(helper, 0, Target);
                solver.unlistable_statement(helper, 0, Open);
                solver.unlistable_statement(helper, 0, Export);
                let image = solver.seal_providers(demand).unwrap();

                let mut expected = vec![
                    (Some(("named_entry", 0)), Anchor),
                    (Some(("helper", 0)), Target),
                    (Some(("helper", 0)), Open),
                    (Some(("helper", 0)), Native),
                    (Some(("helper", 0)), Export),
                    (None, Native),
                ];
                for cause in [Open, Native, Export, Target, Anchor] {
                    let count = expected.iter().filter(|row| row.1 == cause).count();
                    assert_eq!(image.import_count(cause), count);
                }
                if demand == ImportSites::Required {
                    expected.retain(|&(_, cause)| matches!(cause, Export | Target | Anchor));
                }
                expected.sort_unstable();
                let actual: Vec<_> = image
                    .unlistable()
                    .iter()
                    .map(|row| (row.site.map(|s| (image.name(s.module), s.op)), row.cause))
                    .collect();
                assert_eq!(actual, expected);
            }
        }
    }

    #[test]
    fn providers_preserve_the_bound_import_obligations() {
        use crate::flow::solve::WorkOrder;
        let text = "__import__(__file__)\nimport ns.child, helper, bad, absent\n";
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            fn run<'a>(sources: &'a mut Program<'_>, order: WorkOrder) -> Solver<'a> {
                let mut solver =
                    Solver::new(sources, &IMPORTER, SolveOptions { order, limit: None });
                solver.solve(&["__main__".into()]);
                solver
            }
            let full = run(&mut Program(text), order).seal().unwrap();
            for demand in [ImportSites::All, ImportSites::Required] {
                let selected = run(&mut Program(text), order)
                    .seal_providers(demand)
                    .unwrap();
                assert_eq!(selected.loaded(), full.loaded());
                for m in full.modules() {
                    assert_eq!(selected.name(m), full.name(m));
                    assert_eq!(selected.source_id(m), full.source_id(m));
                    assert_eq!(selected.asked(m), full.asked(m));
                }
                assert_eq!(selected.invalid(), full.invalid());
                assert_eq!(selected.absent(), full.absent());
                assert_eq!(selected.excluded(), full.excluded());
                assert_eq!(selected.open_natives(), full.open_natives());
                for cause in ImportCause::ALL {
                    let count = full
                        .unlistable()
                        .iter()
                        .filter(|row| row.cause == cause)
                        .count();
                    assert_eq!(selected.import_count(cause), count);
                }
                assert!(selected.import_count(ImportCause::Target) > 0);
                assert!(
                    selected.unlistable().iter().eq(full
                        .unlistable()
                        .iter()
                        .filter(|row| demand == ImportSites::All || row.cause.requires_name()))
                );
                for site in selected.unlistable().iter().filter_map(|row| row.site) {
                    assert_eq!(selected.site_node(site), full.site_node(site));
                }
            }
        }
    }

    // The runtime makes these objects itself. The implicit base of a generic
    // class reads typing when it is made. A type parameter or an alias reads it
    // in a later use, which the solver does not follow, so its entry keeps
    // typing in the image.
    #[test]
    fn syntax_reaches_its_runtime_entry() {
        use crate::flow::extent::SyntaxEntry as E;
        use molt_codegen_abi::RuntimeRoot;
        struct Provider(Program<'static>);
        impl Sources for Provider {
            fn load(&mut self, name: &str, usage: Use) -> Load {
                if name == RuntimeRoot::Typing.name() {
                    return Load::Source(Loaded {
                        runtime_imports: &[],
                        source: Arc::new(ProgramSource::parse("", TargetMinor::Py315).unwrap()),
                        is_package: false,
                        id: SourceId(15),
                    });
                }
                self.0.load(name, usage)
            }
        }
        for (program, entries, typing) in [
            (
                include_str!(
                    "../../../../../tests/harness/corpus/fixtures/discovery/discovery_syntax_template.py"
                ),
                &[E::Template][..],
                &[][..],
            ),
            (
                include_str!(
                    "../../../../../tests/harness/corpus/fixtures/discovery/discovery_syntax_interpolation.py"
                ),
                &[E::Interpolation, E::Template],
                &[],
            ),
            (
                include_str!(
                    "../../../../../tests/harness/corpus/fixtures/discovery/discovery_syntax_type_alias.py"
                ),
                &[E::TypeAlias],
                &[E::TypeAlias],
            ),
            (
                include_str!(
                    "../../../../../tests/harness/corpus/fixtures/discovery/discovery_syntax_type_parameters.py"
                ),
                &[E::TypeParameter, E::GenericBase],
                &[E::GenericBase, E::TypeParameter],
            ),
            (
                "def head[T](item): return item\n",
                &[E::TypeParameter],
                &[E::TypeParameter],
            ),
            (
                "def f[T](): return T\nlist[f()][int]\n",
                &[E::TypeParameter],
                &[E::TypeParameter],
            ),
        ] {
            let mut sources = Provider(Program(program));
            let mut solver = Solver::new(&mut sources, &[], SolveOptions::default());
            solver.solve(&["__main__".to_owned()]);
            let image = solver.seal().expect("finished solve");
            for entry in entries {
                assert!(
                    image
                        .open_natives()
                        .iter()
                        .any(|native| native.as_ref() == entry.symbol()),
                    "{entry:?}"
                );
            }
            let expected = typing
                .iter()
                .map(|entry| (entry.symbol(), RuntimeRoot::Typing.name()));
            assert!(image.native_imports().eq(expected), "{program}");
        }
    }

    // The runtime entry of `object.__reduce_ex__` calls the reduction of the
    // template, and that one imports its library module.
    #[test]
    fn a_reduction_reaches_the_library_module_of_a_template() {
        use crate::flow::solve::WorkOrder;
        use molt_codegen_abi::RuntimeRoot;
        struct Provider(Program<'static>);
        impl Sources for Provider {
            fn load(&mut self, name: &str, usage: Use) -> Load {
                let library = RuntimeRoot::StringTemplatelib.name();
                if name == library || library.split('.').next() == Some(name) {
                    return Load::Source(Loaded {
                        runtime_imports: &[],
                        source: Arc::new(ProgramSource::parse("", TargetMinor::Py315).unwrap()),
                        is_package: name != library,
                        id: SourceId(15 + u32::from(name == library)),
                    });
                }
                self.0.load(name, usage)
            }
        }
        let members = [
            method("object", "__reduce_ex__", "object"),
            NativeMember::callable("object"),
        ];
        for (text, expected) in [
            ("t''\n", false),
            ("object().__reduce_ex__(4)\n", false),
            ("t''\nobject().__reduce_ex__(4)\n", true),
            ("object().__reduce_ex__(4)\nt''\n", true),
        ] {
            for order in [WorkOrder::Oldest, WorkOrder::Newest] {
                let mut sources = Provider(Program(text));
                let mut solver =
                    Solver::new(&mut sources, &members, SolveOptions { order, limit: None });
                solver.solve(&["__main__".to_owned()]);
                let image = solver.seal().expect("finished solve");
                assert_eq!(
                    image
                        .native_imports()
                        .any(|(_, name)| name == RuntimeRoot::StringTemplatelib.name()),
                    expected,
                    "{text}, {order:?}"
                );
            }
        }
    }

    #[test]
    fn a_site_reads_ids_of_the_image_and_a_limit_refuses() {
        let text = "def f():\n    return 1\n\n\nf()\n";
        let image = image(text, None).expect("a finished solve");
        // The builtins load first, and the order of the names gives the ids.
        let (main, builtins) = (ModuleId(0), ModuleId(1));
        let body = BodyId {
            module: main,
            ordinal: 1,
        };
        assert_eq!(image.modules().collect::<Vec<_>>(), [main, builtins]);
        assert_eq!(image.name(main), "__main__");
        assert_eq!(image.loaded(), [builtins, main]);
        assert_eq!(image.bodies(main).count(), 2);
        assert!(image.reach(body));
        assert!(image.node(body).is_some());
        // No native runs, so unseen code holds nothing: the read of `f` and
        // the call both read the one body.
        assert!(!image.unseen_writer(main));
        let one = Some(Answer::One(Target::Body(body)));
        let sites: Vec<_> = image.sites(main).collect();
        let read: Vec<_> = sites
            .iter()
            .map(|&(site, kind)| (kind, image.read(site), image.body(site).ordinal))
            .collect();
        assert_eq!(
            read,
            [(Reference::Global, one, 0), (Reference::Call, one, 0)]
        );
        let cell = image.global(sites[0].0).expect("a global");
        assert_eq!(image.text(cell.name), "f");
        assert_eq!(image.writers(cell).count(), 1);
        assert_eq!(image.global(sites[1].0), None);
        assert_eq!(image.row().bound_by_name, 0);
        // A solve that its limit ended gives no image.
        assert!(matches!(
            self::image(text, Some(Duration::ZERO)),
            Err(ImageRefusal::Unfinished)
        ));
    }

    #[test]
    fn a_source_that_does_not_parse_binds_nothing_and_an_absent_one_is_open() {
        let image = image("import bad\nimport gone\n", None).expect("a finished solve");
        let main = ModuleId(0);
        let read: Vec<_> = image
            .sites(main)
            .map(|(site, kind)| (kind, image.read(site)))
            .collect();
        assert_eq!(
            read,
            [
                (Reference::Import, Some(Answer::Nothing)),
                (Reference::Import, Some(Answer::Open)),
            ]
        );
        assert_eq!(image.invalid(), ["bad".into()]);
        assert!(image.absent_names().eq(["gone"]));
    }

    #[test]
    fn member_probe_does_not_hide_an_explicit_absence() {
        let optional = image("from ns import gone\n", None).unwrap();
        assert!(optional.absent().is_empty());
        for program in [
            "from ns import gone\nimport ns.gone\n",
            "import ns.gone\nfrom ns import gone\n",
        ] {
            let required = image(program, None).unwrap();
            assert!(required.absent_names().eq(["ns.gone"]));
        }
    }

    #[test]
    fn wildcard_preparation_keeps_the_exporting_receiver() {
        use crate::flow::solve::WorkOrder;
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            let mut sources = Program(
                "import sys, first_exports, other_exports\nsys.modules['ns'] = first_exports\nsys.modules['ns'] = other_exports\n__import__('ns', fromlist=('*',))\n",
            );
            let mut solver =
                Solver::new(&mut sources, &IMPORTER, SolveOptions { order, limit: None });
            solver.solve(&["__main__".into()]);
            let key = |text| solver.names.find(text).unwrap();
            for (owner, expected, unrelated) in [
                ("first_exports", "child", "data"),
                ("other_exports", "data", "child"),
            ] {
                let module = solver
                    .modules
                    .iter()
                    .find(|m| m.name == key(owner))
                    .unwrap();
                assert!(
                    solver.names_read.contains(&(module.object, key(expected))),
                    "{owner} {order:?}"
                );
                assert!(
                    !solver.names_read.contains(&(module.object, key(unrelated))),
                    "{owner} {order:?}"
                );
            }
            let main = solver
                .modules
                .iter()
                .find(|m| m.name == key("__main__"))
                .unwrap();
            for member in ["child", "data"] {
                assert!(!solver.cells.contains_key(&(main.object, key(member))));
            }
            let image = solver.seal().unwrap();
            assert!(image.modules().any(|id| image.name(id) == "ns.child"));
        }
    }

    #[test]
    fn member_search_requires_a_package_but_attributes_still_bind() {
        use crate::flow::solve::WorkOrder;
        let mut sources = Program(
            "import pair, ns\npair.__all__ = ('data', 'extra.deep')\nns.__all__ = ('child',)\nfrom pair import *\nfrom missing import item\nfrom ns import *\n",
        );
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            let mut solver = Solver::new(&mut sources, &[], SolveOptions { order, limit: None });
            solver.solve(&["__main__".into()]);
            for blocked in ["pair.data", "pair.extra", "pair.extra.deep", "missing.item"] {
                assert!(solver.names.find(blocked).is_none(), "{blocked}");
            }
            let data = solver.names.find("data").unwrap();
            let pair = solver
                .modules
                .iter()
                .find(|m| solver.names.text(m.name) == "pair")
                .unwrap();
            assert!(solver.names_read.contains(&(pair.object, data)));
            // Both star exports must actually flow through their lists.
            let main = solver
                .modules
                .iter()
                .find(|m| solver.names.text(m.name) == "__main__")
                .unwrap();
            let child = solver.names.find("child").unwrap();
            assert!(solver.cells.contains_key(&(main.object, child)));
            let image = solver.seal().unwrap();
            assert!(image.modules().any(|m| image.name(m) == "ns.child"));
            assert!(image.absent_names().any(|name| name == "missing"));
        }
    }

    /// Without a completion of its own, a table that cannot grow aborts the
    /// process, and the build has no reply.
    #[test]
    fn a_solve_without_memory_names_the_table() {
        use crate::flow::room::{Table, room};
        struct Full;
        impl Sources for Full {
            fn load(&mut self, name: &str, usage: Use) -> Load {
                if name == "helper" {
                    room(Table::Cells, &mut Vec::<u64>::new(), usize::MAX);
                }
                Program("import helper\n").load(name, usage)
            }
        }
        let mut sources = Full;
        let mut solver = Solver::new(&mut sources, &[], SolveOptions::default());
        solver.solve(&["__main__".into()]);
        let Err(ImageRefusal::Exhausted(why)) = solver.seal() else {
            panic!("the allocation failed");
        };
        assert_eq!((why.table, why.budget_bytes), (Table::Cells, None));
        assert_eq!(why.request_bytes, Some(usize::MAX));

        let mut sources = Program("import helper\n");
        let mut solver = Solver::new(&mut sources, &[], SolveOptions::default());
        solver.memory_budget(1);
        solver.solve(&["__main__".into()]);
        let Err(ImageRefusal::Exhausted(why)) = solver.seal() else {
            panic!("the tables hold more than one byte");
        };
        assert!(why.held_bytes >= why.table_bytes && why.table_bytes > 1);
        assert_eq!((why.request_bytes, why.budget_bytes), (None, Some(1)));
    }

    #[test]
    fn a_plain_parent_stops_child_admission() {
        struct Plain;
        impl Sources for Plain {
            fn load(&mut self, name: &str, usage: Use) -> Load {
                assert_ne!(
                    name, "helper.child",
                    "the finder must never see a masked child"
                );
                Program("import helper.child\n").load(name, usage)
            }
        }
        let mut sources = Plain;
        let mut solver = Solver::new(&mut sources, &[], SolveOptions::default());
        solver.solve(&["__main__".into()]);
        let image = solver.seal().unwrap();
        assert!(image.absent_names().eq(["helper.child"]));
    }

    #[test]
    fn a_package_with_no_source_has_no_body_and_gives_its_member() {
        let image = image("import ns.child\n", None).expect("a finished solve");
        let module = |name: &str| (image.modules()).find(|&module| image.name(module) == name);
        let ns = module("ns").expect("the package");
        let child = module("ns.child").expect("its member");
        assert!(image.source(ns).is_none());
        assert_eq!(image.sites(ns).count(), 0);
        assert!(image.source(child).is_some());
        // The import binds a module. With no such case the package is absent
        // and so is each member: the import reads an open value.
        assert!(matches!(
            imports(&image, "__main__")[..],
            [Some(Answer::One(Target::Module(_)))]
        ));
        assert!(image.absent().is_empty());
    }

    /// The imports of one module, in the order of the extent.
    fn imports(image: &Image, name: &str) -> Vec<Option<Answer>> {
        let module = (image.modules())
            .find(|&module| image.name(module) == name)
            .expect("the module");
        image
            .sites(module)
            .filter(|row| row.1 == Reference::Import)
            .map(|(site, _)| image.read(site))
            .collect()
    }

    #[test]
    fn open_joins_preserve_late_receivers_and_late_readers() {
        use crate::flow::solve::{ANY, Constraint, WorkOrder};

        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            for late_reader in [false, true] {
                let mut sources = Program("pass");
                let members = [descriptor("float", "real", "float")];
                let mut solver =
                    Solver::new(&mut sources, &members, SolveOptions { order, limit: None });
                solver.solve(&["__main__".into()]);
                let value = solver.value();
                solver.open(value);
                solver.settle();
                let read = Constraint::Attribute {
                    name: solver.names.id("real"),
                    dst: solver.value(),
                    from: NONE,
                };
                if !late_reader {
                    solver.watch(value, read);
                }
                let literal = solver.scalar(Scalar::Float(0.1));
                solver.add(value, literal);
                solver.settle();
                if late_reader {
                    solver.watch(value, read);
                    solver.settle();
                }
                assert!(
                    solver
                        .report
                        .unmodelled
                        .iter()
                        .any(|&id| solver.names.text(id) == "float.real"),
                    "{order:?}, late reader {late_reader}"
                );
                solver.add(value, ANY);
                solver.add(value, solver.registry);
                solver.settle();
                for object in [STAR, ANY, literal, solver.registry] {
                    assert!(solver.sets.contains(solver.root(value), object));
                }
            }
        }
    }

    #[test]
    fn native_calls_survive_open_values_without_turning_escape_into_a_call() {
        use crate::flow::solve::WorkOrder;

        let members = [
            NativeMember::callable("print"),
            NativeMember::callable("len"),
            NativeMember::callable("list"),
            NativeMember::callable("super"),
            method("list", "append", "list"),
            method("list", "clear", "list"),
            method("set", "add", "set"),
            descriptor("float", "real", "float"),
        ];
        // An opaque effect can expose the frame before the native arrives.
        // Check invocation itself. Escaping a saved callable also reaches it.
        for (text, name, invoked) in [
            ("x = {1}\nx.add(2)", "set.add", true),
            ("def f(): pass\nf.x = len\nf.x(())", "len", true),
            ("x = []\nlen(())\nlist.append(x, 1)", "list.append", true),
            ("x = []\nif len(()): x = {}\nx.clear()", "list.clear", true),
            ("x = 0.1\nlen(())\nx.real", "float.real", true),
            (
                "class A(list):\n    def f(self): super().append(1)\nA().f()\nlen(())",
                "list.append",
                true,
            ),
            (
                "class A(list):\n    def f(self): return super().append\nA().f()\nlen(())",
                "list.append",
                false,
            ),
            (
                "class A:\n    def f(self): super().append(1)\nlen(())",
                "list.append",
                false,
            ),
            ("x = {1}\nf = x.add\nlen(())", "set.add", false),
            ("def run(f): f()\nrun(print)\nlen(())", "print", true),
            ("def run(f): f()\nlen(())\nrun(print)", "print", true),
            ("def hold(f): pass\nhold(print)\nlen(())", "print", false),
            (
                "def pick(): return print\nf = len(())\nf = pick()\nf()",
                "print",
                true,
            ),
            (
                "from _intrinsics import require_intrinsic as get\ndef fn(): pass\nlen(())\nget('molt_function_set_builtin')(fn)",
                "molt_function_set_builtin",
                true,
            ),
        ] {
            let solve = |order| {
                let mut sources = Program(text);
                let mut solver =
                    Solver::new(&mut sources, &members, SolveOptions { order, limit: None });
                solver.solve(&["__main__".into()]);
                let image = solver.seal().unwrap();
                assert_eq!(
                    image.open_natives().iter().any(|n| n.as_ref() == name),
                    invoked,
                    "{text}, {order:?}, {:?}",
                    image.open_natives()
                );
                image
            };
            let oldest = solve(WorkOrder::Oldest);
            let newest = solve(WorkOrder::Newest);
            assert_eq!(oldest.open_natives(), newest.open_natives(), "{text}");
        }
    }

    #[test]
    fn keyed_operands_keep_their_protocols_beside_an_open_receiver() {
        use crate::flow::solve::WorkOrder;

        let members = [
            NativeMember::callable("print"),
            NativeMember::callable("globals"),
            method("str", "__hash__", "str"),
            method("int", "__index__", "int"),
        ];
        // An opaque call can expose the module namespace before or after
        // the concrete receiver reaches its reader. The key still runs.
        for (text, slot) in [
            ("x = {}\nx['y'] = 0\nprint()", Some("str.__hash__")),
            ("x = [0]\nprint()\nx[0] = 1", Some("int.__index__")),
            ("x = [0]\nprint()\ny = x[0]", Some("int.__index__")),
            ("x = [0]\nprint()\ndel x[0]", Some("int.__index__")),
            ("x = globals()\nprint()\ndel x['x']", Some("str.__hash__")),
            ("x = {}\nprint()", None),
        ] {
            let solve = |order| {
                let mut sources = Program(text);
                let mut solver =
                    Solver::new(&mut sources, &members, SolveOptions { order, limit: None });
                solver.observe_natives();
                let report = solver.run("__main__");
                assert!(!report.unfinished);
                let natives = &report.natives;
                for name in ["str.__hash__", "int.__index__"] {
                    assert_eq!(
                        natives.iter().any(|n| n == name),
                        slot == Some(name),
                        "{text}, {order:?}, {name}, {natives:?}"
                    );
                }
                (report.natives, report.open_natives)
            };
            assert_eq!(solve(WorkOrder::Oldest), solve(WorkOrder::Newest), "{text}");
        }
    }

    #[test]
    fn a_slice_key_selects_a_mapping_value_without_returning_the_mapping() {
        use crate::flow::solve::{Constraint, WorkOrder};

        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            for open in [false, true] {
                let mut sources = Program("pass");
                let mut solver =
                    Solver::new(&mut sources, &[], SolveOptions { order, limit: None });
                solver.solve(&["__main__".into()]);
                let slice = solver.object(Kind::Container, solver.words.slice, NONE);
                let key = solver.only(slice);
                let mapping = solver.object(Kind::Container, solver.words.dict, NONE);
                let sequence = solver.object(Kind::Container, solver.words.list, NONE);
                let item = solver.object(Kind::Container, solver.words.tuple, NONE);
                let entries = solver.cell(mapping, solver.words.rest);
                solver.add(entries, item);
                let receiver = solver.value();
                if open {
                    solver.open(receiver);
                }
                solver.add(receiver, sequence);
                solver.add(receiver, mapping);
                let dst = solver.value();
                solver.watch(
                    receiver,
                    Constraint::Item {
                        key,
                        dst,
                        from: NONE,
                    },
                );
                solver.settle();
                let result = solver.root(dst);
                assert!(solver.sets.contains(result, item));
                assert!(solver.sets.contains(result, sequence));
                assert!(!solver.sets.contains(result, mapping));
            }
        }
    }

    #[test]
    fn a_held_native_slot_is_observed_once_in_either_arrival_order() {
        use crate::flow::extent::Run;
        let members = [
            ("list", "__len__"),
            ("dict", "__len__"),
            ("list", "__iter__"),
        ]
        .map(|(owner, name)| method(owner, name, owner));
        for owner_first in [true, false] {
            let mut sources = Program("pass");
            let mut solver = Solver::new(&mut sources, &members, SolveOptions::default());
            let list = solver.object(Kind::Container, solver.words.list, NONE);
            let slot = solver.words.len;
            if owner_first {
                solver.give(list);
                solver.settle();
            }
            // Register the selector before any native effect hands
            // the registry dictionary to unseen code.
            solver.demand_native(slot, crate::flow::solve::NativeDemand::Slot);
            solver.give(list);
            solver.settle();
            let names = || {
                solver
                    .report
                    .unmodelled
                    .iter()
                    .map(|&id| solver.names.text(id))
                    .collect::<Vec<_>>()
            };
            assert!(names().contains(&"list.__len__"));
            assert!(!names().contains(&"dict.__len__"));
            assert!(!names().contains(&"list.__iter__"));
            solver.slot(STAR, slot, Run::default(), solver.void, NONE);
            solver.settle();
            assert!(
                solver
                    .report
                    .unmodelled
                    .iter()
                    .any(|&name| solver.names.text(name) == "dict.__len__")
            );
        }
    }

    #[test]
    fn call_sites_share_only_identical_operands_across_receivers() {
        use crate::flow::extent::{Pass, Run};
        let mut sources = Program("");
        let mut solver = Solver::new(&mut sources, &[], SolveOptions::default());
        let first = solver.value();
        let second = solver.value();
        let dst = solver.value();
        let other = solver.value();
        let one = solver.pass(&[(Pass::Positional, dst)]);
        let two = solver.pass(&[(Pass::Positional, other)]);
        let before = solver.call_sites.len();
        // Leave both receivers empty. Registration must not dispatch.
        let dispatched = solver.called.len();
        for (index, (arguments, result, from)) in [
            (Run::default(), dst, NONE),
            (Run::default(), other, NONE),
            (Run::default(), dst, 0),
            (one, dst, NONE),
            (two, dst, NONE),
        ]
        .into_iter()
        .enumerate()
        {
            for receiver in [first, second, first] {
                solver.call(receiver, arguments, result, from);
                assert_eq!(solver.call_sites.len(), before + index + 1);
                assert_eq!(solver.called.len(), dispatched);
            }
        }
    }

    #[test]
    fn completed_bindings_keep_late_receivers_and_separate_results() {
        use crate::flow::extent::Run;
        let mut sources = Program("def identity(self): return self\n");
        let mut solver = Solver::new(&mut sources, &[], SolveOptions::default());
        solver.solve(&["__main__".into()]);
        let fun = solver
            .kind
            .iter()
            .position(|k| *k == Kind::Function)
            .unwrap() as u32;
        let first = solver.value();
        let second = solver.value();
        let other = solver.value();
        let shared = solver.value();
        let isolated = solver.value();
        for (source, dst) in [(first, shared), (second, shared), (other, isolated)] {
            let bound = solver.unique(Kind::Bound, fun, source);
            let callee = solver.only(bound);
            solver.call(callee, Run::default(), dst, NONE);
            solver.settle();
        }
        let left = solver.terminal_text("left".into());
        let right = solver.terminal_text("right".into());
        let third = solver.terminal_text("third".into());
        solver.add(first, left);
        solver.add(second, right);
        solver.add(other, third);
        solver.settle();
        for object in [left, right, third] {
            assert_eq!(
                solver.sets.contains(solver.root(shared), object),
                object != third
            );
            assert_eq!(
                solver.sets.contains(solver.root(isolated), object),
                object == third
            );
        }
    }

    #[test]
    fn one_dispatch_replays_effects_to_two_distinct_receivers() {
        use crate::flow::extent::Run;
        let mut sources = Program("a=1\nb=2\n");
        let mut solver = Solver::new(&mut sources, &[], SolveOptions::default());
        solver.solve(&["__main__".into()]);
        let before = solver.called.len();
        let dst = solver.value();
        let name = solver.names.id("unknown_native");
        let callable = solver.object(Kind::Native, name, NONE);
        for at in [0, 1] {
            let value = solver.value();
            solver.add(value, callable);
            let module = solver
                .modules
                .iter()
                .position(|m| solver.names.text(m.name) == "__main__")
                .unwrap() as u32;
            solver.now = solver.modules[module as usize].region;
            solver.statement(module, at, |solver| {
                solver.call(value, Run::default(), dst, NONE);
            });
            solver.now = NONE;
            solver.settle();
            assert_eq!(solver.called.len(), before + 1);
            assert!(solver.effects.sites().any(
                |(source, cause)| source == Some((module, at)) && cause == ImportCause::Native
            ));
        }
    }

    #[test]
    fn transaction_validates_each_target_before_looking_up_members() {
        use crate::flow::solve::WorkOrder;
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            for (text, raises) in [
                ("__import__('')", true),
                ("__import__('', fromlist=('dom',), level=0)", true),
                ("__import__(*('', None, None, ('dom',), 0))", true),
                (
                    "name = ''\nname = 'xml'\n__import__(name, fromlist=('dom',))",
                    false,
                ),
            ] {
                let mut sources = Program(text);
                let mut solver =
                    Solver::new(&mut sources, &IMPORTER, SolveOptions { order, limit: None });
                solver.solve(&["__main__".into()]);
                assert!(solver.report.bottom.is_empty(), "{text}");
                assert_eq!(solver.report.raising, usize::from(raises), "{text}");
                for spelling in ["", ".dom"] {
                    if let Some(id) = solver.names.find(spelling) {
                        assert!(!solver.demand.asked(id), "{text}");
                        assert!(!solver.by_name.contains_key(&id), "{text}");
                    }
                }
                let image = solver.seal().unwrap();
                assert!(
                    !image
                        .absent_names()
                        .any(|name| ["", ".dom"].contains(&name)),
                    "{text}"
                );
                assert_eq!(
                    image.modules().any(|m| image.name(m) == "xml.dom"),
                    !raises,
                    "{text}"
                );
            }
        }
    }

    #[test]
    fn live_import_operands_survive_open_calls_without_loading_unrelated_text() {
        use crate::flow::solve::WorkOrder;
        let members = [
            IMPORTER[0],
            NativeMember::callable("getattr"),
            NativeMember::callable("vars"),
            descriptor("module", "__dict__", "module"),
            NativeMember::callable("print"),
        ];
        let programs = [
            "import xml\n__import__('', vars(xml), None, ('dom',), 1)\n",
            "import xml\n__import__('dom', vars(xml), level=1)\n",
            "__import__('xml.dom', *())\n",
            "__import__('xml.dom', **{})\n",
            "class Loader:\n    def __init__(self,x): __import__(x)\nprint('bisect')\nLoader('xml.dom')\n",
            "class Loader:\n    def load(self,x): return __import__(x)\nclass Child(Loader): pass\nprint('bisect')\nChild().load('xml.dom')\n",
            "import importlib\nclass Loader:\n    def load(self,x): return importlib.import_module(x)\nprint('bisect')\nLoader().load('xml.dom')\n",
            "names = ['xml.dom']\nprint('bisect')\nfor name in names: __import__(name)\n",
            "from passer import apply\nfrom importlib import import_module as load\napply(load, '.dom')\n",
            "def load(fn, x): return fn(x)\nprint('bisect')\nload(__import__, 'xml.dom')\n",
            "import importlib\nclass Loader:\n    def __call__(self,x): return importlib.import_module(x)\nprint('bisect')\nLoader()('xml.dom')\n",
            "import importlib\nprint('bisect')\nload = getattr(importlib, 'import_module')\nload('xml.dom')\n",
            "print('bisect')\n__import__('xml', fromlist=['dom'])\n",
            "import importlib\ndef call(x): return importlib.import_module(x)\ndef wrap(x): return x\nprint('bisect')\ncall(wrap('xml.dom'))\n",
        ];
        let mut failed = Vec::new();
        for (case, &text) in programs.iter().enumerate() {
            for order in [WorkOrder::Oldest, WorkOrder::Newest] {
                let mut sources = Program(text);
                let mut solver =
                    Solver::new(&mut sources, &members, SolveOptions { order, limit: None });
                solver.solve(&["__main__".into()]);
                let image = solver.seal().unwrap();
                let names: Vec<_> = image.modules().map(|m| image.name(m)).collect();
                if !names.contains(&"xml.dom") || names.contains(&"bisect") {
                    failed.push((case, order, names.join(" ")));
                }
            }
        }
        assert!(failed.is_empty(), "{failed:?}");
    }

    #[test]
    fn required_support_must_exist_even_when_the_entry_does_not_import_it() {
        for (name, why) in [
            ("bad", RootRefusal::Invalid),
            ("missing", RootRefusal::Absent),
            ("ext", RootRefusal::Excluded),
        ] {
            let mut sources = Program("pass");
            let mut solver = Solver::new(&mut sources, &[], SolveOptions::default());
            solver.support(&[name]);
            solver.solve(&["__main__".into()]);
            assert!(
                matches!(solver.seal(),Err(ImageRefusal::MissingRoot(rejected,reason)) if rejected.as_ref()==name && reason==why)
            );
        }
    }

    #[test]
    fn late_support_cannot_change_a_sealed_request() {
        let mut sources = Program("pass");
        let mut solver = Solver::new(&mut sources, &[], SolveOptions::default());
        solver.solve(&["__main__".into()]);
        solver.support(&["helper"]);
        assert!(matches!(solver.seal(), Err(ImageRefusal::Extended)));
    }

    #[test]
    fn every_requested_root_must_be_admitted_before_sealing() {
        for rejected in ["missing", "bad", "ext"] {
            let mut sources = Program("pass");
            let mut solver = Solver::new(&mut sources, &[], SolveOptions::default());
            solver.solve(&["__main__".into(), rejected.into()]);
            assert!(solver.seal().is_err(), "sealed without {rejected}");
        }
    }

    #[test]
    fn a_failed_provider_stops_reads_and_cannot_publish_a_partial_image() {
        struct ReadFault {
            program: Program<'static>,
            failed: bool,
        }
        impl Sources for ReadFault {
            fn load(&mut self, name: &str, usage: Use) -> Load {
                assert!(!self.failed, "read after provider failure: {name}");
                if matches!(name, "helper" | "pkg") {
                    self.failed = true;
                    return Load::Failed("source disappeared".into());
                }
                self.program.load(name, usage)
            }
        }
        // A stack of ordinary copy jobs reports the second dynamic import first.
        for (program, first) in [
            ("import helper\nimport pkg\n", "helper"),
            ("__import__('helper')\n__import__('pkg')\n", "helper"),
            ("__import__('pkg')\n__import__('helper')\n", "pkg"),
        ] {
            let mut sources = ReadFault {
                program: Program(program),
                failed: false,
            };
            let mut solver = Solver::new(&mut sources, &IMPORTER, SolveOptions::default());
            solver.solve(&["__main__".into()]);
            assert!(
                matches!(solver.seal(), Err(ImageRefusal::SourceFailure{module,reason})
                if &*module == first && &*reason == "source disappeared"),
                "{program}"
            );
        }
    }

    #[test]
    fn a_new_provider_cannot_replace_a_source_already_admitted() {
        struct Replaced;
        impl Sources for Replaced {
            fn load(&mut self, name: &str, usage: Use) -> Load {
                if name == "ext" {
                    return Load::Source(Loaded {
                        runtime_imports: &[],
                        source: Arc::new(
                            ProgramSource::parse("pass\n", TargetMinor::Py315).unwrap(),
                        ),
                        is_package: false,
                        id: if usage == Use::Import(MAIN) {
                            SourceId(50)
                        } else {
                            SourceId(51)
                        },
                    });
                }
                Program("import helper\nimport ext\n").load(name, usage)
            }
        }
        let mut source = Replaced;
        let mut solver = Solver::new(&mut source, &[], SolveOptions::default());
        solver.solve(&["__main__".into()]);
        assert!(
            matches!(solver.seal(),Err(ImageRefusal::ConflictingProvider(name)) if &*name=="ext")
        );
    }

    #[test]
    fn source_runtime_imports_follow_the_selected_provider_once() {
        use crate::flow::solve::WorkOrder;
        struct Dependencies;
        impl Sources for Dependencies {
            fn load(&mut self, name: &str, usage: Use) -> Load {
                let mut answer = Program("pass").load(name, usage);
                if let Load::Source(source) = &mut answer {
                    source.runtime_imports = match name {
                        "__main__" => &["package_store_pkg.first.leaf"],
                        "package_store_pkg.first.leaf" => &["pair"],
                        "pair" => &["package_store_pkg.first.leaf", "absent_dependency"],
                        _ => &[],
                    };
                }
                answer
            }
        }
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            let mut sources = Dependencies;
            let mut solver = Solver::new(&mut sources, &[], SolveOptions { order, limit: None });
            solver.solve(&["__main__".into()]);
            let image = solver.seal_providers(ImportSites::Required).unwrap();
            for name in [
                "package_store_pkg",
                "package_store_pkg.first",
                "package_store_pkg.first.leaf",
                "pair",
            ] {
                assert_eq!(
                    image.modules().filter(|&m| image.name(m) == name).count(),
                    1
                );
            }
            assert!(image.absent_names().any(|name| name == "absent_dependency"));
        }
    }

    #[test]
    fn short_nested_replays_share_the_deadline() {
        use crate::flow::solve::{ANY, Completion, Constraint, MemberAccess, WorkOrder};
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            let mut sources = Program("");
            let mut solver = Solver::new(&mut sources, &[], SolveOptions { order, limit: None });
            solver.completion = Completion::Running;
            let name = solver.names.id("member");
            let key = solver.name_value(name);
            let target = solver.only(ANY);
            let dst = solver.value();
            solver.settle();
            let fed = solver.fed;
            // The key fits. Its attribute reader synchronously replays a
            // second one-word history, which crosses the poll boundary.
            solver.delivery_words = Solver::POLL_WORDS - 2;
            solver.end = Some(std::time::Instant::now());
            solver.watch(
                key,
                Constraint::Member {
                    target,
                    access: MemberAccess::Read(dst),
                    from: NONE,
                },
            );
            assert!(solver.report.unfinished);
            assert_eq!(solver.fed, fed + 1);
            assert!(solver.origin.is_none());
            assert_eq!(solver.now, NONE);
            assert!(solver.nothing(dst));
            assert!(matches!(solver.seal(), Err(ImageRefusal::Unfinished)));
        }
    }

    #[test]
    fn publication_requires_one_completed_solve() {
        let mut sources = Program("pass\n");
        let mut solver = Solver::new(&mut sources, &[], SolveOptions::default());
        let _ = solver.finish();
        assert!(matches!(solver.seal(), Err(ImageRefusal::Unfinished)));
        let mut solver = Solver::new(&mut sources, &[], SolveOptions::default());
        solver.solve(&[]);
        assert!(matches!(solver.seal(), Err(ImageRefusal::Unfinished)));
        let mut solver = Solver::new(
            &mut sources,
            &[],
            SolveOptions {
                limit: Some(Duration::ZERO),
                ..SolveOptions::default()
            },
        );
        let _ = solver.run("__main__");
        assert!(matches!(solver.seal(), Err(ImageRefusal::Unfinished)));
    }

    #[test]
    fn an_excessive_climb_never_loads_the_absolute_tail() {
        let solved = image("import climb\n", None).unwrap();
        assert!(!solved.modules().any(|id| solved.name(id) == "colorsys"));
        assert_eq!(imports(&solved, "climb"), [Some(Answer::Nothing)]);
    }

    #[test]
    fn a_lookup_as_key_comparison_has_finite_argument_identity() {
        use crate::flow::solve::WorkOrder;
        let members = [
            method("object", "__hash__", "object"),
            method("dict", "get", "dict"),
            NativeMember::callable("object"),
        ];
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            let mut sources = Program(
                "table = {}\nclass K:\n    __hash__ = object.__hash__\n    __eq__ = table.get\ntable[K()] = K()\ntable.get(K())\n",
            );
            let mut solver = Solver::new(
                &mut sources,
                &members,
                SolveOptions {
                    limit: Some(Duration::from_secs(2)),
                    order,
                },
            );
            solver.solve(&["__main__".into()]);
            assert!(!solver.report.unfinished);
            // In the open image the table can escape before this call.
            // Exercise the recursive transfer on an exact table too.
            let table = solver.object(Kind::Container, solver.words.dict, NONE);
            let input = solver.value();
            solver.keyed(input, table, NONE);
            let nested = *solver
                .entry_keys
                .iter()
                .find(|&(_, &key)| key == input)
                .expect("comparison argument")
                .0;
            let count = solver.entry_keys.len();
            solver.keyed(nested, table, NONE);
            assert_eq!(solver.entry_keys.len(), count);
            assert!(!solver.entry_keys.is_empty());
            assert!(
                solver
                    .entry_keys
                    .values()
                    .all(|key| !solver.entry_keys.contains_key(key))
            );
        }
    }

    #[test]
    fn a_source_kept_out_for_one_use_is_asked_for_again() {
        // Only `helper` imports `ext`: the search keeps it out, the import
        // raises and binds nothing, and the image lists the name.
        let alone = image("import helper\n", None).expect("a finished solve");
        assert_eq!(imports(&alone, "helper"), [Some(Answer::Nothing)]);
        assert_eq!(alone.excluded(), ["ext".into()]);
        use crate::flow::solve::WorkOrder;
        for text in [
            "import helper\nimport ext\nimport visitor\nimport ext.child\n",
            "import ext.child\nimport ext\nimport visitor\nimport helper\n",
        ] {
            for order in [WorkOrder::Oldest, WorkOrder::Newest] {
                let mut sources = Program(text);
                let mut solver =
                    Solver::new(&mut sources, &[], SolveOptions { order, limit: None });
                solver.solve(&["__main__".into()]);
                let image = solver.seal().unwrap();
                let ext = image
                    .modules()
                    .find(|&module| image.name(module) == "ext")
                    .unwrap();
                assert_eq!(imports(&image, "helper"), [Some(Answer::Nothing)]);
                assert_eq!(imports(&image, "visitor"), [Some(Answer::Nothing)]);
                assert!(
                    imports(&image, "__main__").contains(&Some(Answer::One(Target::Module(ext))))
                );
                assert!(image.modules().any(|m| image.name(m) == "ext.child"));
                assert_eq!(image.excluded(), ["ext".into()]);
            }
        }
    }

    #[test]
    fn scalar_operations_keep_closed_names_and_real_callbacks() {
        use crate::flow::solve::WorkOrder;
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            for (text, imports_helper, closed) in [
                ("def f(arg=1): pass", false, true),
                ("def f(arg=-1): pass", false, true),
                ("def f(arg=-(1 + ~4)): pass", false, true),
                ("__import__('he' + ('lp' + 'er'))", true, true),
                (
                    "class X:\n    def __neg__(self): import helper\n-X()",
                    true,
                    false,
                ),
                (
                    "class X:\n    def __radd__(self, other): import helper\n1 + X()",
                    true,
                    false,
                ),
            ] {
                let mut source = Program(text);
                let mut solver =
                    Solver::new(&mut source, &IMPORTER, SolveOptions { order, limit: None });
                solver.solve(&["__main__".into()]);
                let image = solver.seal().unwrap();
                assert_eq!(
                    image.modules().any(|module| image.name(module) == "helper"),
                    imports_helper,
                    "{text}, {order:?}"
                );
                if closed {
                    assert!(
                        image.open_natives().is_empty(),
                        "{text}, {order:?}: {:?}",
                        image.open_natives()
                    );
                    assert!(image.unlistable().is_empty(), "{text}, {order:?}");
                }
            }
        }
    }

    #[test]
    fn an_import_of_a_computed_name_is_a_site_of_the_image() {
        // The run time gives the builtins their import function.
        let members = IMPORTER;
        let unresolved = |text: &str| {
            let mut sources = Program(text);
            let options = SolveOptions::default();
            let mut solver = Solver::new(&mut sources, &members, options);
            solver.solve(&["__main__".to_owned()]);
            let image = solver.seal().expect("a finished solve");
            let main = (image.modules())
                .find(|&module| image.name(module) == "__main__")
                .expect("the module");
            let source = image.source(main).expect("its source");
            (image
                .unlistable()
                .iter()
                .filter(|issue| issue.cause == ImportCause::Target)
                .filter_map(|issue| issue.site.as_ref()))
            .map(|&site| {
                assert_eq!(site.module, main);
                source.tree().source_key(image.site_node(site)).line
            })
            .collect::<Vec<_>>()
        };
        // Even an absent module can have an exact name. An additional open
        // argument keeps the unresolved site inside the callee.
        let text = "__import__('helper')\n\ndef load(n):\n    return __import__(f'plug_{n}')\n\n\
                    load('a')\n";
        assert!(unresolved(text).is_empty());
        assert_eq!(unresolved(&format!("{text}load(__loader__)\n")), [4]);
        assert_eq!(
            unresolved("def load(n): return __import__('plug_' + n)\nload('a')\n"),
            [1]
        );
        assert_eq!(
            unresolved("names = ['helper']\n__import__(names[0])\n"),
            [2]
        );
        assert!(unresolved("__import__('helper')\n").is_empty());
    }

    #[test]
    fn an_open_relative_anchor_is_listed_even_with_a_known_child() {
        for (program, owner, line) in [("import pkg\n", "pkg", 1), ("import own\n", "own", 2)] {
            let survey = image(program, None).unwrap();
            assert!(
                survey
                    .modules()
                    .any(|m| survey.name(m) == format!("{owner}.child"))
            );
            assert!(
                survey
                    .unlistable()
                    .iter()
                    .any(|issue| issue.cause == ImportCause::Anchor
                        && issue.site.is_some_and(|site| {
                            survey.name(site.module) == owner
                                && survey
                                    .source(site.module)
                                    .unwrap()
                                    .tree()
                                    .source_key(survey.site_node(site))
                                    .line
                                    == line
                        }))
            );
        }
    }

    #[test]
    fn a_seen_store_of_an_open_value_keeps_the_relative_import_site() {
        let solved = image("import sent\n", None).unwrap();
        let sites = solved
            .unlistable()
            .iter()
            .filter(|issue| issue.cause == ImportCause::Anchor)
            .filter_map(|issue| issue.site.as_ref())
            .map(|&site| {
                let source = solved.source(site.module).unwrap();
                (
                    solved.name(site.module),
                    source.tree().source_key(solved.site_node(site)).line,
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(sites, [("sent", 4)]);
    }

    #[test]
    fn creation_sites_do_not_prove_distinct_identity() {
        for body in [
            "def f():\n    a = (); b = ()\n    if a is b:\n        import colorsys\nf()\n",
            "class A: pass\na = A()\nd = {}\na.__dict__ = d\nif a.__dict__ is d:\n    import colorsys\n",
        ] {
            let solved = image(body, None).unwrap();
            assert!(
                solved.modules().any(|m| solved.name(m) == "colorsys"),
                "{body}"
            );
        }
    }

    #[test]
    fn an_open_callable_keeps_known_arguments_in_both_work_orders() {
        let members = IMPORTER;
        for newest_first in [false, true] {
            let mut sources = Program(
                "def load(n): return __import__(n)\nimport foreign\nforeign.publish(load)\n",
            );
            let mut solver = Solver::new(&mut sources, &members, SolveOptions::default());
            solver.options.order = if newest_first {
                crate::flow::solve::WorkOrder::Newest
            } else {
                crate::flow::solve::WorkOrder::Oldest
            };
            solver.solve(&["__main__".to_owned(), "caller".to_owned()]);
            let solved = solver.seal().unwrap();
            assert!(
                solved.modules().any(|m| solved.name(m) == "helper"),
                "newest first = {newest_first}"
            );
        }
    }

    #[test]
    fn formatted_names_keep_exact_targets_and_unresolved_sites_in_both_orders() {
        use crate::flow::solve::WorkOrder;
        for (text, expected, unresolved) in [
            ("__import__(f'helper')", &["helper"][..], &[][..]),
            (
                "def load(k): __import__(f'he{k}r')\nload('lpe')\nload('lpe')",
                &["helper"],
                &[],
            ),
            (
                "def load(k): __import__(f'{k!s}')\nload('helper')\nload('visitor')",
                &["helper", "visitor"],
                &[],
            ),
            (
                "def load(k): __import__(f'he{k}')\nload('lper')\nload(__loader__)",
                &["helper"],
                &[1],
            ),
            (
                "def load(k): __import__(f'he{k}')\nload(__loader__)\nload('lper')",
                &["helper"],
                &[1],
            ),
            (
                "class X:\n    def __format__(self,s):\n        __import__('visitor')\n        return 'unused'\ndef load(k): __import__(f'he{k}')\nload(X())\nload('lper')",
                &["helper", "visitor"],
                &[5],
            ),
            // The same spelling can arrive from a literal and a computed string.
            (
                "def load(k): __import__(f'he{k}')\nload(f'l{\"per\"}')\nload('lper')",
                &["helper"],
                &[1],
            ),
            (
                "def load(k):\n    __import__(f'he{k}')\n    load(f'x{k}')\nload('lper')",
                &["helper"],
                &[2],
            ),
            ("x='per'\ny=f'l{x}'\n__import__(f'he{y}')", &[], &[3]),
            (
                "x='lper'\ny=f'he{x}'\n__import__(f'{y!s}')",
                &["helper"],
                &[],
            ),
            (
                "def spec():\n    __import__('visitor')\n    return ''\n__import__(f'{\"helper\":{spec()}}')",
                &["visitor"],
                &[4],
            ),
            (
                "def left():\n    __import__('helper')\ndef right():\n    __import__('visitor')\n__import__(f'{left()}{right()}')",
                &["helper", "visitor"],
                &[5],
            ),
            (
                "class X:\n    def __format__(self,s):\n        __import__('visitor')\n        return 'helper'\n__import__(f'{X()}')",
                &["visitor"],
                &[5],
            ),
        ] {
            let mut hashes = Vec::new();
            for order in [WorkOrder::Oldest, WorkOrder::Newest] {
                let mut sources = Program(text);
                let mut solver =
                    Solver::new(&mut sources, &IMPORTER, SolveOptions { order, limit: None });
                solver.solve(&["__main__".into()]);
                hashes.push(solver.fingerprint());
                let image = solver.seal().unwrap();
                let mut targets: Vec<_> = image
                    .modules()
                    .map(|m| image.name(m))
                    .filter(|name| matches!(*name, "helper" | "visitor"))
                    .collect();
                targets.sort_unstable();
                assert_eq!(targets, expected, "{order:?} {text}");
                let lines: Vec<_> = image
                    .unlistable()
                    .iter()
                    .filter(|issue| issue.cause == ImportCause::Target)
                    .map(|issue| {
                        let site = issue.site.unwrap();
                        image
                            .source(site.module)
                            .unwrap()
                            .tree()
                            .source_key(image.site_node(site))
                            .line
                    })
                    .collect();
                assert_eq!(lines, unresolved, "{order:?} {text}");
            }
            assert_eq!(hashes[0], hashes[1], "{text}");
            assert_eq!(hashes[0].unkeyed, 0, "{text}");
        }
    }

    #[test]
    fn return_paths_keep_frame_writes_and_format_effects_at_their_source() {
        use crate::flow::solve::WorkOrder;
        let members = [
            NativeMember::callable("__import__"),
            NativeMember::callable("locals"),
        ];
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            for (text, targets) in [
                (
                    "def pick(name):\n    alias=name\n    locals()['alias']='visitor'\n    return alias\n__import__(pick('helper'))",
                    &["helper", "visitor"][..],
                ),
                (
                    "def pick(name):\n    alias=name\n    locals()['alias']='visitor'\n    __import__(name)\n    return alias\npick('helper')",
                    &["helper"],
                ),
                (
                    "def pick(name):\n    return f'{name}'\na=pick('helper')\npick(__loader__)\n__import__(a)",
                    &["helper"],
                ),
                (
                    "class Alert:\n    def __format__(self,s):\n        __import__('visitor')\n        return 'unused'\ndef pick(name): return f'{name}'\na=pick('helper')\npick(Alert())\n__import__(a)",
                    &["helper", "visitor"],
                ),
            ] {
                let mut sources = Program(text);
                let mut solver =
                    Solver::new(&mut sources, &members, SolveOptions { order, limit: None });
                solver.solve(&["__main__".into()]);
                let image = solver.seal().unwrap();
                let mut found: Vec<_> = image
                    .modules()
                    .map(|m| image.name(m))
                    .filter(|name| matches!(*name, "helper" | "visitor"))
                    .collect();
                found.sort_unstable();
                assert_eq!(found, targets, "{text}");
            }
        }
    }

    #[test]
    fn only_the_original_field_requests_formatting_effects() {
        use crate::flow::solve::{Constraint, FormatUse, STAR, WorkOrder};
        use ruff_python_ast::ConversionFlag;
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            let mut sources = Program("x=1\ny=2\n");
            let mut s = Solver::new(&mut sources, &[], SolveOptions { order, limit: None });
            s.solve(&["__main__".into()]);
            let module = s
                .modules
                .iter()
                .position(|m| s.names.text(m.name) == "__main__")
                .unwrap() as u32;
            let operand = s.value();
            let frame = s.modules[module as usize].frame;
            for (at, usage) in [(0, FormatUse::Projection), (1, FormatUse::Body(frame))] {
                let dst = s.value();
                s.now = s.modules[module as usize].region;
                s.statement(module, at, |solver| {
                    solver.watch(
                        operand,
                        Constraint::Format {
                            fragments: None,
                            conversion: ConversionFlag::None,
                            dst,
                            usage,
                        },
                    );
                });
                s.now = NONE;
            }
            s.add(operand, STAR);
            s.settle();
            assert!(
                s.effects
                    .sites()
                    .any(|(site, cause)| site == Some((module, 1)) && cause == ImportCause::Open)
            );
            assert!(!s.effects.sites().any(|(site, _)| site == Some((module, 0))));
        }
    }

    #[test]
    fn unpacking_preserves_order_arity_and_effects_in_both_images() {
        use crate::flow::solve::WorkOrder;

        fn check<F>(image: Image<F>, expected: &[&str], unresolved: &[u32], text: &str) {
            let mut actual: Vec<_> = image
                .modules()
                .map(|m| image.name(m))
                .filter(|name| matches!(*name, "helper" | "visitor" | "bisect"))
                .collect();
            actual.sort_unstable();
            assert_eq!(actual, expected, "{text}");
            let lines: Vec<_> = image
                .unlistable()
                .iter()
                .filter(|issue| issue.cause == ImportCause::Target)
                .map(|issue| {
                    let site = issue.site.unwrap();
                    image
                        .source(site.module)
                        .unwrap()
                        .tree()
                        .source_key(image.site_node(site))
                        .line
                })
                .collect();
            assert_eq!(lines, unresolved, "{text}");
        }

        for (text, expected, unresolved) in [
            (
                "row=('helper','visitor')\nalias=row\n[first,last]=alias\n__import__(first)",
                &["helper"][..],
                &[][..],
            ),
            (
                "row=(*[],*('visitor',*['helper','bisect']),*())\nx,y,z=row\n__import__(y)",
                &["helper"],
                &[],
            ),
            (
                "x,y,z=[*[],*('visitor',*['helper','bisect'])]\n__import__(y)",
                &["helper"],
                &[],
            ),
            (
                "def take(a,b,c): return b\n__import__(take(*[*('visitor',*['helper']),'bisect']))",
                &["helper"],
                &[],
            ),
            (
                "def first():\n    __import__('bisect')\n    return 'visitor'\nx,y=(*[first(),*('helper',)],)\n__import__(y)",
                &["bisect", "helper"],
                &[],
            ),
            (
                "class Probe:\n    def __iter__(self):\n        __import__('helper')\n        raise ValueError\ntry: a,b=(*[],*[*Probe()],'bisect')\nexcept: __import__('visitor')",
                &["helper", "visitor"],
                &[],
            ),
            (
                "x,(y,z)=('visitor',('visitor','helper'))\n__import__(z)",
                &["helper"],
                &[],
            ),
            (
                "from pair import data\nfirst,*unused,last=data\n__import__(last)",
                &["helper"],
                &[3],
            ),
            (
                "start,*middle,end=('visitor','helper','bisect','visitor')\nfor name in middle: __import__(name)",
                &["bisect", "helper"],
                &[],
            ),
            (
                "a,*middle,z=('helper','visitor')\nfor name in middle: __import__(name)\n__import__(a)",
                &["helper"],
                &[],
            ),
            ("*items,=()\nfor name in items: __import__(name)", &[], &[]),
            (
                "row=('helper','visitor')\nif False: row=('visitor',)\nx,y=row\n__import__(x)",
                &["helper"],
                &[],
            ),
            (
                "def get():\n    __import__('bisect')\n    return 'visitor','helper'\nx,y=get()\n__import__(y)",
                &["bisect", "helper"],
                &[],
            ),
            (
                "class Probe:\n    def __iter__(self):\n        __import__('helper')\n        raise ValueError\ntry: a,b=Probe()\nexcept: __import__('visitor')",
                &["helper", "visitor"],
                &[],
            ),
        ] {
            for order in [WorkOrder::Oldest, WorkOrder::Newest] {
                for providers in [false, true] {
                    let mut sources = Program(text);
                    let mut solver =
                        Solver::new(&mut sources, &IMPORTER, SolveOptions { order, limit: None });
                    solver.solve(&["__main__".into()]);
                    if providers {
                        check(
                            solver.seal_providers(ImportSites::All).unwrap(),
                            expected,
                            unresolved,
                            text,
                        );
                    } else {
                        check(solver.seal().unwrap(), expected, unresolved, text);
                    }
                }
            }
        }
    }

    #[test]
    fn a_raising_sequence_operand_leaves_the_handler_reachable() {
        use crate::flow::solve::WorkOrder;
        for expression in [
            "(missing,'helper')",
            "(fail(),'helper')",
            "[missing,'helper']",
            "[*('helper',fail())]",
        ] {
            let text = format!(
                "def fail(): raise ValueError\ntry:\n    x,y={expression}\nexcept:\n    __import__('visitor')"
            );
            for order in [WorkOrder::Oldest, WorkOrder::Newest] {
                let mut sources = Program(&text);
                let mut solver =
                    Solver::new(&mut sources, &IMPORTER, SolveOptions { order, limit: None });
                solver.solve(&["__main__".into()]);
                assert!(solver.report.raising > 0);
                let image = solver.seal().unwrap();
                assert!(image.modules().any(|m| image.name(m) == "visitor"));
            }
        }
    }

    #[test]
    fn failed_unpacking_does_not_assign_even_an_empty_middle() {
        use crate::flow::solve::WorkOrder;
        for (text, raises) in [
            ("()=()", false),
            ("()=[]", false),
            ("a,*b=[]", true),
            ("a,b=[*['x']]", true),
            ("x,*mid,y=[*('a','b')]", false),
            ("()=('extra',)", true),
            ("x,y=('a','b','c')", true),
            ("x,*mid,y=('a',)", true),
            ("x,*mid,y=('a','b')", false),
        ] {
            for order in [WorkOrder::Oldest, WorkOrder::Newest] {
                let mut sources = Program(text);
                let mut solver =
                    Solver::new(&mut sources, &[], SolveOptions { order, limit: None });
                solver.solve(&["__main__".into()]);
                let module = solver
                    .modules
                    .iter()
                    .find(|m| solver.names.text(m.name) == "__main__")
                    .unwrap();
                let outputs = module
                    .extent
                    .ops
                    .iter()
                    .find_map(|op| match op {
                        Op::Unpack { plan, .. } => Some(plan.outputs),
                        _ => None,
                    })
                    .unwrap();
                for i in outputs.range() {
                    assert_eq!(
                        solver.sets.is_empty(solver.root(module.value + i as u32)),
                        raises,
                        "{text}"
                    );
                }
                assert_eq!(solver.report.raising, usize::from(raises), "{text}");
                solver.seal().unwrap();
            }
        }
    }

    #[test]
    fn mutable_aliases_keep_the_unresolved_import_site() {
        use crate::flow::solve::WorkOrder;
        let text = "values=['bisect','visitor']\nalias=values\nalias[0]='helper'\na,b=values\n__import__(a)";
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            let mut sources = Program(text);
            let mut solver =
                Solver::new(&mut sources, &IMPORTER, SolveOptions { order, limit: None });
            solver.solve(&["__main__".into()]);
            let image = solver.seal().unwrap();
            let lines: Vec<_> = image
                .unlistable()
                .iter()
                .filter(|issue| issue.cause == ImportCause::Target)
                .map(|issue| {
                    let site = issue.site.unwrap();
                    image
                        .source(site.module)
                        .unwrap()
                        .tree()
                        .source_key(image.site_node(site))
                        .line
                })
                .collect();
            assert_eq!(lines, [5]);
        }
    }

    #[test]
    fn argument_errors_keep_operand_effects_outside_the_body() {
        use crate::flow::solve::WorkOrder;
        for (signature, operands) in [
            ("x", "1, 2"),
            ("x", "1, x=2"),
            ("x", "1, other=2"),
            ("x, y", "1"),
            ("x, *, y", "1"),
            ("x, /", "x=1"),
            ("**kw", "x=1, **{'x': 2}"),
            ("x, y", "*items, x=1"),
        ] {
            let text = format!(
                "def operand():\n    import bisect\n    return 0\n\
                 def load(first, {signature}):\n    import visitor\n\
                 items=[]\nload(operand(), {operands})"
            );
            for order in [WorkOrder::Oldest, WorkOrder::Newest] {
                let mut sources = Program(&text);
                let mut solver =
                    Solver::new(&mut sources, &IMPORTER, SolveOptions { order, limit: None });
                solver.solve(&["__main__".into()]);
                assert_eq!(solver.report.raising, 1, "{order:?} {text}");
                let image = solver.seal().unwrap();
                assert!(image.modules().any(|m| image.name(m) == "bisect"), "{text}");
                assert!(
                    !image.modules().any(|m| image.name(m) == "visitor"),
                    "{text}"
                );
                assert!(image.unlistable().is_empty(), "{text}");
            }
        }
    }

    #[test]
    fn a_rejected_call_cannot_supply_a_shared_body_or_write_through_an_alias() {
        use crate::flow::solve::WorkOrder;
        for text in [
            "def load(x): __import__(x)\nload('bisect')\ntry: load('visitor', extra=1)\nexcept TypeError: pass",
            "def put(xs,x): xs[0]=x\ndef choose():\n    xs=['bisect']\n    try: put(xs, 'visitor', False)\n    except TypeError: pass\n    name,=xs\n    return name\n__import__(choose())",
            "def pick(x): return x\n__import__(pick('bisect'))\ntry: __import__(pick('visitor', x='helper'))\nexcept TypeError: pass",
            "def stream(x):\n    import visitor\n    yield x\nimport bisect\ntry: stream()\nexcept TypeError: pass",
        ] {
            for order in [WorkOrder::Oldest, WorkOrder::Newest] {
                let mut sources = Program(text);
                let mut solver =
                    Solver::new(&mut sources, &IMPORTER, SolveOptions { order, limit: None });
                solver.solve(&["__main__".into()]);
                assert!(solver.report.raising > 0, "{text}");
                let image = solver.seal_providers(ImportSites::All).unwrap();
                assert!(image.modules().any(|m| image.name(m) == "bisect"), "{text}");
                assert!(
                    !image
                        .modules()
                        .any(|m| matches!(image.name(m), "visitor" | "helper")),
                    "{text}"
                );
                assert!(image.unlistable().is_empty(), "{text}");
            }
        }
    }

    #[test]
    fn possible_bindings_and_operand_protocols_keep_their_imports() {
        use crate::flow::solve::WorkOrder;
        for text in [
            "def f(x, /, **kw): __import__(x)\nf('bisect', x='visitor')",
            "def f(x='visitor', *, y, z='bisect'): __import__(z)\nf(y=0)",
            "def f(x,y): __import__(y)\nargs=[]\nkw={'y':'bisect'}\nf(*args,x=1,**kw)",
            "class M(type):\n    def __prepare__(name, bases):\n        import bisect\n        return {}\nclass C(metaclass=M): pass",
            "class M(type):\n    @classmethod\n    def __prepare__(cls, name, bases):\n        import bisect\n        return {}\nclass C(metaclass=M): pass",
            "class C: pass\ndef choose(key): return 'bisect'\nC.__class_getitem__=choose\n__import__(C[0])",
            "class C: pass\ndef choose(): import bisect\nC.__init_subclass__=choose\nclass D(C): pass",
            "class A:\n    def __iter__(self): yield 1\n    def __len__(self):\n        import bisect\n        return 1\ndef f(): pass\nf(1, *A())",
            "class A:\n    def keys(self):\n        import bisect\n        return ['x']\n    def __getitem__(self,k): return 1\ndef f(): pass\nf(1, **A())",
        ] {
            for order in [WorkOrder::Oldest, WorkOrder::Newest] {
                let mut sources = Program(text);
                let mut solver =
                    Solver::new(&mut sources, &IMPORTER, SolveOptions { order, limit: None });
                solver.solve(&["__main__".into()]);
                let image = solver.seal().unwrap();
                assert!(
                    image.modules().any(|m| image.name(m) == "bisect"),
                    "{order:?} {text}"
                );
                assert!(
                    !image.modules().any(|m| image.name(m) == "visitor"),
                    "{text}"
                );
            }
        }
    }

    #[test]
    fn signature_writes_reach_both_actuals_and_caller_specific_results() {
        use crate::flow::solve::WorkOrder;
        for text in [
            "def f(x): return 'bisect'\na=f\na.__defaults__=(1,)\n__import__(f())",
            "def f(x,y): __import__(x)\nf.__defaults__=(1,)\nf('bisect')",
            "def f(x): return x\nf.__defaults__=('bisect',)\n__import__(f())",
            "def f(*,x): return x\nf.__kwdefaults__={'x':'bisect'}\n__import__(f())",
            "def f(*,x,y=0): return 'bisect'\nkw=f.__kwdefaults__\nkw['x']=1\n__import__(f())",
            "def f(*,x): return 'bisect'\ng=f\nsetattr(g,'__kwdefaults__',{'x':1})\n__import__(f())",
        ] {
            for order in [WorkOrder::Oldest, WorkOrder::Newest] {
                let mut sources = Program(text);
                let builtins = [IMPORTER[0], NativeMember::callable("setattr")];
                let mut solver =
                    Solver::new(&mut sources, &builtins, SolveOptions { order, limit: None });
                solver.solve(&["__main__".into()]);
                let image = solver.seal_providers(ImportSites::Required).unwrap();
                assert!(
                    image.modules().any(|m| image.name(m) == "bisect"),
                    "{order:?} {text}"
                );
            }
        }
    }

    #[test]
    fn only_repairable_calls_wait_for_a_replacement_default() {
        use crate::flow::solve::{Constraint, WorkOrder};
        // Supplying defaults for every parameter repairs exactly the
        // calls marked true. A positional-only name can enter **rest.
        for (parameters, arguments, repairable) in [
            ("x, y", "y=1", true),
            ("x, y", "y=1, other=2", false),
            ("x, /, y", "x=1, y=2", false),
            ("x, /, y, **rest", "x=1, y=2", true),
            ("*, x, y", "y=1", true),
            ("*, x, y", "other=1", false),
        ] {
            let text = format!(
                "def f({parameters}): return x\ntry: f({arguments})\nexcept TypeError: pass"
            );
            for order in [WorkOrder::Oldest, WorkOrder::Newest] {
                let mut sources = Program(&text);
                let mut solver =
                    Solver::new(&mut sources, &IMPORTER, SolveOptions { order, limit: None });
                solver.solve(&["__main__".into()]);
                assert!(!solver.report.unfinished);
                let waits = solver
                    .constraints
                    .iter()
                    .any(|(_, rule)| matches!(rule, Constraint::Rebind(_)));
                assert_eq!(waits, repairable, "{order:?} {text}");
            }
        }
    }

    #[test]
    fn one_dispatch_waits_once_per_missing_parameter() {
        use crate::flow::extent::Run;
        use crate::flow::solve::{Constraint, WorkOrder};
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            let mut sources = Program("def pick(x, *, y): return y\n");
            let mut solver = Solver::new(&mut sources, &[], SolveOptions { order, limit: None });
            solver.solve(&["__main__".into()]);
            let function = solver
                .kind
                .iter()
                .position(|k| *k == Kind::Function)
                .unwrap() as u32;
            let dst = solver.value();
            let retries = |solver: &Solver<'_>| {
                solver
                    .constraints
                    .iter()
                    .filter_map(|(value, rule)| match rule {
                        Constraint::Rebind(call)
                            if solver.call_sites.operands(call.site).dst == dst =>
                        {
                            Some(value)
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            };
            // Distinct sources of the same callee share a dispatch.
            for _ in 0..2 {
                let callee = solver.value();
                solver.add(callee, function);
                solver.call(callee, Run::default(), dst, NONE);
                solver.settle();
            }
            let [first] = retries(&solver)[..] else {
                panic!("expected one wait")
            };
            let a = solver.terminal_text("a".into());
            let b = solver.terminal_text("b".into());
            solver.add(first, a);
            solver.settle();
            let [same, second] = retries(&solver)[..] else {
                panic!("expected the second wait")
            };
            assert_eq!(same, first);
            assert_ne!(second, first);
            solver.add(first, b);
            solver.settle();
            assert_eq!(retries(&solver), [first, second]);
            solver.add(second, b);
            solver.settle();
            assert_eq!(retries(&solver), [first, second]);
            assert!(solver.sets.contains(solver.root(dst), b));
            assert!(!solver.sets.contains(solver.root(dst), a));
        }
    }

    #[test]
    fn defaults_cannot_supply_another_slot_or_override_an_actual() {
        use crate::flow::solve::WorkOrder;
        for text in [
            "def f(x, *, y): return 'visitor'\nf.__kwdefaults__={'y':1}\n__import__(f())",
            "def f(x,y): return 'visitor'\nf.__defaults__=(1,)\n__import__(f())",
            "def f(x): return x\nf.__defaults__=('visitor',)\n__import__(f('bisect','helper'))",
            "def f(x): return x\nf.__defaults__=('visitor',)\n__import__(f('bisect'))",
        ] {
            for order in [WorkOrder::Oldest, WorkOrder::Newest] {
                let mut sources = Program(text);
                let mut solver =
                    Solver::new(&mut sources, &IMPORTER, SolveOptions { order, limit: None });
                solver.solve(&["__main__".into()]);
                let image = solver.seal_providers(ImportSites::Required).unwrap();
                assert!(
                    !image.modules().any(|m| image.name(m) == "visitor"),
                    "{order:?} {text}"
                );
            }
        }
    }

    #[test]
    fn replacing_code_leaves_an_unknown_import_target() {
        use crate::flow::solve::WorkOrder;
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            let mut sources = Program(
                "def f(x): return x\ndef g(): return 'bisect'\nf.__code__=g.__code__\n__import__(f())",
            );
            let mut solver =
                Solver::new(&mut sources, &IMPORTER, SolveOptions { order, limit: None });
            solver.solve(&["__main__".into()]);
            let image = solver.seal_providers(ImportSites::Required).unwrap();
            assert!(
                image
                    .unlistable()
                    .iter()
                    .any(|issue| issue.cause == ImportCause::Target)
            );
        }
    }

    #[test]
    fn missing_arguments_are_proved_per_call_in_both_images() {
        use crate::flow::solve::WorkOrder;
        let program = "def pick(name): return name\npick('visitor')\ntry: pick()\nexcept TypeError: pass\nclass Pick:\n    def __call__(self,name): return name\np=Pick()\n__import__(p('helper'))\ntry: missing=p()\nexcept TypeError: pass";
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            for providers in [false, true] {
                let mut sources = Program(program);
                let mut solver =
                    Solver::new(&mut sources, &IMPORTER, SolveOptions { order, limit: None });
                solver.solve(&["__main__".into()]);
                assert!(solver.report.raising > 0);
                if providers {
                    let image = solver.seal_providers(ImportSites::All).unwrap();
                    assert!(image.modules().any(|m| image.name(m) == "helper"));
                } else {
                    let image = solver.seal().unwrap();
                    assert!(image.modules().any(|m| image.name(m) == "helper"));
                }
            }
        }
    }

    #[test]
    fn only_the_selected_result_reaches_the_caller_and_both_bodies_run() {
        use crate::flow::solve::WorkOrder;
        for (text, expected) in [
            (
                "def pick(name, audit):\n    __import__(audit)\n    alias=name\n    return alias\na=pick('helper','pkg')\npick('visitor','ns.child')\n__import__(a)",
                &["helper", "ns.child", "pkg"][..],
            ),
            (
                "def pick(a,b,c,name): return c\narg=('helper',)\nother=('visitor',)\npick(*other,*other,*other,name='pkg')\n__import__(pick(*arg,*arg,*arg,name='ns.child'))",
                &["helper"],
            ),
            (
                "def pick(name): return name\ndef route(**kw): return pick(**kw)\nempty={}\nargs={'name':'visitor'}\n__import__(route(name='helper',**empty))\n__import__(route(**args))",
                &["helper", "visitor"],
            ),
            (
                "def pick(name='visitor'): return name\npick()\n__import__(pick(name='helper'))",
                &["helper"],
            ),
            (
                "def pick(*, name='helper'): return name\npick(name='visitor')\n__import__(pick())",
                &["helper"],
            ),
            (
                "def pick(name): return f'{name!s}'\nb=pick('visitor')\na=pick('helper')\n__import__(a)",
                &["helper"],
            ),
            (
                "def pick(name): return name\n__import__(pick('helper'))\n__import__(pick('visitor'))",
                &["helper", "visitor"],
            ),
            (
                "def pick(name): return name\npick('helper')\nempty=()\nkwargs={}\ntry: pick()\nexcept TypeError: pass\ntry: pick(*empty)\nexcept TypeError: pass\ntry: pick(**kwargs)\nexcept TypeError: pass",
                &[],
            ),
            // A nonlocal can change during reentry, even with one syntactic store.
            (
                "def factory():\n    saved: str\n    def pick(name, again):\n        nonlocal saved\n        saved=name\n        if again: pick('visitor',False)\n        return saved\n    return pick\n__import__(factory()('helper',True))",
                &["helper", "visitor"],
            ),
        ] {
            let mut hashes = Vec::new();
            for order in [WorkOrder::Oldest, WorkOrder::Newest] {
                let mut sources = Program(text);
                let mut solver =
                    Solver::new(&mut sources, &IMPORTER, SolveOptions { order, limit: None });
                solver.solve(&["__main__".into()]);
                hashes.push(solver.fingerprint());
                let image = solver.seal().unwrap();
                let mut actual: Vec<_> = image
                    .modules()
                    .map(|m| image.name(m))
                    .filter(|name| matches!(*name, "helper" | "visitor" | "pkg" | "ns.child"))
                    .collect();
                actual.sort_unstable();
                assert_eq!(actual, expected, "{order:?} {text}");
            }
            assert_eq!(hashes[0].unkeyed, 0, "{text}");
            assert_eq!(hashes[0], hashes[1], "{text}");
        }
    }

    #[test]
    fn a_changed_spelling_changes_the_fingerprint_even_without_a_reader() {
        use crate::flow::solve::WorkOrder;
        let run = |prefix, order| {
            let text = format!("key = 'leaf'\nname = f'{prefix}.{{key}}'");
            let mut sources = Program(&text);
            let mut solver = Solver::new(&mut sources, &[], SolveOptions { order, limit: None });
            solver.solve(&["__main__".into()]);
            let joined = crate::flow::Literal(Scalar::Str(format!("{prefix}.leaf").into()));
            assert!(!solver.literals.contains_key(&joined));
            let hash = solver.fingerprint();
            assert!(!solver.literals.contains_key(&joined));
            assert_eq!(hash.unkeyed, 0);
            solver.seal().unwrap();
            hash
        };
        let first = run("first", WorkOrder::Oldest);
        assert_ne!(first, run("other", WorkOrder::Oldest));
        assert_eq!(first, run("first", WorkOrder::Newest));
    }

    #[test]
    fn first_spelling_reader_preserves_seen_and_queued_conversions() {
        use crate::flow::solve::{Constraint, MemberAccess, ScalarOrigin, WorkOrder};
        use crate::value::PyInt;
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            for (first, duplicate) in [
                ("1", Scalar::Str("1".into())),
                ("'1'", Scalar::Int(PyInt::Small(1))),
            ] {
                let text = format!("key = {first}\nname = f'p{{key}}'");
                let mut sources = Program(&text);
                let mut solver =
                    Solver::new(&mut sources, &[], SolveOptions { order, limit: None });
                solver.solve(&["__main__".into()]);
                let group = solver
                    .kind
                    .iter()
                    .position(|&kind| kind == Kind::Text)
                    .unwrap();
                let field = solver.a[group];
                let row = solver.b[group];
                let format = solver
                    .constraints
                    .iter()
                    .find_map(|(_, op)| {
                        matches!(op, Constraint::Format { dst, .. } if dst == field).then_some(op)
                    })
                    .unwrap();
                // A later conversion gives the same bytes from another type.
                // The next distinct spelling has not been delivered yet.
                let other = solver.scalar(duplicate);
                let late = solver.scalar(Scalar::Str("2".into()));
                let other = solver.only(other);
                let late = solver.only(late);
                solver.settle();
                solver.watch(other, format);
                assert_eq!(solver.sets.len(row), 1);
                assert!(solver.sets.delta(row).is_empty());
                solver.watch(late, format);
                assert_eq!(solver.sets.len(row), 2);
                let before = solver.fingerprint();
                let [target, dst] = std::array::from_fn(|_| solver.value());
                solver.watch(
                    field,
                    Constraint::Member {
                        target,
                        access: MemberAccess::Read(dst),
                        from: NONE,
                    },
                );
                let observed = |solver: &Solver<'_>, text: &str| {
                    solver.names.find(text).is_some_and(|name| {
                        solver.constraints.iter().any(|key| {
                            key == (
                                target,
                                Constraint::Attribute {
                                    name,
                                    dst,
                                    from: NONE,
                                },
                            )
                        })
                    })
                };
                assert!(observed(&solver, "p1"));
                assert!(!observed(&solver, "p2"));
                let mut queued = Vec::new();
                solver.sets.delta(row).members(&mut queued);
                assert_eq!(queued.len(), 1);
                assert_eq!(solver.text_of(queued[0]).as_deref(), Some("p2"));
                assert_eq!(solver.b[queued[0] as usize], ScalarOrigin::Terminal as u32);
                assert_eq!(before, solver.fingerprint());
                solver.open(field);
                solver.settle();
                assert!(observed(&solver, "p1"));
                assert!(!observed(&solver, "p2"));
            }
        }
    }

    #[test]
    fn shared_window_keeps_spelling_subscriptions_with_their_reader() {
        use crate::flow::solve::{Constraint, Derived, WorkOrder, spellings::Affixes};
        for reverse in [false, true] {
            let mut sources = Program("");
            let mut solver = Solver::new(
                &mut sources,
                &[],
                SolveOptions {
                    order: WorkOrder::Oldest,
                    limit: None,
                },
            );
            let [src, field, key_dst, import_dst, batch] = std::array::from_fn(|_| solver.value());
            solver.open(src);
            let prefix = solver.scalar(Scalar::Str("p".into()));
            let empty = solver.scalar(Scalar::Str("".into()));
            let middle = solver.scalar(Scalar::Str("0".into()));
            let affixes = Affixes {
                prefix: solver.a[prefix as usize],
                suffix: solver.a[empty as usize],
            };
            let ty = solver.words.list;
            let space = solver.object(Kind::Container, ty, NONE);
            let key = Constraint::Key {
                space,
                src: NONE,
                dst: key_dst,
            };
            let level = Constraint::Level {
                globals: src,
                name: src,
                fromlist: src,
                dst: import_dst,
                from: NONE,
            };
            let [key_id, level_id] =
                [key, level].map(|rule| solver.constraints.register(src, rule, NONE).0);
            let mut readers = [key_id, level_id];
            if reverse {
                readers.reverse();
            }
            for _ in 0..Solver::POLL_WORDS * u64::BITS as usize {
                let object = solver.object(Kind::Container, ty, NONE);
                solver.add(batch, object);
            }
            let rejected = solver.sets.full(batch).to_vec();
            let before = solver.fed;
            solver.deliver(&readers, &rejected);
            assert_eq!(solver.fed, before);
            let _ = solver.group_text(field, affixes, middle);
            let mut group = Vec::new();
            solver.sets.full(field).members(&mut group);
            assert_eq!(group.len(), 1);
            solver.add(batch, group[0]);
            let mixed = solver.sets.full(batch).to_vec();
            let before = solver.report.unknown_imports;
            solver.deliver(&readers, &mixed);
            assert_eq!(solver.report.unknown_imports, before + 1);
            let row = solver.derived[&Derived::Spellings(field)];
            assert_eq!(
                solver
                    .list(solver.watchers[row as usize])
                    .collect::<Vec<_>>(),
                [key_id]
            );
            assert!(!solver.report.unfinished);
        }
    }

    #[test]
    fn grouped_strings_replay_to_early_and_late_readers_through_merges() {
        use crate::flow::solve::{Acquisition, Constraint, Derived, WorkOrder};
        use ruff_python_ast::ConversionFlag;
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            let mut sources = Program("");
            let mut solver = Solver::new(&mut sources, &[], SolveOptions { order, limit: None });
            let [input, field, early, last, left, right] = std::array::from_fn(|_| solver.value());
            let prefix = solver.scalar(Scalar::Str("p".into()));
            let empty = solver.scalar(Scalar::Str("".into()));
            let fragments = crate::flow::solve::spellings::Affixes {
                prefix: solver.a[prefix as usize],
                suffix: solver.a[empty as usize],
            };
            solver.watch(
                input,
                Constraint::Format {
                    fragments: Some(fragments),
                    conversion: ConversionFlag::None,
                    dst: field,
                    usage: crate::flow::solve::FormatUse::Body(NONE),
                },
            );
            let read = |dst| Constraint::Find {
                finder: Acquisition::Required,
                dst,
            };
            solver.watch(early, read(left));
            let first = solver.scalar(Scalar::Str("0".into()));
            solver.add(input, first);
            solver.settle();
            solver.merge(field, early);
            solver.merge(last, field);
            solver.settle();
            let mut group = Vec::new();
            solver.sets.full(solver.root(field)).members(&mut group);
            assert_eq!(group.len(), 1);
            assert_eq!(solver.kind[group[0] as usize], Kind::Text);
            solver.give(group[0]);
            solver.settle();
            solver.watch(last, read(right));
            let second = solver.scalar(Scalar::Str("1".into()));
            solver.add(input, second);
            solver.settle();
            let spelling = solver.derived[&Derived::Spellings(field)];
            assert_eq!(solver.sets.len(spelling), 2);
            assert_eq!(solver.sets.len(solver.root(last)), 1);
            for observed in [left, right] {
                let mut entries = Vec::new();
                solver
                    .sets
                    .full(solver.root(observed))
                    .members(&mut entries);
                let mut names: Vec<_> = entries
                    .iter()
                    .map(|&x| solver.names.text(solver.a[x as usize]))
                    .collect();
                names.sort_unstable();
                assert_eq!(names, ["p0", "p1"]);
            }
        }
    }

    #[test]
    fn spelling_delivery_uses_each_readers_current_receiver() {
        use crate::flow::solve::{Constraint, Derived, MemberAccess, WorkOrder};
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            for open_first in [false, true] {
                let mut sources = Program("key='0'\nname=f'p{key}'");
                let mut solver =
                    Solver::new(&mut sources, &[], SolveOptions { order, limit: None });
                solver.solve(&["__main__".into()]);
                let group = solver.kind.iter().position(|&k| k == Kind::Text).unwrap() as u32;
                let field = solver.a[group as usize];
                let payload = solver.derived[&Derived::Spellings(field)];
                let [changing, stable, target, first, second, other, third] =
                    std::array::from_fn(|_| solver.value());
                let reader = |dst| Constraint::Member {
                    target,
                    access: MemberAccess::Read(dst),
                    from: NONE,
                };
                solver.watch(changing, reader(first));
                solver.watch(stable, reader(second));
                if open_first {
                    solver.open(changing);
                }
                solver.add(changing, group);
                solver.add(stable, group);
                solver.settle();
                // The payload stays closed. One reader moves to an open
                // representative and the other still needs both spellings.
                // Make both merges move the original reader. The longer
                // watcher list determines which representative survives.
                for (value, count) in [(other, 2), (third, 4)] {
                    for _ in 0..count {
                        let dst = solver.value();
                        solver.watch(value, Constraint::Contents { dst });
                    }
                }
                solver.open(other);
                solver.merge(other, changing);
                assert_eq!(solver.root(changing), other);
                solver.merge(third, other);
                assert_eq!(solver.root(changing), third);
                solver.settle();
                let late = solver.terminal_text("p1".into());
                solver.join(payload, &[crate::flow::sets::singleton(late)]);
                solver.settle();
                let observed = |key, dst| {
                    solver.names.find(key).is_some_and(|name| {
                        solver.constraints.iter().any(|key| {
                            key == (
                                target,
                                Constraint::Attribute {
                                    name,
                                    dst,
                                    from: NONE,
                                },
                            )
                        })
                    })
                };
                assert_eq!(observed("p0", first), !open_first);
                assert!(!observed("p1", first));
                assert!(observed("p0", second) && observed("p1", second));
            }
        }
    }

    #[test]
    fn formatted_values_drive_comparisons_members_and_relative_imports() {
        use crate::flow::solve::WorkOrder;
        let members = [IMPORTER[0], NativeMember::callable("getattr")];
        for (text, target) in [
            (
                "def load(k): __import__(f'{k}r')\nload('helpe')\nload('visito')",
                "visitor",
            ),
            (
                "key='alue'\nif f'v{key}' == 'value':\n    import helper",
                "helper",
            ),
            ("key='alue'\nif f'v{key}':\n    import helper", "helper"),
            (
                "class C:\n    def run(self):\n        import helper\nkey='un'\ngetattr(C(),f'r{key}')()",
                "helper",
            ),
            (
                "key='kg'\n__package__=f'p{key}'\nfrom . import child",
                "pkg.child",
            ),
            (
                "key='hild'\n__import__('pkg',fromlist=(f'c{key}',))",
                "pkg.child",
            ),
        ] {
            let mut hashes = Vec::new();
            for order in [WorkOrder::Oldest, WorkOrder::Newest] {
                let mut sources = Program(text);
                let mut solver =
                    Solver::new(&mut sources, &members, SolveOptions { order, limit: None });
                solver.solve(&["__main__".into()]);
                hashes.push(solver.fingerprint());
                let image = solver.seal().unwrap();
                assert!(
                    image.modules().any(|m| image.name(m) == target),
                    "{order:?} {text}"
                );
            }
            assert_eq!(hashes[0].unkeyed, 0, "{text}");
            assert_eq!(hashes[0], hashes[1], "{text}");
        }
    }

    #[test]
    fn formatting_dispatches_on_the_converted_string_subclass() {
        use crate::flow::solve::WorkOrder;
        for suffix in ["!s", "!r", "!a", "!s:width"] {
            let text = format!(
                "class S(str):\n    def __format__(self, spec):\n        __import__('visitor')\n        return 'end'\nclass X:\n    def __str__(self): return S('s')\n    def __repr__(self): return S('r')\nname = f'{{X(){suffix}}}'"
            );
            let members = [IMPORTER[0], NativeMember::callable("str")];
            let mut hashes = Vec::new();
            for order in [WorkOrder::Oldest, WorkOrder::Newest] {
                let mut sources = Program(&text);
                let mut solver =
                    Solver::new(&mut sources, &members, SolveOptions { order, limit: None });
                solver.solve(&["__main__".into()]);
                hashes.push(solver.fingerprint());
                assert_eq!(hashes.last().unwrap().unkeyed, 0, "{order:?} {text}");
                let image = solver.seal().unwrap();
                assert!(
                    image.modules().any(|m| image.name(m) == "visitor"),
                    "{order:?} {text}"
                );
            }
            assert_eq!(hashes[0], hashes[1], "{text}");
        }
    }

    #[test]
    fn formatting_retains_registered_methods_and_opaque_descriptors() {
        use crate::flow::solve::WorkOrder;
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            // An unrelated descriptor is not a reason to discard an exact
            // string conversion or execute the descriptor.
            let members = [descriptor("str", "__repr__", "str")];
            let mut sources = Program("key = 'lper'\nname = f'he{key!s}'");
            let mut solver =
                Solver::new(&mut sources, &members, SolveOptions { order, limit: None });
            solver.observe_natives();
            let report = solver.run("__main__");
            assert!(report.natives.is_empty());
            let group = solver.kind.iter().position(|&k| k == Kind::Text).unwrap() as u32;
            assert!(solver.all_text(group, |text| text == "helper"));
            solver.seal().unwrap();
            for (slot, opaque) in [
                (method("str", "__format__", "str"), false),
                (descriptor("str", "__format__", "str"), true),
            ] {
                let mut sources = Program("key = 17\nname = f'tag{key!r}'");
                let members = [slot, method("int", "__repr__", "int")];
                let mut solver =
                    Solver::new(&mut sources, &members, SolveOptions { order, limit: None });
                solver.observe_natives();
                let report = solver.run("__main__");
                assert!(!report.unfinished);
                for selector in ["int.__repr__", "str.__format__"] {
                    assert!(
                        report.natives.iter().any(|name| name == selector),
                        "{order:?} {selector}"
                    );
                }
                assert_eq!(
                    report
                        .open_natives
                        .iter()
                        .any(|name| name == "str.__format__"),
                    opaque
                );
                solver.seal().unwrap();
            }
        }
    }

    #[test]
    fn formatted_imports_respect_byte_limits_and_target_dependent_escapes() {
        use crate::flow::solve::WorkOrder;
        for (key, suffix, exact) in [
            ("é".repeat(2047), "", true),
            ("é".repeat(2048), "", false),
            ("x".into(), "!r", true),
            ("\u{a0}".into(), "!r", false),
        ] {
            let text = format!("key = '{key}'\n__import__(f'a{{key{suffix}}}b')");
            for order in [WorkOrder::Oldest, WorkOrder::Newest] {
                let mut sources = Program(&text);
                let mut solver =
                    Solver::new(&mut sources, &IMPORTER, SolveOptions { order, limit: None });
                solver.solve(&["__main__".into()]);
                let image = solver.seal().unwrap();
                let expected = if suffix.is_empty() {
                    format!("a{key}b")
                } else {
                    "a'x'b".into()
                };
                assert_eq!(image.absent_names().any(|name| name == expected), exact);
                assert_eq!(
                    image
                        .unlistable()
                        .iter()
                        .any(|i| i.cause == ImportCause::Target),
                    !exact
                );
            }
        }
    }

    #[test]
    fn reflected_names_cannot_renew_formatting_and_equal_keys_stay_narrow() {
        use crate::flow::solve::WorkOrder;
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            let mut sources = Program(
                "class Hook:\n    def __getattr__(self,k):\n        __import__('visitor')\n        return getattr(self,f'x{k}')\nHook().probe",
            );
            let members = [IMPORTER[0], NativeMember::callable("getattr")];
            let mut solver =
                Solver::new(&mut sources, &members, SolveOptions { order, limit: None });
            solver.solve(&["__main__".into()]);
            assert!(solver.names.find("xprobe").is_none());
            let image = solver.seal().unwrap();
            assert!(image.modules().any(|m| image.name(m) == "visitor"));

            let mut sources = Program("globals()['key' if __loader__ else f'k{\"ey\"}']=1");
            let members = [NativeMember::callable("globals")];
            let mut solver =
                Solver::new(&mut sources, &members, SolveOptions { order, limit: None });
            solver.solve(&["__main__".into()]);
            let image = solver.seal().unwrap();
            let main = image
                .modules()
                .find(|&m| image.name(m) == "__main__")
                .unwrap();
            assert_eq!(image.wide_stores(main).count(), 0);
            assert_eq!(image.row().foreign_stores, 1);
        }
    }

    #[test]
    fn an_escaped_importer_reaches_open_calls_before_and_after_its_store() {
        let members = IMPORTER;
        for newest_first in [false, true] {
            let mut sources =
                Program("items = [__import__]\nitems[0]('helper')\nitems[0](f'plug_{__name__}')\n");
            let mut solver = Solver::new(&mut sources, &members, SolveOptions::default());
            solver.options.order = if newest_first {
                crate::flow::solve::WorkOrder::Newest
            } else {
                crate::flow::solve::WorkOrder::Oldest
            };
            solver.solve(&["__main__".to_owned()]);
            let solved = solver.seal().unwrap();
            assert!(solved.modules().any(|m| solved.name(m) == "helper"));
            let lines: Vec<_> = solved
                .unlistable()
                .iter()
                .filter(|issue| issue.cause == ImportCause::Target)
                .filter_map(|issue| issue.site.as_ref())
                .map(|&site| {
                    solved
                        .source(site.module)
                        .unwrap()
                        .tree()
                        .source_key(solved.site_node(site))
                        .line
                })
                .collect();
            assert_eq!(lines, [3]);
        }
    }

    #[test]
    fn a_source_import_callable_keeps_the_call_site() {
        let solved = image(
            "from importlib import import_module as load\nload('helper')\nload(f'plug_{__name__}')\n",
            None,
        )
        .unwrap();
        assert!(solved.modules().any(|m| solved.name(m) == "helper"));
        assert!(
            solved
                .unlistable()
                .iter()
                // Without a source, `importlib` is open and so is its call.
                .filter(|issue| matches!(issue.cause, ImportCause::Target | ImportCause::Open))
                .filter_map(|issue| issue.site.as_ref())
                .any(|&site| {
                    solved.name(site.module) == "__main__"
                        && solved
                            .source(site.module)
                            .unwrap()
                            .tree()
                            .source_key(solved.site_node(site))
                            .line
                            == 3
                })
        );
    }

    #[test]
    fn each_call_that_asks_for_an_absent_module_reaches_the_image() {
        use crate::flow::solve::WorkOrder;
        let text = "import importlib\nimportlib.import_module('mmap')\ndef again():\n    importlib.import_module('mmap')\nagain()\n";
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            let mut sources = Program(text);
            let mut solver =
                Solver::new(&mut sources, &IMPORTER, SolveOptions { order, limit: None });
            solver.solve(&["__main__".into()]);
            let image = solver.seal_providers(ImportSites::Required).unwrap();
            let lines: Vec<_> = image
                .absent()
                .iter()
                .filter(|row| &*row.name == "mmap")
                .map(|row| {
                    let site = row.site.expect("a statement asks");
                    let tree = image.source(site.module).unwrap().tree();
                    let line = tree.source_key(image.site_node(site)).line;
                    (image.name(site.module), line)
                })
                .collect();
            assert_eq!(lines, [("__main__", 2), ("__main__", 4)], "{order:?}");
        }
    }

    fn providers_of(text: &str, order: crate::flow::solve::WorkOrder) -> Image<ProvidersOnly> {
        let mut sources = Program(text);
        let mut solver = Solver::new(&mut sources, &IMPORTER, SolveOptions { order, limit: None });
        solver.solve(&["__main__".into()]);
        solver.seal_providers(ImportSites::All).unwrap()
    }

    #[test]
    fn an_empty_last_part_asks_for_the_parent_first_at_each_site() {
        use crate::flow::solve::WorkOrder;
        let text = "import importlib\n__import__('gone.')\ndef again():\n    __import__('gone.')\nagain()\nimportlib.import_module('helper.')\n";
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            let image = providers_of(text, order);
            // No other statement names it: the request loads the parent.
            assert!(
                image.modules().any(|m| image.name(m) == "helper"),
                "{order:?}"
            );
            let rows: Vec<_> = (image.absent().iter())
                .filter(|row| row.name.starts_with("gone") || row.name.starts_with("helper"))
                .map(|row| {
                    let site = row.site.expect("a statement asks");
                    let tree = image.source(site.module).unwrap().tree();
                    (&*row.name, tree.source_key(image.site_node(site)).line)
                })
                .collect();
            let expected = [("gone", 2), ("gone", 4), ("helper.", 6)];
            assert_eq!(rows, expected, "{order:?}");
        }
    }

    #[test]
    fn the_work_order_does_not_choose_the_rows_of_two_sites_that_share_names() {
        use crate::flow::solve::WorkOrder;
        let text = "def one(name):\n    __import__(name)\ndef two(name):\n    __import__(name)\nfor name in ('gone.', 'lost..part', 'gone.part', 'helper.'):\n    one(name)\n    two(name)\n";
        let [oldest, newest] =
            [WorkOrder::Oldest, WorkOrder::Newest].map(|order| providers_of(text, order));
        let names = |image: &Image<ProvidersOnly>| -> Vec<String> {
            image.modules().map(|m| image.name(m).to_owned()).collect()
        };
        assert_eq!(names(&oldest), names(&newest));
        assert_eq!(oldest.loaded(), newest.loaded());
        assert_eq!(oldest.absent(), newest.absent());
        assert_eq!(oldest.unlistable(), newest.unlistable());
        // Each name has a row at each of the two sites.
        for name in ["gone", "lost", "helper."] {
            let rows = oldest.absent().iter().filter(|row| &*row.name == name);
            assert_eq!(rows.count(), 2, "{name}");
        }
    }

    #[test]
    fn the_first_module_is_asked_for_only_when_something_imports_it() {
        let module = |image: &Image, name: &str| {
            (image.modules())
                .find(|&module| image.name(module) == name)
                .expect("the module")
        };
        // The build starts the first module. Nothing asks for it by name.
        let alone = image("import helper\n", None).expect("a finished solve");
        assert!(!alone.asked(module(&alone, "__main__")));
        assert!(alone.asked(module(&alone, "helper")));
        // An import of the first module's own name is an ask.
        let again = image("import __main__\n", None).expect("a finished solve");
        assert!(again.asked(module(&again, "__main__")));
        for text in ["pass", "import named_entry"] {
            let mut sources = Program(text);
            let mut solver = Solver::new(&mut sources, &[], SolveOptions::default());
            solver.solve(&["named_entry".into()]);
            let named = solver.seal().unwrap();
            assert_eq!(named.asked(module(&named, "named_entry")), text != "pass");
        }
    }
}
