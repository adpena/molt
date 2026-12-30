//! Partial escape analysis with materialization (design 79, part 4; HF-682).
//!
//! A planned allocation of a quiet class (fact 1: its release, and every
//! release of what its fields hold, runs no code), or a quiet fresh tuple or
//! dict (`TirOp::fresh_container`, V4: its fields are its constructor
//! operands and nothing stores into it), becomes a set of SSA field values
//! when every use of the object is one this pass understands:
//!
//! * a fixed-offset store proven to run on its inline path (the fresh-store
//!   proof, part 2) replaces a field value;
//! * a fixed-offset load of a known field becomes an owned alias of the value;
//! * a copy or an owned alias (`binding_alias`) names the same object, and a
//!   lifetime boundary (`CustodyEnd`) of a quiet object goes;
//! * an edge passes the object to a block parameter every edge of which
//!   passes the same web of objects or `None` (a header carrying a lazy home
//!   binding, part 3): the parameter becomes one parameter per field;
//! * a frame home write is a materialization point: the object is allocated
//!   there (an instance with its fields stored in layout order, a tuple or
//!   dict by its constructor over the current fields), and the write takes
//!   it;
//! * any other use is an escape (a call, a return, a store into another
//!   object, an identity test, an edge to a parameter outside the web): the
//!   object is materialized there, once on the path, and the use reads it.
//!
//! Owned placement (part 3) runs first and leaves home writes only where a
//! reader runs, so an object whose writes are all cold is allocated only on
//! cold paths, and an object that escapes only after a loop is allocated
//! once, after it.
//!
//! The pass tracks, per object, whether it is materialized on the paths
//! reaching a point (PEA's *materialized* state): `Virtual`, `Real` (a value
//! names the object) or `Mixed` (a parameter carries the object, or `None`
//! where it is still virtual), and whether the home slot holds it. A write
//! of a materialized object the slot holds is dropped; one the slot may not
//! hold writes the object; an escape reads it. A site after a `Mixed` merge
//! tests the parameter and materializes only on `None`. A web parameter
//! some edge passes `None` (a binding before its loop's first iteration)
//! carries a presence flag: a site tests it first and reads `None` (a write
//! writes `None`) where the binding held `None`. A field access after a
//! possible materialization, and an exception edge that merges materialized
//! paths, refuse the candidate.
//!
//! Invariants:
//! 1. Identity: one object per path, whatever its names. A materialization
//!    happens at most once per path, at the first write or escape; every
//!    later use reads that object. An object may have several names (an edge
//!    passes it to a parameter while the old name lives on), and the pass
//!    keeps its state by name. So the dataflow also carries which names may
//!    have one object: a build or a store through one puts the others out of
//!    date, and a candidate read through such a name is refused.
//! 2. Reference counts: a virtual object owns no reference. Each field value
//!    keeps its own SSA reference until its last use; a materialization's
//!    stores retain it as the eager stores did. Drop insertion runs after this
//!    pass. The field values are exact builtin scalars or quiet instances, so
//!    their release time is unobservable (fact 1). A lifetime boundary of a
//!    field value would end that reference while the virtual object still
//!    holds the value, so it goes too, and so does one of an instance's class:
//!    a materialization reads the class. A field value that borrows another
//!    owner's reference gets one where the object took its own
//!    (`held_owners`).
//! 3. Frame state: a reader sees the object a write materializes from the
//!    field values the eager object held at that point, or `None` where the
//!    binding held `None`.
//! 4. Allocation failure: the allocation is fixed-size, so its failure ends
//!    the process wherever it is materialized and raises nothing (verified
//!    subset contract, "Allocation failure").
//! 5. Contents: after an escape, a callee may change the object, so a field
//!    access after a possible materialization refuses the candidate.

use crate::tir::op_kinds_generated::ProofKind;
use molt_ir::backend_environment::BackendEnvironment;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use molt_ir::OpKind;
use molt_ir::deterministic_hash::{HashMap, HashSet};

use crate::tir::blocks::{BlockId, Terminator};
use crate::tir::function::TirFunction;
use crate::tir::ops::{OpCode, TirOp};
use crate::tir::types::TirType;
use crate::tir::values::{TirValue, ValueId};

use super::PassStats;

mod held_owners;
#[cfg(test)]
mod tests;

use held_owners::HeldOwners;

/// One field word's value at a program point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    /// The allocation's immortal missing word: never stored.
    Missing,
    Value(ValueId),
    /// The parameter that this block gives the field of the object that this
    /// name names: the paths into the block hold different values.
    Merged(BlockId, ValueId),
    /// The paths disagree and no parameter can say how: one never stored the
    /// field, or the block is an exception handler, which takes none.
    Unknown,
}

/// Field values by offset.
type Fields = BTreeMap<i64, Field>;

/// The parameter of each merged field: by block, object name and offset.
type Replacement = HashMap<(BlockId, ValueId, i64), ValueId>;

/// Whether the web's home slot holds the materialized object, on the paths
/// that materialized it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Holds,
    /// A materialization did not write the slot, or something else wrote it
    /// after.
    Stale,
    Mixed,
}

impl Slot {
    fn meet(self, other: Self) -> Self {
        if self == other { self } else { Self::Mixed }
    }
}

/// An object root's state on the paths reaching a point (PEA's virtual or
/// materialized state, invariant 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Publication {
    /// No path materialized it: its fields are SSA values.
    Virtual,
    /// Every path materialized it; a value names the object.
    Real(Slot),
    /// Some paths materialized it: a parameter carries the object, or
    /// `None` on the paths where it is still virtual.
    Mixed(Slot),
}

impl Publication {
    fn meet(self, other: Self) -> Self {
        match (self, other) {
            (Self::Virtual, Self::Virtual) => Self::Virtual,
            (Self::Real(a), Self::Real(b)) => Self::Real(a.meet(b)),
            (Self::Virtual, Self::Real(slot) | Self::Mixed(slot))
            | (Self::Real(slot) | Self::Mixed(slot), Self::Virtual) => Self::Mixed(slot),
            (Self::Real(a) | Self::Mixed(a), Self::Real(b) | Self::Mixed(b)) => {
                Self::Mixed(a.meet(b))
            }
        }
    }

    /// The state after something other than the web writes the slot.
    fn clobbered(self) -> Self {
        match self {
            Self::Virtual => Self::Virtual,
            Self::Real(_) => Self::Real(Slot::Stale),
            Self::Mixed(_) => Self::Mixed(Slot::Stale),
        }
    }

    /// The state after an escape materializes the object where it is still
    /// virtual: that materialization writes no slot.
    fn escaped(self) -> Self {
        match self {
            Self::Virtual => Self::Real(Slot::Stale),
            Self::Real(slot) => Self::Real(slot),
            Self::Mixed(slot) => Self::Real(slot.meet(Slot::Stale)),
        }
    }
}

/// Publication of each object root (the allocation, the web parameters).
type Publications = BTreeMap<ValueId, Publication>;

/// What the paths reaching a point did to the web's objects, by name: the
/// allocation and each web parameter are names, and two may name one object.
#[derive(Clone, Default, PartialEq, Eq)]
struct Names {
    publications: Publications,
    /// For each name, the others that may name its object: a symmetric
    /// relation. An edge into a web parameter makes it; an allocation makes
    /// an object no other name has. States share it until one changes it: a
    /// state is copied at each check and edge, and few of them change names.
    same: Rc<BTreeMap<ValueId, BTreeSet<ValueId>>>,
    /// The names whose object may have been built or stored into under
    /// another name while the pass still held it as fields: what the pass
    /// knows of them is out of date (invariant 1). A `Real` name reads the
    /// object itself and is never one of them.
    outdated: BTreeSet<ValueId>,
}

impl Names {
    /// The other names of `name`'s object.
    fn others(&self, name: ValueId) -> impl Iterator<Item = ValueId> + '_ {
        self.same.get(&name).into_iter().flatten().copied()
    }

    /// `name` stops naming what it named.
    fn forget(&mut self, name: ValueId) {
        if self.same.contains_key(&name) {
            let same = Rc::make_mut(&mut self.same);
            for other in same.remove(&name).into_iter().flatten() {
                if let Some(names) = same.get_mut(&other) {
                    names.remove(&name);
                    if names.is_empty() {
                        same.remove(&other);
                    }
                }
            }
        }
        self.outdated.remove(&name);
        self.publications.remove(&name);
    }

    /// `name` names a new object.
    fn allocate(&mut self, name: ValueId) {
        self.forget(name);
        self.publications.insert(name, Publication::Virtual);
    }

    /// `name` names the object itself from here on.
    fn publish(&mut self, name: ValueId, publication: Publication) {
        self.outdated.remove(&name);
        self.publications.insert(name, publication);
    }

    /// The object `name` names is built or stored into.
    fn change(&mut self, name: ValueId) {
        let same = Rc::clone(&self.same);
        for &other in same.get(&name).into_iter().flatten() {
            if !matches!(self.publications.get(&other), Some(Publication::Real(_))) {
                self.outdated.insert(other);
            }
        }
    }

    /// The state of the object a write or an escape reads through `name`,
    /// which builds it on the paths where it is still virtual.
    fn read(
        &mut self,
        name: ValueId,
        unknown: EscapeRefusal,
    ) -> Result<Publication, EscapeRefusal> {
        let before = *self.publications.get(&name).ok_or(unknown)?;
        if self.outdated.contains(&name) {
            return Err(EscapeRefusal::ChangedUnderAnotherName);
        }
        if !matches!(before, Publication::Real(_)) {
            self.change(name);
        }
        Ok(before)
    }

    /// Bind each web parameter of an edge out of `from` to the name the edge
    /// passes, or to `None`.
    fn bind(&mut self, from: &Self, passed: &[(ValueId, Option<ValueId>)]) {
        for &(param, _) in passed {
            self.forget(param);
        }
        for (at, &(param, input)) in passed.iter().enumerate() {
            let publication = input.and_then(|input| from.publications.get(&input));
            let publication = publication.copied().unwrap_or(Publication::Virtual);
            self.publications.insert(param, publication);
            let Some(input) = input else {
                continue;
            };
            if from.outdated.contains(&input) {
                self.outdated.insert(param);
            }
            // The names of the object that live on, and the parameters this
            // edge gave one of them.
            let named = |name: ValueId| {
                name == input
                    || from
                        .same
                        .get(&input)
                        .is_some_and(|names| names.contains(&name))
            };
            let kept = from
                .others(input)
                .chain([input])
                .filter(|name| self.publications.contains_key(name))
                .filter(|name| passed.iter().all(|(param, _)| param != name));
            let bound = passed[..at]
                .iter()
                .filter(|(_, input)| input.is_some_and(named))
                .map(|&(param, _)| param);
            let names: BTreeSet<ValueId> = kept.chain(bound).collect();
            if names.is_empty() {
                continue;
            }
            let same = Rc::make_mut(&mut self.same);
            for &name in &names {
                same.entry(name).or_default().insert(param);
            }
            same.entry(param).or_default().extend(names);
        }
    }

    /// Meet `other` into this state; whether it changed.
    fn meet(&mut self, other: &Self) -> bool {
        let mut changed = false;
        self.publications
            .retain(|name, publication| match other.publications.get(name) {
                Some(&other) => {
                    let met = publication.meet(other);
                    changed |= met != *publication;
                    *publication = met;
                    true
                }
                None => {
                    changed = true;
                    false
                }
            });
        if !Rc::ptr_eq(&self.same, &other.same) {
            for (name, names) in other.same.iter() {
                if !self
                    .same
                    .get(name)
                    .is_some_and(|known| names.is_subset(known))
                {
                    let known = Rc::make_mut(&mut self.same).entry(*name).or_default();
                    known.extend(names.iter().copied());
                    changed = true;
                }
            }
        }
        for &name in &other.outdated {
            changed |= self.outdated.insert(name);
        }
        changed
    }
}

/// The publication dataflow's result for one candidate.
struct PublicationPlan {
    /// The state before each write and escape.
    at: BTreeMap<(BlockId, usize), Publication>,
    /// Merge blocks that carry an object root's materialized object in a
    /// parameter.
    params: BTreeSet<(BlockId, ValueId)>,
    /// Each block's publications on entry.
    entry: HashMap<BlockId, Publications>,
}

/// How the pass rewrites one operation of a virtualized web. A site at
/// index `block.ops.len()` is the block's terminator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Use {
    Allocation,
    Store,
    Load,
    Copy,
    /// A frame home write: the object is materialized into the slot.
    Materialize,
    /// Any other use (a call, a return, a store into another object, an
    /// identity test, an edge to a parameter outside the web): the object is
    /// materialized once on the path and the use reads it.
    Escape,
}

/// What a virtual allocation is, and how a materialization rebuilds it.
enum Kind {
    /// A planned instance of a quiet class: fields are fixed-offset words; a
    /// proven store replaces one; a materialization allocates the class and
    /// stores each field using the original allocation's metadata.
    Instance { class: ValueId, template: TirOp },
    /// A fresh tuple or dict (`TirOp::fresh_container`): fields are its
    /// constructor operands by position, and nothing stores into it; a
    /// materialization reruns the constructor over the current fields.
    Constructor { template: TirOp },
}

/// A candidate allocation's analysis, before any rewrite.
struct Plan {
    kind: Kind,
    span: Option<(u32, u32)>,
    /// Web block parameters: block -> parameter indices.
    params: BTreeMap<BlockId, Vec<usize>>,
    /// The field parameters each block takes: by object name, the offsets.
    merged: BTreeMap<BlockId, BTreeMap<ValueId, Vec<i64>>>,
    uses: BTreeMap<(BlockId, usize), Use>,
    /// The field values at each load or materialization, by site.
    fields_at: BTreeMap<(BlockId, usize), Fields>,
    /// The fields each edge passes for a name its target merges: (pred, edge
    /// index, name) -> fields, or `None` when the edge passes `None`.
    edge_fields: BTreeMap<(BlockId, usize, ValueId), Option<Fields>>,
    /// The object root each edge passes into a web parameter, or `None`.
    edge_roots: BTreeMap<(BlockId, usize, ValueId), Option<ValueId>>,
    /// The allocation's result.
    root: ValueId,
    /// Each value's object, through copies and home-store views.
    object_of: HashMap<ValueId, ValueId>,
    /// The object root each escape reads.
    escape_root: BTreeMap<(BlockId, usize), ValueId>,
    /// Web parameters some edge passes `None`: each carries a presence flag.
    maybe_none: BTreeSet<ValueId>,
    publication: PublicationPlan,
}

impl Plan {
    /// The values the virtual object holds: its fields, and an instance's
    /// class, each by the name `object_of` resolves it to (invariant 2).
    fn held_values(&self) -> HashSet<ValueId> {
        let fields = self
            .fields_at
            .values()
            .chain(self.edge_fields.values().flatten())
            .flat_map(BTreeMap::values)
            .filter_map(|field| match field {
                Field::Value(value) => Some(*value),
                Field::Missing | Field::Merged(..) | Field::Unknown => None,
            });
        let class = match &self.kind {
            Kind::Instance { class, .. } => Some(*class),
            Kind::Constructor { .. } => None,
        };
        fields
            .chain(class)
            .map(|value| super::value_identity::resolve_copy(&self.object_of, value))
            .collect()
    }
}

/// Why the pass leaves an allocation on the heap: the fact it lacks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EscapeRefusal {
    /// No `ReleaseUnobservable` proof: release observability did not find
    /// the release quiet (its module report names why).
    NotQuiet,
    AllocationShape,
    NoFixedLayout,
    Handlers,
    OperandNamesWeb,
    EscapeReadsTwoObjects,
    StoreNotFresh,
    LoadOutsideLayout,
    EagerHomeStore,
    StoreObjectUnknown,
    /// The object is read where one path stored this field and another did
    /// not, or where a handler joins paths with different values.
    PathsDisagree {
        field: i64,
    },
    LoadWordUnheld,
    EdgeFieldsUnknown,
    NothingToDefer,
    ClassDoesNotDominate,
    GuardInLoopBoundary,
    TwoGuardsInBlock,
    AccessAfterMaterialization,
    /// The object may be built or stored into under one name and read under
    /// another (invariant 1).
    ChangedUnderAnotherName,
    /// An exception handler, which takes no block arguments, joins paths
    /// where the object is materialized and paths where it is not.
    ExceptionEdgeMerge {
        handler: BlockId,
    },
    ReuseWritesTwoSlots,
    EscapeObjectUnknown,
    ReaderObjectUnknown,
    ClassUndefined,
    WriteObjectUnknown,
    /// A block that no path reaches names the object: the rewrite, which
    /// follows the paths, would leave that name without a value.
    NamedOffEveryPath,
    /// The class is borrowed, and the borrow may end before a
    /// materialization reads it.
    ClassBorrowEnds,
}

impl std::fmt::Display for EscapeRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotQuiet => "no ReleaseUnobservable proof: its release may run code",
            Self::AllocationShape => "allocation shape",
            Self::NoFixedLayout => "no fixed layout",
            Self::Handlers => "the body has handlers: a materialization may sit in another region",
            Self::OperandNamesWeb => "a constructor operand names the web",
            Self::EscapeReadsTwoObjects => "an escape reads two objects of the web",
            Self::StoreNotFresh => "a store into the object is not proven fresh",
            Self::LoadOutsideLayout => "a load outside the layout",
            Self::EagerHomeStore => "an eager home store keeps a view of the object",
            Self::StoreObjectUnknown => "a store's object is not known here",
            Self::PathsDisagree { field } => {
                return write!(f, "paths disagree on the field at {field}");
            }
            Self::LoadWordUnheld => "a load of a word the object may not hold",
            Self::EdgeFieldsUnknown => "an edge passes an object whose fields are not known",
            Self::NothingToDefer => {
                "every path from the allocation reaches its materializations and reads no field"
            }
            Self::ClassDoesNotDominate => "the class does not dominate a materialization",
            Self::GuardInLoopBoundary => "a guarded materialization sits in loop boundary metadata",
            Self::TwoGuardsInBlock => "a block holds two guarded materializations",
            Self::ChangedUnderAnotherName => {
                "the object may change under one name and be read under another"
            }
            Self::AccessAfterMaterialization => {
                "a field access after the object may be materialized"
            }
            Self::ExceptionEdgeMerge { handler } => {
                return write!(
                    f,
                    "an exception edge merges materialized paths at {handler:?}"
                );
            }
            Self::ReuseWritesTwoSlots => {
                "a web that reuses a materialization writes more than one slot"
            }
            Self::EscapeObjectUnknown => "an escape's object is not known here",
            Self::ReaderObjectUnknown => "a reader's object is not known here",
            Self::ClassUndefined => "the class has no definition",
            Self::WriteObjectUnknown => "a write's object is not known here",
            Self::NamedOffEveryPath => "a block that no path reaches names the object",
            Self::ClassBorrowEnds => "the class is borrowed and may end before a materialization",
        })
    }
}

/// An allocation the pass declined, with the reason.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DeclinedSite {
    pub site: (BlockId, usize),
    pub refusal: EscapeRefusal,
}

/// Virtualize every planned allocation of a quiet class whose uses are all
/// virtualizable (module docs).
pub fn run(environment: &BackendEnvironment, func: &mut TirFunction) -> PassStats {
    if !crate::tir::pass_manager::trace_func_enabled(environment, &func.name) {
        return run_recording(func).0;
    }
    // The rewrite moves ops, so read each site's kind before it runs.
    let kind_at = |func: &TirFunction, (block, index): (BlockId, usize)| {
        func.block(block)
            .ops
            .get(index)
            .map_or_else(String::new, |op| match op.origin {
                Some(origin) => format!("{origin:?}"),
                None => format!("{:?}", op.opcode),
            })
    };
    let before = func.clone();
    let (stats, declined) = run_recording(func);
    for DeclinedSite { site, refusal } in declined {
        let kind = kind_at(&before, site);
        let cause = match refusal {
            EscapeRefusal::NotQuiet => before.block(site.0).ops.get(site.1).map_or("", |op| {
                super::release_observability::unproven_release_cause(&before, op)
            }),
            _ => "",
        };
        let cause = if cause.is_empty() {
            String::new()
        } else {
            format!(" ({cause})")
        };
        // One write per line: backend workers share the log, and a line
        // written in pieces interleaves with theirs.
        let line = format!(
            "[TIR-PEA] {} {site:?} {kind}: refused: {refusal}{cause}\n",
            func.name
        );
        let _ = std::io::Write::write_all(&mut std::io::stderr().lock(), line.as_bytes());
    }
    stats
}

/// [`run`], returning each allocation left on the heap with the fact it
/// lacks, in site order.
pub fn run_recording(func: &mut TirFunction) -> (PassStats, Vec<DeclinedSite>) {
    let mut stats = PassStats::default();
    let mut refused: BTreeMap<(BlockId, usize), EscapeRefusal> = BTreeMap::new();
    let mut owners: Option<HeldOwners> = None;
    // The objects still to try. A round takes one out, so the rounds end. This
    // pass's own materializations never enter: each sits where an escape or a
    // write needs it.
    let mut open: Option<HashSet<ValueId>> = None;
    loop {
        let facts = BodyFacts::of(func);
        let candidates = candidate_sites(func, &facts.executable);
        let open = open.get_or_insert_with(|| candidates.iter().map(|&(_, root)| root).collect());
        // Positions moved: plan again from the rewritten body.
        refused.clear();
        let mut rewrote = false;
        for (site, root) in candidates {
            if !open.contains(&root) {
                continue;
            }
            let planned = plan(func, &facts, site).and_then(|plan| {
                let owners = owners.get_or_insert_with(|| HeldOwners::new(func));
                owners.hold(func, plan)
            });
            match planned {
                Ok(plan) => {
                    apply(func, plan, &mut stats);
                    assert!(
                        !allocates(func, root),
                        "partial escape left {root:?} of {} allocated after its rewrite",
                        func.name
                    );
                    open.remove(&root);
                    rewrote = true;
                    break;
                }
                Err(refusal) => {
                    refused.insert(site, refusal);
                }
            }
        }
        if !rewrote {
            if let Some(owners) = owners {
                owners.finish(func);
            }
            let unproven = unproven_sites(func).map(|site| (site, EscapeRefusal::NotQuiet));
            refused.extend(unproven);
            let declined = refused
                .into_iter()
                .map(|(site, refusal)| DeclinedSite { site, refusal });
            return (stats, declined.collect());
        }
    }
}

/// Whether an operation of `func` makes `root`.
fn allocates(func: &TirFunction, root: ValueId) -> bool {
    func.blocks()
        .flat_map(|block| &block.ops)
        .any(|op| op.results.contains(&root))
}

/// What every candidate of one body reads. Built again after each rewrite of
/// the body. A plan that is not refused early still sweeps every executable
/// block, and a refused candidate is planned again in each round.
struct BodyFacts {
    has_handlers: bool,
    /// The blocks a path from the entry reaches.
    executable: HashSet<BlockId>,
    /// The blocks an exception enters.
    handlers: HashSet<BlockId>,
    labels: HashMap<i64, BlockId>,
    /// Each value's object, through copies and home-store views.
    object_of: HashMap<ValueId, ValueId>,
    nones: HashSet<ValueId>,
    param_site: HashMap<ValueId, (BlockId, usize)>,
    /// Each block parameter's incoming edges: (pred, edge index, object).
    inputs: HashMap<ValueId, Vec<(BlockId, usize, ValueId)>>,
    /// The parameters outside a handler that an edge passes each object.
    passed_to: HashMap<ValueId, Vec<ValueId>>,
    /// The operations and terminators (index `ops.len()`) that name each
    /// object, once each, in body order.
    sites_of: HashMap<ValueId, Vec<(BlockId, usize)>>,
    /// The first block of each block's line: a chain of jumps into blocks
    /// with one incoming edge. Apart from an exit that raises, control that
    /// enters a line runs all of it, once and in order.
    line: HashMap<BlockId, BlockId>,
}

impl BodyFacts {
    fn of(func: &TirFunction) -> Self {
        let object_of = super::value_identity::build_forwarding_map(
            func,
            super::value_identity::forwarded_python_value_source,
        );
        let object = |value: ValueId| super::value_identity::resolve_copy(&object_of, value);
        let mut nones = HashSet::default();
        let mut param_site: HashMap<ValueId, (BlockId, usize)> = HashMap::default();
        let mut inputs: HashMap<ValueId, Vec<(BlockId, usize, ValueId)>> = HashMap::default();
        let mut sites_of: HashMap<ValueId, Vec<(BlockId, usize)>> = HashMap::default();
        let mut incoming: HashMap<BlockId, usize> = HashMap::default();
        let handlers: HashSet<BlockId> = crate::tir::type_refine::handler_entry_blocks(func)
            .into_iter()
            .collect();
        for (bid, block) in func.block_entries() {
            for (index, arg) in block.args.iter().enumerate() {
                param_site.insert(arg.id, (bid, index));
            }
            let mut name = |value: ValueId, index: usize| {
                let sites = sites_of.entry(object(value)).or_default();
                if sites.last() != Some(&(bid, index)) {
                    sites.push((bid, index));
                }
            };
            for (index, op) in block.ops.iter().enumerate() {
                if op.opcode == OpCode::ConstNone {
                    nones.extend(op.results.iter().copied());
                }
                op.operands.iter().for_each(|&value| name(value, index));
            }
            let end = block.ops.len();
            block
                .terminator
                .for_each_direct_value(|value| name(value, end));
            let mut edge = 0;
            block.terminator.for_each_edge(|target, args| {
                args.iter().for_each(|&arg| name(arg, end));
                *incoming.entry(target).or_default() += 1;
                if let Some(params) = func.get_block(target).map(|t| &t.args) {
                    for (param, &arg) in params.iter().zip(args) {
                        inputs
                            .entry(param.id)
                            .or_default()
                            .push((bid, edge, object(arg)));
                    }
                }
                edge += 1;
            });
        }
        let mut passed_to: HashMap<ValueId, Vec<ValueId>> = HashMap::default();
        for (&param, edges) in &inputs {
            if !handlers.contains(&param_site[&param].0) {
                for &(_, _, input) in edges {
                    passed_to.entry(input).or_default().push(param);
                }
            }
        }
        let next = |bid: BlockId| match func.block(bid).terminator {
            Terminator::Branch { target, .. }
                if incoming[&target] == 1
                    && target != func.entry_block
                    && !handlers.contains(&target) =>
            {
                Some(target)
            }
            _ => None,
        };
        let inner: HashSet<BlockId> = func.block_ids().filter_map(next).collect();
        let mut line = HashMap::default();
        // A closed ring of jumps has no first block and no entry: it is
        // unreachable, and its blocks stay out of the map.
        for first in func.block_ids().filter(|bid| !inner.contains(bid)) {
            let mut at = Some(first);
            while let Some(bid) = at {
                line.insert(bid, first);
                at = next(bid);
            }
        }
        Self {
            has_handlers: func.has_exception_handlers(),
            executable: crate::tir::dominators::executable_reverse_postorder(func)
                .into_iter()
                .collect(),
            labels: crate::tir::dominators::exception_label_to_block(func),
            handlers,
            nones,
            param_site,
            inputs,
            passed_to,
            sites_of,
            line,
            object_of,
        }
    }
}

/// Allocations of a candidate's shape that lack the quiet-release proof.
fn unproven_sites(func: &TirFunction) -> impl Iterator<Item = (BlockId, usize)> + '_ {
    func.block_entries().flat_map(|(bid, block)| {
        block.ops.iter().enumerate().filter_map(move |(index, op)| {
            let shaped = super::typed_slot_access::boxed_allocation_layout(op).is_some()
                || op.fresh_container().is_some();
            (shaped && !op.has_proof(ProofKind::ReleaseUnobservable)).then_some((bid, index))
        })
    })
}

/// Every candidate allocation (a quiet planned instance or fresh container)
/// that a path reaches, with the object it makes.
fn candidate_sites(
    func: &TirFunction,
    executable: &HashSet<BlockId>,
) -> Vec<((BlockId, usize), ValueId)> {
    // Planning restarts after the first accepted allocation. Pick that
    // site in identity order regardless of physical storage or cache restore.
    let mut sites: Vec<_> = func
        .block_entries()
        .filter(|(bid, _)| executable.contains(bid))
        .flat_map(|(bid, block)| {
            block
                .ops
                .iter()
                .enumerate()
                .filter(|(_, op)| {
                    op.has_proof(ProofKind::ReleaseUnobservable)
                        && (super::typed_slot_access::boxed_allocation_layout(op).is_some()
                            || op.fresh_container().is_some())
                })
                .filter_map(move |(index, op)| {
                    op.results.first().map(|&object| ((bid, index), object))
                })
        })
        .collect();
    sites.sort_unstable_by_key(|&(site, _)| site);
    sites
}

fn plan(
    func: &TirFunction,
    facts: &BodyFacts,
    site: (BlockId, usize),
) -> Result<Plan, EscapeRefusal> {
    let allocation_op = &func.block(site.0).ops[site.1];
    let layout = super::typed_slot_access::boxed_allocation_layout(allocation_op);
    let (root, kind) = match (layout, allocation_op.fresh_container()) {
        (Some(layout), _) => {
            let [class] = allocation_op.operands[..] else {
                return Err(EscapeRefusal::AllocationShape);
            };
            let kind = Kind::Instance {
                class,
                template: allocation_op.clone(),
            };
            (layout.result, kind)
        }
        (None, Some(_)) => (
            allocation_op.results[0],
            Kind::Constructor {
                template: allocation_op.clone(),
            },
        ),
        (None, None) => return Err(EscapeRefusal::NoFixedLayout),
    };
    // A materialization may sit in another exception region than the
    // allocation; region facts per point are the next slice.
    if facts.has_handlers {
        return Err(EscapeRefusal::Handlers);
    }
    let BodyFacts {
        labels,
        object_of,
        nones,
        param_site,
        inputs,
        ..
    } = facts;
    let object = |value: ValueId| super::value_identity::resolve_copy(object_of, value);

    // Web parameters: every edge passes the web or `None` (optimistic).
    let mut web: HashSet<ValueId> = facts
        .passed_to
        .get(&root)
        .into_iter()
        .flatten()
        .copied()
        .collect();
    loop {
        let refuted: Vec<ValueId> = web
            .iter()
            .copied()
            .filter(|param| {
                !inputs[param].iter().all(|&(_, _, input)| {
                    input == root || nones.contains(&input) || web.contains(&input)
                })
            })
            .collect();
        if refuted.is_empty() {
            break;
        }
        for param in refuted {
            web.remove(&param);
        }
    }
    web.insert(root);
    let in_web = |value: ValueId| web.contains(&object(value));
    // Web parameters some edge passes `None`, directly or through another
    // such parameter: each carries a presence flag (module docs).
    let mut maybe_none: BTreeSet<ValueId> = BTreeSet::new();
    loop {
        let before = maybe_none.len();
        for &param in web.iter().filter(|&&param| param != root) {
            if inputs[&param]
                .iter()
                .any(|&(_, _, input)| nones.contains(&input) || maybe_none.contains(&input))
            {
                maybe_none.insert(param);
            }
        }
        if maybe_none.len() == before {
            break;
        }
    }

    // A constructor whose operands name the web would nest the object in
    // itself.
    if let Kind::Constructor { template } = &kind
        && template.operands.iter().any(|&value| in_web(value))
    {
        return Err(EscapeRefusal::OperandNamesWeb);
    }

    // Classify every use of the web.
    let mut uses: BTreeMap<(BlockId, usize), Use> = BTreeMap::new();
    let mut escape_root: BTreeMap<(BlockId, usize), ValueId> = BTreeMap::new();
    let mut offsets: BTreeSet<i64> = BTreeSet::new();
    // The one object root an escape reads.
    let escape_of =
        |values: &mut dyn Iterator<Item = ValueId>| -> Result<Option<ValueId>, EscapeRefusal> {
            let mut root = None;
            for value in values.filter(|&value| in_web(value)) {
                let object = object(value);
                if root.is_some_and(|root| root != object) {
                    return Err(EscapeRefusal::EscapeReadsTwoObjects);
                }
                root = Some(object);
            }
            Ok(root)
        };
    uses.insert(site, Use::Allocation);
    let sites: BTreeSet<(BlockId, usize)> = web
        .iter()
        .filter_map(|object| facts.sites_of.get(object))
        .flatten()
        .copied()
        .collect();
    for (bid, index) in sites {
        if !facts.executable.contains(&bid) {
            return Err(EscapeRefusal::NamedOffEveryPath);
        }
        let block = func.block(bid);
        if let Some(op) = block.ops.get(index) {
            if let Some((target, offset)) = op.plain_typed_slot_store() {
                if !in_web(target) {
                    // The object is stored into another object: an escape.
                    let root = escape_of(&mut op.operands.iter().copied())?
                        .expect("the stored value is in the web");
                    uses.insert((bid, index), Use::Escape);
                    escape_root.insert((bid, index), root);
                    continue;
                }
                if !in_web(op.operands[1])
                    && op.has_proof(ProofKind::Nothrow)
                    && layout.is_some_and(|layout| layout.admits_field_offset(offset))
                {
                    offsets.insert(offset);
                    uses.insert((bid, index), Use::Store);
                    continue;
                }
                return Err(EscapeRefusal::StoreNotFresh);
            }
            if let Some((target, offset)) = op.plain_typed_slot_load() {
                if !layout.is_some_and(|layout| layout.admits_field_offset(offset))
                    || !in_web(target)
                {
                    return Err(EscapeRefusal::LoadOutsideLayout);
                }
                uses.insert((bid, index), Use::Load);
                continue;
            }
            if op.opcode == OpCode::Copy && op.origin == Some(OpKind::FrameHomeStore) {
                if !op.results.is_empty() || op.operands.len() != 1 {
                    return Err(EscapeRefusal::EagerHomeStore);
                }
                uses.insert((bid, index), Use::Materialize);
                continue;
            }
            // A copy, or an owned alias (`binding_alias`, an inlined
            // callee's parameter binding): another name of the object. A
            // virtual object owns no reference, so the alias's +1 has
            // nothing to take.
            // A lifetime boundary (`del x`, an inlined callee's scope exit)
            // releases the binding early. Every object of the web is quiet
            // (fact 1), so its release time is unobservable, and drop
            // insertion releases each materialization at the end of its SSA
            // lifetime: the boundary goes like a copy.
            if op.copy_value_source().is_some()
                || super::value_identity::forwarded_python_value_source(op).is_some()
                || op.is_custody_end()
            {
                uses.insert((bid, index), Use::Copy);
                continue;
            }
            let root =
                escape_of(&mut op.operands.iter().copied())?.expect("the operation reads the web");
            uses.insert((bid, index), Use::Escape);
            escape_root.insert((bid, index), root);
            continue;
        }
        // A terminator that returns the object, tests it, or passes it to a
        // parameter outside the web escapes it at the block's end.
        let mut read = Vec::new();
        block
            .terminator
            .for_each_direct_value(|value| read.push(value));
        block.terminator.for_each_edge(|target, args| {
            let params = &func.block(target).args;
            for (param, &arg) in params.iter().zip(args) {
                if !web.contains(&param.id) {
                    read.push(arg);
                }
            }
        });
        if let Some(root) = escape_of(&mut read.into_iter())? {
            let at = (bid, block.ops.len());
            uses.insert(at, Use::Escape);
            escape_root.insert(at, root);
        }
    }

    // An allocation whose every materialization sits on its own line, with no
    // field read and no parameter, is built once on every path that does not
    // raise, wherever the pass puts it: nothing moves (and this pass's own
    // materializations stay put).
    let materializes = |use_: &Use| matches!(use_, Use::Materialize | Use::Escape);
    let line = facts.line.get(&site.0);
    if web.len() == 1
        && line.is_some()
        && uses
            .iter()
            .all(|(&(bid, _), use_)| !materializes(use_) || facts.line.get(&bid) == line)
        && !uses.values().any(|use_| *use_ == Use::Load)
        && uses.values().any(materializes)
    {
        return Err(EscapeRefusal::NothingToDefer);
    }

    // Field values along the CFG: a must analysis over the web's roots.
    let order = crate::tir::dominators::executable_reverse_postorder(func);
    let preds = crate::tir::dominators::build_pred_map(func);
    // The fields at the allocation: an instance's words are missing; a
    // constructor's are its operands.
    let initial: Fields = match &kind {
        Kind::Instance { .. } => offsets
            .iter()
            .map(|&offset| (offset, Field::Missing))
            .collect(),
        Kind::Constructor { template } => {
            offsets.extend(0..template.operands.len() as i64);
            template
                .operands
                .iter()
                .enumerate()
                .map(|(index, &value)| (index as i64, Field::Value(value)))
                .collect()
        }
    };
    // The object each edge passes into a web parameter, or `None`.
    let mut edge_roots: BTreeMap<(BlockId, usize, ValueId), Option<ValueId>> = BTreeMap::new();
    for &param in web.iter().filter(|&&param| param != root) {
        for &(pred, edge, input) in &inputs[&param] {
            let passed = (!nones.contains(&input)).then_some(input);
            edge_roots.insert((pred, edge, param), passed);
        }
    }
    let mut arcs: HashMap<BlockId, Vec<(BlockId, usize)>> = HashMap::default();
    for &bid in &order {
        let mut edge = 0;
        func.block(bid).terminator.for_each_edge(|target, _| {
            arcs.entry(target).or_default().push((bid, edge));
            edge += 1;
        });
    }
    type State = HashMap<ValueId, Fields>;
    let mut exits: HashMap<BlockId, State> = HashMap::default();
    // By the operation that may leave for the handler.
    let mut handler_states: HashMap<BlockId, BTreeMap<(BlockId, usize), State>> =
        HashMap::default();
    let mut fields_at: BTreeMap<(BlockId, usize), Fields> = BTreeMap::new();
    // The fields some sweep gave a parameter: they keep it, so a field's
    // state only goes up (a value, a parameter, unknown) and the sweeps end.
    let mut widened: HashSet<(BlockId, ValueId, i64)> = HashSet::default();
    // Sweeps run until no exit changes, so a loop's header sees what its
    // latches store; one more records every site.
    let mut settled = false;
    loop {
        let mut changed = false;
        for &bid in &order {
            let block = func.block(bid);
            let mut state = State::default();
            let mut sources: Vec<&State> = arcs
                .get(&bid)
                .into_iter()
                .flatten()
                .filter_map(|(pred, _)| exits.get(pred))
                .collect();
            if let Some(handled) = handler_states.get(&bid) {
                sources.extend(handled.values());
            }
            let takes_params = bid != func.entry_block && !facts.handlers.contains(&bid);
            // An object is known where every executed path into the block
            // knows it; each field is what those paths agree on.
            if let [first, others @ ..] = &sources[..] {
                for &name in first.keys() {
                    if others.iter().all(|source| source.contains_key(&name)) {
                        let inputs = sources.iter().map(|source| &source[&name]).collect();
                        let merge = Merge {
                            block: bid,
                            name,
                            takes_params,
                            always: false,
                        };
                        state.insert(name, merge.fields(&offsets, inputs, &mut widened));
                    }
                }
            }
            // A web parameter takes one parameter per field.
            for param in block.args.iter().map(|arg| arg.id) {
                if !web.contains(&param) || param == root {
                    continue;
                }
                let inputs = arcs
                    .get(&bid)
                    .into_iter()
                    .flatten()
                    .filter_map(|&(pred, edge)| {
                        exits.get(&pred)?.get(&edge_roots[&(pred, edge, param)]?)
                    })
                    .collect();
                let merge = Merge {
                    block: bid,
                    name: param,
                    takes_params,
                    always: true,
                };
                state.insert(param, merge.fields(&offsets, inputs, &mut widened));
            }
            for (index, op) in block.ops.iter().enumerate() {
                if let Some(handler) = crate::tir::dominators::exception_transfer_target(op, labels)
                {
                    let states = handler_states.entry(handler).or_default();
                    let before = states.insert((bid, index), state.clone());
                    changed |= before.as_ref() != Some(&state);
                }
                match uses.get(&(bid, index)) {
                    Some(Use::Allocation) => {
                        state.insert(root, initial.clone());
                    }
                    Some(Use::Store) => {
                        let (target, offset) = op.plain_typed_slot_store().expect("store");
                        match state.get_mut(&object(target)) {
                            Some(fields) => {
                                fields.insert(offset, Field::Value(op.operands[1]));
                            }
                            None if settled => return Err(EscapeRefusal::StoreObjectUnknown),
                            None => {}
                        }
                    }
                    Some(Use::Escape) if settled => {
                        let fields = state.get(&escape_root[&(bid, index)]).cloned();
                        let fields = fields.ok_or(EscapeRefusal::EscapeObjectUnknown)?;
                        fields_at.insert((bid, index), fields);
                    }
                    Some(Use::Load | Use::Materialize) if settled => {
                        let fields = state.get(&object(op.operands[0])).cloned();
                        let fields = fields.ok_or(EscapeRefusal::ReaderObjectUnknown)?;
                        if let Some((_, offset)) = op.plain_typed_slot_load() {
                            match fields.get(&offset) {
                                Some(Field::Value(_) | Field::Merged(..)) => {}
                                Some(Field::Unknown) => {
                                    return Err(EscapeRefusal::PathsDisagree { field: offset });
                                }
                                Some(Field::Missing) | None => {
                                    return Err(EscapeRefusal::LoadWordUnheld);
                                }
                            }
                        }
                        fields_at.insert((bid, index), fields);
                    }
                    Some(Use::Escape | Use::Load | Use::Materialize | Use::Copy) | None => {}
                }
            }
            let end = (bid, block.ops.len());
            if settled && let Some(root) = escape_root.get(&end) {
                let fields = state.get(root).cloned();
                fields_at.insert(end, fields.ok_or(EscapeRefusal::EscapeObjectUnknown)?);
            }
            if exits.get(&bid) != Some(&state) {
                changed = true;
                exits.insert(bid, state);
            }
        }
        if settled {
            break;
        }
        settled = !changed;
    }
    // The parameters the settled state reads, and what each edge passes them.
    let mut merged: BTreeMap<BlockId, BTreeMap<ValueId, Vec<i64>>> = BTreeMap::new();
    for field in exits
        .values()
        .chain(handler_states.values().flat_map(BTreeMap::values))
        .flat_map(HashMap::values)
        .chain(fields_at.values())
        .flatten()
    {
        if let (&offset, &Field::Merged(block, name)) = field {
            let taken = merged.entry(block).or_default().entry(name).or_default();
            if let Err(at) = taken.binary_search(&offset) {
                taken.insert(at, offset);
            }
        }
    }
    let mut edge_fields: BTreeMap<(BlockId, usize, ValueId), Option<Fields>> = BTreeMap::new();
    for (&target, names) in &merged {
        for &(pred, edge) in &arcs[&target] {
            for &name in names.keys() {
                let passed = match edge_roots.get(&(pred, edge, name)) {
                    Some(input) => *input,
                    None => Some(name),
                };
                let passed = match passed {
                    Some(input) => Some(
                        exits[&pred]
                            .get(&input)
                            .cloned()
                            .ok_or(EscapeRefusal::EdgeFieldsUnknown)?,
                    ),
                    None => None,
                };
                edge_fields.insert((pred, edge, name), passed);
            }
        }
    }
    // An instance's class must be available at every materialization (a
    // constructor's operands are its fields, whose values the dataflow
    // above proved available there).
    if let Kind::Instance { class, .. } = &kind {
        let class = *class;
        let doms = crate::tir::dominators::compute_dominator_tree(func, &preds);
        let class_block = func
            .block_entries()
            .find_map(|(bid, block)| {
                (block.args.iter().any(|arg| arg.id == class)
                    || block.ops.iter().any(|op| op.results.contains(&class)))
                .then_some(bid)
            })
            .ok_or(EscapeRefusal::ClassUndefined)?;
        for &(bid, _) in uses
            .iter()
            .filter(|(_, use_)| materializes(use_))
            .map(|(site, _)| site)
        {
            if bid != class_block && !doms.dominates(class_block, bid) {
                return Err(EscapeRefusal::ClassDoesNotDominate);
            }
        }
    }
    let mut params: BTreeMap<BlockId, Vec<usize>> = BTreeMap::new();
    for &param in web.iter().filter(|&&param| param != root) {
        let (bid, index) = param_site[&param];
        params.entry(bid).or_default().push(index);
    }
    let publication = publications(
        func,
        labels,
        &uses,
        &escape_root,
        &object,
        root,
        &edge_roots,
    )?;
    // A materialization reads every field, unless the object is built there
    // already.
    for (site, before) in &publication.at {
        if !matches!(before, Publication::Real(_))
            && let Some((&field, _)) = fields_at[site]
                .iter()
                .find(|(_, field)| **field == Field::Unknown)
        {
            return Err(EscapeRefusal::PathsDisagree { field });
        }
    }
    // A guarded site splits its block (`apply`, step 5): the block's later
    // operations move to the join, so a block holds at most one split, and
    // the split sits outside the structured-loop metadata. After the site
    // its object is `Real`, so its later sites need no guard.
    let mut split_blocks: BTreeSet<BlockId> = BTreeSet::new();
    for (&(bid, index), &before) in &publication.at {
        let key = match uses[&(bid, index)] {
            Use::Escape => escape_root[&(bid, index)],
            _ => object(func.block(bid).ops[index].operands[0]),
        };
        if !needs_guard(before, maybe_none.contains(&key)) {
            continue;
        }
        if func
            .loop_roles
            .get(&bid)
            .is_some_and(|role| *role != crate::tir::blocks::LoopRole::None)
        {
            return Err(EscapeRefusal::GuardInLoopBoundary);
        }
        if !split_blocks.insert(bid) {
            return Err(EscapeRefusal::TwoGuardsInBlock);
        }
    }
    Ok(Plan {
        kind,
        span: allocation_op.source_span,
        params,
        merged,
        uses,
        fields_at,
        edge_fields,
        edge_roots,
        root,
        object_of: object_of.clone(),
        escape_root,
        maybe_none,
        publication,
    })
}

/// A block's view of one object, from the paths into it.
struct Merge {
    block: BlockId,
    name: ValueId,
    /// Whether the block can take a parameter for a field.
    takes_params: bool,
    /// Whether every field takes one: the name itself is a parameter, and an
    /// edge may pass `None` for it.
    always: bool,
}

impl Merge {
    fn fields(
        &self,
        offsets: &BTreeSet<i64>,
        inputs: Vec<&Fields>,
        widened: &mut HashSet<(BlockId, ValueId, i64)>,
    ) -> Fields {
        let mut field = |offset: i64| {
            let unstored = |field: &Field| matches!(field, Field::Missing | Field::Unknown);
            let mut values = inputs.iter().map(|fields| fields[&offset]);
            let first = values.next();
            let agree = values.all(|value| Some(value) == first);
            if agree && first.as_ref().is_some_and(unstored) {
                return first.expect("a field");
            }
            let key = (self.block, self.name, offset);
            if agree && !self.always && !widened.contains(&key) {
                return first.expect("a name every path knows has fields");
            }
            if !self.takes_params || inputs.iter().any(|fields| unstored(&fields[&offset])) {
                return Field::Unknown;
            }
            widened.insert(key);
            Field::Merged(self.block, self.name)
        };
        offsets
            .iter()
            .map(|&offset| (offset, field(offset)))
            .collect()
    }
}

/// Each object's publication along the CFG (module docs): the state before
/// each write and escape, and the merge blocks whose entry needs a parameter
/// for the object.
fn publications(
    func: &TirFunction,
    labels: &HashMap<i64, BlockId>,
    uses: &BTreeMap<(BlockId, usize), Use>,
    escape_root: &BTreeMap<(BlockId, usize), ValueId>,
    object: &dyn Fn(ValueId) -> ValueId,
    root: ValueId,
    edge_roots: &BTreeMap<(BlockId, usize, ValueId), Option<ValueId>>,
) -> Result<PublicationPlan, EscapeRefusal> {
    let mut entry: HashMap<BlockId, Names> = HashMap::default();
    let mut incoming: HashMap<BlockId, usize> = HashMap::default();
    let mut exception_targets: HashSet<BlockId> = HashSet::default();
    for block in func.blocks() {
        block
            .terminator
            .for_each_edge(|target, _| *incoming.entry(target).or_default() += 1);
        for op in &block.ops {
            if let Some(handler) = crate::tir::dominators::exception_transfer_target(op, labels) {
                *incoming.entry(handler).or_default() += 1;
                exception_targets.insert(handler);
            }
        }
    }
    // One walk of a block: the state before each site, and the states each
    // successor receives.
    type Walk = (Vec<((BlockId, usize), Publication)>, Vec<(BlockId, Names)>);
    // A frame proxy may write a home wherever Python code runs, a finalizer
    // that the home write itself releases included: no slot is known then.
    let written = match func.frame_locals_exposed() {
        true => Slot::Stale,
        false => Slot::Holds,
    };
    // The slots the web writes.
    let slots: BTreeSet<Option<usize>> = uses
        .iter()
        .filter(|(_, use_)| **use_ == Use::Materialize)
        .map(|(&(bid, index), _)| {
            super::frame_location_placement::home_slot(&func.block(bid).ops[index])
        })
        .collect();
    let walk = |bid: BlockId, mut state: Names| -> Result<Walk, EscapeRefusal> {
        let block = func.block(bid);
        let mut sites = Vec::new();
        let mut out = Vec::new();
        for (index, op) in block.ops.iter().enumerate() {
            if !uses.contains_key(&(bid, index)) && rewrites_slot(op, &slots) {
                let publications = state.publications.values_mut();
                publications.for_each(|p| *p = p.clobbered());
            }
            match uses.get(&(bid, index)) {
                Some(Use::Allocation) => {
                    state.allocate(root);
                }
                Some(use_ @ (Use::Store | Use::Load)) => {
                    let key = object(op.operands[0]);
                    if state.publications.get(&key) != Some(&Publication::Virtual) {
                        return Err(EscapeRefusal::AccessAfterMaterialization);
                    }
                    if state.outdated.contains(&key) {
                        return Err(EscapeRefusal::ChangedUnderAnotherName);
                    }
                    if *use_ == Use::Store {
                        state.change(key);
                    }
                }
                Some(Use::Materialize) => {
                    let key = object(op.operands[0]);
                    let before = state.read(key, EscapeRefusal::WriteObjectUnknown)?;
                    sites.push(((bid, index), before));
                    for (other, publication) in state.publications.iter_mut() {
                        if *other != key {
                            *publication = publication.clobbered();
                        }
                    }
                    state.publish(key, Publication::Real(written));
                }
                Some(Use::Escape) => {
                    let key = escape_root[&(bid, index)];
                    let before = state.read(key, EscapeRefusal::EscapeObjectUnknown)?;
                    sites.push(((bid, index), before));
                    state.publish(key, before.escaped());
                }
                Some(Use::Copy) | None => {}
            }
            // An operation reads its operands before it can leave for the
            // handler: an object it reads is built on that path too.
            if let Some(handler) = crate::tir::dominators::exception_transfer_target(op, labels) {
                out.push((handler, state.clone()));
            }
        }
        let end = (bid, block.ops.len());
        if let Some(&key) = escape_root.get(&end) {
            let before = state.read(key, EscapeRefusal::EscapeObjectUnknown)?;
            sites.push((end, before));
            state.publish(key, before.escaped());
        }
        let mut edge = 0;
        block.terminator.for_each_edge(|target, _| {
            let mut passed = state.clone();
            let mut objects = Vec::new();
            for arg in &func.block(target).args {
                if let Some(&input) = edge_roots.get(&(bid, edge, arg.id)) {
                    objects.push((arg.id, input));
                }
            }
            passed.bind(&state, &objects);
            out.push((target, passed));
            edge += 1;
        });
        Ok((sites, out))
    };
    entry.insert(func.entry_block, Names::default());
    let mut pending = vec![func.entry_block];
    let mut queued: HashSet<BlockId> = HashSet::default();
    while let Some(bid) = pending.pop() {
        queued.remove(&bid);
        let (_, out) = walk(bid, entry[&bid].clone())?;
        for (target, state) in out {
            let grew = match entry.get_mut(&target) {
                Some(known) => known.meet(&state),
                None => entry.insert(target, state).is_none(),
            };
            if grew && queued.insert(target) {
                pending.push(target);
            }
        }
    }
    let mut at = BTreeMap::new();
    let mut params = BTreeSet::new();
    for (&bid, state) in &entry {
        let (sites, _) = walk(bid, state.clone())?;
        at.extend(sites);
        for (&key, &publication) in &state.publications {
            if publication != Publication::Virtual && incoming.get(&bid).copied().unwrap_or(0) > 1 {
                if exception_targets.contains(&bid) {
                    return Err(EscapeRefusal::ExceptionEdgeMerge { handler: bid });
                }
                params.insert((bid, key));
            }
        }
    }
    // A dropped write relies on the slot holding the object: one slot for
    // the whole web.
    if slots.len() > 1
        && at.iter().any(|(&(bid, index), publication)| {
            uses.get(&(bid, index)) == Some(&Use::Materialize)
                && *publication != Publication::Virtual
        })
    {
        return Err(EscapeRefusal::ReuseWritesTwoSlots);
    }
    let entry = entry
        .into_iter()
        .map(|(bid, state)| (bid, state.publications))
        .collect();
    Ok(PublicationPlan { at, params, entry })
}

/// Whether a materialization or escape from `before` tests something at run
/// time: whether a merged object is materialized yet (`Mixed`), or whether a
/// parameter that may hold `None` holds the object (presence).
fn needs_guard(before: Publication, maybe_none: bool) -> bool {
    matches!(before, Publication::Mixed(_)) || (maybe_none && before == Publication::Virtual)
}

/// Whether `op`, not a write of the web, can change what one of the web's
/// slots holds.
fn rewrites_slot(op: &TirOp, slots: &BTreeSet<Option<usize>>) -> bool {
    if op.opcode != OpCode::Copy {
        return false;
    }
    match op.origin {
        Some(OpKind::FrameLocalsSet) => true,
        Some(
            OpKind::FrameHomeStore
            | OpKind::FrameHomeTake
            | OpKind::FrameHomeClear
            | OpKind::FrameHomeCell
            | OpKind::FrameHomePrivateCell,
        ) => {
            let slot = super::frame_location_placement::home_slot(op);
            slot.is_none() || slots.contains(&slot) || slots.contains(&None)
        }
        _ => false,
    }
}

/// The zero a `None` edge passes for a carried field no read sees.
fn zero_for(ty: &TirType, result: ValueId) -> TirOp {
    match ty {
        TirType::I64 => TirOp::const_int(0, result),
        TirType::F64 => TirOp::const_float(0.0, result),
        TirType::Bool => TirOp::const_bool(false, result),
        _ => TirOp::new(OpCode::ConstNone, vec![], vec![result]),
    }
}

/// An object root's state while the rewrite walks the body. Its value is
/// the object (or `None` where it is virtual or the binding held `None`)
/// when the web carries objects, else the materialized flag (`apply`).
#[derive(Clone, Copy, Debug)]
enum Held {
    Virtual,
    Real(ValueId),
    Mixed(ValueId),
}

/// One test of a guarded site (module docs): when `cond` differs from
/// `proceed_when`, the path runs `otherwise_ops` and joins, passing
/// `otherwise` when the join takes the object.
struct Guard {
    setup: Vec<TirOp>,
    cond: ValueId,
    proceed_when: bool,
    otherwise: Option<ValueId>,
    otherwise_ops: Vec<TirOp>,
}

/// A site that materializes only after its guards pass: the block splits at
/// `at` into the guard chain, the materialization and a join whose
/// parameter `joined` is the object (or what a failed guard passed).
struct Split {
    block: BlockId,
    at: usize,
    guards: Vec<Guard>,
    make: Vec<TirOp>,
    object: ValueId,
    /// The join's parameter when the web carries objects.
    joined: Option<ValueId>,
}

fn apply(func: &mut TirFunction, plan: Plan, stats: &mut PassStats) {
    // Sites index the original ops; a terminator site is the original
    // `ops.len()`, which the zeros appended below would shift.
    let original_len: HashMap<BlockId, usize> = func
        .block_entries()
        .map(|(bid, block)| (bid, block.ops.len()))
        .collect();
    let none = func.fresh_value();
    func.value_types.insert(none, TirType::DynBox);
    let none_op = TirOp::new(OpCode::ConstNone, vec![], vec![none]);
    let flag = |func: &mut TirFunction, value: bool| {
        let result = func.fresh_value();
        func.value_types.insert(result, TirType::Bool);
        let op = TirOp::const_bool(value, result);
        (result, op)
    };
    let (absent, absent_op) = flag(func, false);
    let (present, present_op) = flag(func, true);

    // 1. Each merged field becomes a block parameter, and a web parameter
    // some edge passes `None` a presence flag.
    let mut replacement: Replacement = HashMap::default();
    for (&block, names) in &plan.merged {
        for (&name, offsets) in names {
            for &offset in offsets {
                replacement.insert((block, name, offset), func.fresh_value());
            }
        }
    }
    let resolve = |fields: &Fields, replacement: &Replacement| {
        fields
            .iter()
            .map(|(&offset, &field)| {
                let field = match field {
                    Field::Merged(block, name) => Field::Value(replacement[&(block, name, offset)]),
                    Field::Value(_) | Field::Missing | Field::Unknown => field,
                };
                (offset, field)
            })
            .collect::<Fields>()
    };
    let passed_value = |passed: &Fields, offset: i64| match resolve(passed, &replacement)[&offset] {
        Field::Value(value) => value,
        field => unreachable!("an edge passes {field:?} for a merged field"),
    };
    // A merged field has the one type of the values its edges pass, else a
    // boxed one. Parameters that feed each other settle from their inputs.
    let mut inputs: Vec<(ValueId, ValueId)> = Vec::new();
    for (&(pred, edge, name), passed) in &plan.edge_fields {
        let mut at = 0;
        func.block(pred).terminator.for_each_edge(|target, _| {
            if let (true, Some(passed)) = (at == edge, passed) {
                for &offset in &plan.merged[&target][&name] {
                    let param = replacement[&(target, name, offset)];
                    inputs.push((param, passed_value(passed, offset)));
                }
            }
            at += 1;
        });
    }
    let params: HashSet<ValueId> = replacement.values().copied().collect();
    let mut types: HashMap<ValueId, TirType> = HashMap::default();
    loop {
        let mut changed = false;
        for &(param, input) in &inputs {
            let input = if params.contains(&input) {
                types.get(&input).cloned()
            } else {
                let ty = func.value_types.get(&input).cloned();
                Some(ty.unwrap_or(TirType::DynBox))
            };
            let Some(ty) = input else {
                continue;
            };
            match types.get_mut(&param) {
                None => {
                    types.insert(param, ty);
                    changed = true;
                }
                Some(known) if *known != ty && *known != TirType::DynBox => {
                    *known = TirType::DynBox;
                    changed = true;
                }
                Some(_) => {}
            }
        }
        if !changed {
            break;
        }
    }
    for &param in &params {
        let ty = types.remove(&param).unwrap_or(TirType::DynBox);
        func.value_types.insert(param, ty);
    }
    let presence_of: HashMap<ValueId, ValueId> = plan
        .maybe_none
        .iter()
        .map(|&param| {
            let value = func.fresh_value();
            func.value_types.insert(value, TirType::Bool);
            (param, value)
        })
        .collect();
    // The names a block takes parameters for, with the offsets of each: the
    // edges and the block's own list follow this one order.
    let taken: BTreeMap<BlockId, Vec<(ValueId, &[i64])>> = {
        let mut taken: BTreeMap<BlockId, Vec<(ValueId, &[i64])>> = BTreeMap::new();
        for (&block, names) in &plan.merged {
            let names = names.iter().map(|(&name, offsets)| (name, &offsets[..]));
            taken.entry(block).or_default().extend(names);
        }
        for (&block, indices) in &plan.params {
            let names = taken.entry(block).or_default();
            for &index in indices {
                let param = func.block(block).args[index].id;
                if names.iter().all(|&(name, _)| name != param) {
                    names.push((param, &[]));
                }
            }
        }
        taken
    };
    // Rewrite each edge into a web parameter: drop the object argument and
    // pass the field values (zeros on a `None` edge), then its presence.
    let block_ids = func.ordered_block_ids();
    for bid in &block_ids {
        let mut appended: Vec<TirOp> = Vec::new();
        let mut edits: Vec<(usize, Vec<usize>, Vec<ValueId>)> = Vec::new();
        let mut edge = 0;
        let terminator = func.block(*bid).terminator.clone();
        terminator.for_each_edge(|target, _| {
            if let Some(names) = taken.get(&target) {
                let mut extra = Vec::new();
                for &(name, offsets) in names {
                    // An edge that no path runs passes what a `None` edge does.
                    let passed = plan.edge_fields.get(&(*bid, edge, name));
                    let passed = passed.and_then(Option::as_ref);
                    for &offset in offsets {
                        extra.push(match passed {
                            Some(fields) => passed_value(fields, offset),
                            None => {
                                let zero = func.fresh_value();
                                let param = replacement[&(target, name, offset)];
                                let ty = func.value_types[&param].clone();
                                func.value_types.insert(zero, ty.clone());
                                appended.push(zero_for(&ty, zero));
                                zero
                            }
                        });
                    }
                    if plan.maybe_none.contains(&name) {
                        extra.push(match plan.edge_roots[&(*bid, edge, name)] {
                            None => absent,
                            Some(input) => presence_of.get(&input).copied().unwrap_or(present),
                        });
                    }
                }
                let indices = plan.params.get(&target).cloned().unwrap_or_default();
                edits.push((edge, indices, extra));
            }
            edge += 1;
        });
        if edits.is_empty() {
            continue;
        }
        let block = func.get_block_mut(*bid).expect("listed block");
        stats.ops_added += appended.len();
        block.ops.extend(appended);
        let mut edge = 0;
        block.terminator.for_each_edge_mut(|_, args| {
            if let Some((_, indices, extra)) = edits.iter().find(|(at, _, _)| *at == edge) {
                let mut kept: Vec<ValueId> = args
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| !indices.contains(index))
                    .map(|(_, &value)| value)
                    .collect();
                kept.extend(extra.iter().copied());
                *args = kept;
            }
            edge += 1;
        });
    }
    // Edges name the original web parameters after the block arguments
    // have expanded into separate field values.
    let mut web_parameters: HashMap<BlockId, Vec<ValueId>> = HashMap::default();
    for (&bid, names) in &taken {
        let indices = plan.params.get(&bid).map_or(&[][..], Vec::as_slice);
        let (block, value_types) = func
            .get_block_mut_with_value_types(bid)
            .expect("a block that takes a field");
        let removed: Vec<ValueId> = indices.iter().map(|&index| block.args[index].id).collect();
        let mut index = 0;
        block.args.retain(|_| {
            let keep = !indices.contains(&index);
            index += 1;
            keep
        });
        for &(name, offsets) in names {
            for &offset in offsets {
                let value = replacement[&(bid, name, offset)];
                let ty = value_types[&value].clone();
                block.args.push(TirValue { id: value, ty });
            }
            if let Some(&flag) = presence_of.get(&name) {
                block.args.push(TirValue {
                    id: flag,
                    ty: TirType::Bool,
                });
            }
        }
        web_parameters.insert(bid, removed);
    }

    // 2. Each merge that carries a materialization gets a parameter. A web
    // whose sites read the object (an escape, or a write the slot may not
    // hold) carries the object, or `None` where it is still virtual; any
    // other web carries a flag, set where the object is materialized (a
    // later write then only needs to know whether the slot holds it).
    let carries_objects = plan.uses.values().any(|use_| *use_ == Use::Escape)
        || plan.publication.at.iter().any(|(site, before)| {
            plan.uses[site] == Use::Materialize
                && matches!(
                    before,
                    Publication::Real(Slot::Stale | Slot::Mixed)
                        | Publication::Mixed(Slot::Stale | Slot::Mixed)
                )
        });
    let carried_type = if carries_objects {
        TirType::DynBox
    } else {
        TirType::Bool
    };
    // What an edge passes for a still-virtual object.
    let virtual_value = if carries_objects { none } else { absent };
    let mut carried: HashMap<(BlockId, ValueId), ValueId> = HashMap::default();
    for &(bid, key) in &plan.publication.params {
        let value = func.fresh_value();
        func.value_types.insert(value, carried_type.clone());
        func.get_block_mut(bid)
            .expect("publication block")
            .args
            .push(TirValue {
                id: value,
                ty: carried_type.clone(),
            });
        carried.insert((bid, key), value);
    }

    // 3. Rewrite the web's operations in reverse postorder, tracking each
    // object's state.
    let labels = crate::tir::dominators::exception_label_to_block(func);
    let order = crate::tir::dominators::executable_reverse_postorder(func);
    let mut single_pred: HashMap<BlockId, Option<(BlockId, usize)>> = HashMap::default();
    for (bid, block) in func.block_entries() {
        let mut edge = 0;
        block.terminator.for_each_edge(|target, _| {
            single_pred
                .entry(target)
                .and_modify(|pred| *pred = None)
                .or_insert(Some((bid, edge)));
            edge += 1;
        });
    }
    let held_values = plan.held_values();
    let held = |value: ValueId| {
        held_values.contains(&super::value_identity::resolve_copy(&plan.object_of, value))
    };
    let is_key = |value: ValueId, key: ValueId| {
        value == key || super::value_identity::resolve_copy(&plan.object_of, value) == key
    };
    type States = HashMap<ValueId, Held>;
    let mut exits: HashMap<BlockId, States> = HashMap::default();
    let mut handler_entry: HashMap<BlockId, States> = HashMap::default();
    let mut splits: Vec<Split> = Vec::new();
    for &bid in &order {
        let mut current: States = match (handler_entry.remove(&bid), single_pred.get(&bid)) {
            (Some(state), _) => state,
            (None, Some(Some((pred, edge)))) => {
                let source = exits.get(pred);
                let mut state = source.cloned().unwrap_or_default();
                // A web parameter's object arrives under its new name.
                for &param in web_parameters.get(&bid).into_iter().flatten() {
                    let held = plan.edge_roots[&(*pred, *edge, param)]
                        .and_then(|input| source?.get(&input).copied())
                        .unwrap_or(Held::Virtual);
                    state.insert(param, held);
                }
                state
            }
            _ => States::default(),
        };
        if let Some(state) = plan.publication.entry.get(&bid) {
            for (&key, &publication) in state {
                match (publication, carried.get(&(bid, key))) {
                    (Publication::Virtual, _) => {
                        current.insert(key, Held::Virtual);
                    }
                    (Publication::Real(_), Some(&param)) => {
                        current.insert(key, Held::Real(param));
                    }
                    (Publication::Mixed(_), Some(&param)) => {
                        current.insert(key, Held::Mixed(param));
                    }
                    // One predecessor: the state arrived with it.
                    (_, None) => {}
                }
            }
        }
        let end = original_len[&bid];
        let has_work = plan.uses.keys().any(|(block, _)| *block == bid)
            || func
                .block(bid)
                .ops
                .iter()
                .any(|op| op.is_custody_end() && op.operands.iter().any(|&value| held(value)));
        let old = if has_work {
            std::mem::take(&mut func.get_block_mut(bid).expect("block").ops)
        } else {
            func.block(bid).ops.clone()
        };
        let mut ops = Vec::with_capacity(old.len());
        for (index, mut op) in old.into_iter().enumerate() {
            if op.is_custody_end() && op.operands.iter().any(|&value| held(value)) {
                stats.ops_removed += 1;
                continue;
            }
            let handler = crate::tir::dominators::exception_transfer_target(&op, &labels);
            let site = (bid, index);
            let use_ = if index < end {
                plan.uses.get(&site)
            } else {
                None
            };
            match use_ {
                None => ops.push(op),
                Some(Use::Allocation) => {
                    current.insert(plan.root, Held::Virtual);
                    stats.ops_removed += 1;
                }
                Some(Use::Store | Use::Copy) => stats.ops_removed += 1,
                Some(Use::Load) => {
                    let (_, offset) = op.plain_typed_slot_load().expect("load");
                    let fields = resolve(&plan.fields_at[&site], &replacement);
                    let Some(Field::Value(value)) = fields.get(&offset) else {
                        unreachable!("planned loads read stored words");
                    };
                    ops.push(super::ownership_lattice_min::owned_alias(
                        *value,
                        op.results[0],
                        op.source_span,
                    ));
                    stats.values_changed += 1;
                }
                Some(Use::Materialize) => {
                    let key = object_root(&plan, &op);
                    let fields = resolve(&plan.fields_at[&site], &replacement);
                    let holds = matches!(
                        plan.publication.at[&site],
                        Publication::Real(Slot::Holds) | Publication::Mixed(Slot::Holds)
                    );
                    let write = |value: ValueId| {
                        let mut write = op.clone();
                        write.operands[0] = value;
                        write
                    };
                    let held = current.get(&key).copied().unwrap_or(Held::Virtual);
                    let joined = match held {
                        Held::Real(object) => {
                            if holds {
                                // The slot already holds the object.
                                stats.ops_removed += 1;
                            } else {
                                ops.push(write(object));
                            }
                            object
                        }
                        Held::Virtual | Held::Mixed(_) => {
                            let mut guards = Vec::new();
                            if let Some(&flag) = presence_of.get(&key) {
                                // A `None` binding writes `None`, as before.
                                guards.push(Guard {
                                    setup: Vec::new(),
                                    cond: flag,
                                    proceed_when: true,
                                    otherwise: carries_objects.then_some(none),
                                    otherwise_ops: vec![write(none)],
                                });
                            }
                            if let Held::Mixed(param) = held {
                                // A materialized object is written again
                                // only where the slot may not hold it.
                                let again = if holds {
                                    Vec::new()
                                } else {
                                    vec![write(param)]
                                };
                                guards.push(if carries_objects {
                                    is_none_guard(func, param, none, again)
                                } else {
                                    Guard {
                                        setup: Vec::new(),
                                        cond: param,
                                        proceed_when: false,
                                        otherwise: None,
                                        otherwise_ops: again,
                                    }
                                });
                            }
                            let mut make = Vec::new();
                            let object = materialize(func, &plan, &fields, &mut make, stats);
                            make.push(write(object));
                            if guards.is_empty() {
                                ops.extend(make);
                                if carries_objects { object } else { present }
                            } else {
                                let joined = carries_objects.then(|| joined_value(func));
                                splits.push(Split {
                                    block: bid,
                                    at: ops.len(),
                                    guards,
                                    make,
                                    object,
                                    joined,
                                });
                                joined.unwrap_or(present)
                            }
                        }
                    };
                    current.insert(key, Held::Real(joined));
                }
                Some(Use::Escape) => {
                    debug_assert!(carries_objects, "an escape makes the web carry objects");
                    let key = plan.escape_root[&site];
                    let object = escape(
                        func,
                        &plan,
                        &fields_for(&plan, site, &replacement, &resolve),
                        current.get(&key).copied().unwrap_or(Held::Virtual),
                        presence_of.get(&key).copied(),
                        none,
                        (bid, ops.len()),
                        &mut ops,
                        &mut splits,
                        stats,
                    );
                    for operand in &mut op.operands {
                        if is_key(*operand, key) {
                            *operand = object;
                        }
                    }
                    current.insert(key, Held::Real(object));
                    ops.push(op);
                }
            }
            // As in `publications`: the operation read its operands first.
            if let Some(handler) = handler {
                handler_entry.insert(handler, current.clone());
            }
        }
        if let Some(&key) = plan.escape_root.get(&(bid, end)) {
            let site = (bid, end);
            let object = escape(
                func,
                &plan,
                &fields_for(&plan, site, &replacement, &resolve),
                current.get(&key).copied().unwrap_or(Held::Virtual),
                presence_of.get(&key).copied(),
                none,
                (bid, ops.len()),
                &mut ops,
                &mut splits,
                stats,
            );
            func.get_block_mut(bid)
                .expect("block")
                .terminator
                .for_each_value_mut(|value| {
                    if is_key(*value, key) {
                        *value = object;
                    }
                });
            current.insert(key, Held::Real(object));
        }
        if has_work {
            func.get_block_mut(bid).expect("block").ops = ops;
        }
        exits.insert(bid, current);
    }

    // 4. Each edge into a publication parameter passes its object: the
    // object, or `None` where it is still virtual.
    let block_ids = func.ordered_block_ids();
    for pred in block_ids {
        let exit = exits.get(&pred).cloned().unwrap_or_default();
        let mut edge = 0;
        let mut extra: Vec<(usize, Vec<ValueId>)> = Vec::new();
        let terminator = func.block(pred).terminator.clone();
        terminator.for_each_edge(|target, _| {
            let mut args = Vec::new();
            for &(block, key) in &plan.publication.params {
                if block != target {
                    continue;
                }
                let source = match plan.edge_roots.get(&(pred, edge, key)) {
                    Some(input) => *input,
                    None => Some(key),
                };
                args.push(match source.and_then(|source| exit.get(&source).copied()) {
                    Some(Held::Real(value) | Held::Mixed(value)) => value,
                    Some(Held::Virtual) | None => virtual_value,
                });
            }
            if !args.is_empty() {
                extra.push((edge, args));
            }
            edge += 1;
        });
        if extra.is_empty() {
            continue;
        }
        let mut edge = 0;
        func.get_block_mut(pred)
            .expect("listed block")
            .terminator
            .for_each_edge_mut(|_, args| {
                if let Some((_, added)) = extra.iter().find(|(at, _)| *at == edge) {
                    args.extend(added.iter().copied());
                }
                edge += 1;
            });
    }

    // 5. Split each guarded site (module docs):
    //   <ops before the site>; <guard 0 setup>; cond_br %c0, ^g1, ^fail0
    //   ^g1: <guard 1 setup>; cond_br %c1, ^make, ^fail1
    //   ^failN: <otherwise ops>; br ^join(%otherwiseN)
    //   ^make: <materialize>; br ^join(%object)
    //   ^join(%joined): <the rest of the block>
    for split in splits.into_iter().rev() {
        let block = func.get_block_mut(split.block).expect("split block");
        let tail = block.ops.split_off(split.at);
        let terminator = std::mem::replace(&mut block.terminator, Terminator::Unreachable);
        let join = func.fresh_block();
        let make = func.fresh_block();
        let mut at = split.block;
        let count = split.guards.len();
        for (index, guard) in split.guards.into_iter().enumerate() {
            let next = if index + 1 == count {
                make
            } else {
                func.fresh_block()
            };
            let passed: Vec<ValueId> = guard.otherwise.into_iter().collect();
            let (fail_block, fail_args) = if guard.otherwise_ops.is_empty() {
                (join, passed)
            } else {
                let fail = func.fresh_block();
                func.insert_block(crate::tir::blocks::TirBlock {
                    id: fail,
                    args: vec![],
                    ops: guard.otherwise_ops,
                    terminator: Terminator::Branch {
                        target: join,
                        args: passed,
                    },
                });
                (fail, vec![])
            };
            let terminator = if guard.proceed_when {
                Terminator::CondBranch {
                    cond: guard.cond,
                    then_block: next,
                    then_args: vec![],
                    else_block: fail_block,
                    else_args: fail_args,
                }
            } else {
                Terminator::CondBranch {
                    cond: guard.cond,
                    then_block: fail_block,
                    then_args: fail_args,
                    else_block: next,
                    else_args: vec![],
                }
            };
            match func.get_block_mut(at) {
                Some(block) => {
                    block.ops.extend(guard.setup);
                    block.terminator = terminator;
                }
                None => {
                    func.insert_block(crate::tir::blocks::TirBlock {
                        id: at,
                        args: vec![],
                        ops: guard.setup,
                        terminator,
                    });
                }
            }
            at = next;
        }
        func.insert_block(crate::tir::blocks::TirBlock {
            id: make,
            args: vec![],
            ops: split.make,
            terminator: Terminator::Branch {
                target: join,
                args: split.joined.map(|_| split.object).into_iter().collect(),
            },
        });
        func.insert_block(crate::tir::blocks::TirBlock {
            id: join,
            args: split
                .joined
                .map(|joined| TirValue {
                    id: joined,
                    ty: TirType::DynBox,
                })
                .into_iter()
                .collect(),
            ops: tail,
            terminator,
        });
        stats.ops_added += 1;
    }
    prune_publication_params(
        func,
        carried
            .values()
            .chain(presence_of.values())
            .chain(&params)
            .copied()
            .collect(),
    );
    let entry = func.entry_block;
    let entry_ops = &mut func.get_block_mut(entry).expect("entry block").ops;
    entry_ops.insert(0, present_op);
    entry_ops.insert(0, absent_op);
    entry_ops.insert(0, none_op);
}

/// The fields a site's object holds, with web parameters renamed.
fn fields_for(
    plan: &Plan,
    site: (BlockId, usize),
    replacement: &Replacement,
    resolve: &dyn Fn(&Fields, &Replacement) -> Fields,
) -> Fields {
    resolve(&plan.fields_at[&site], replacement)
}

/// A fresh `DynBox` value for a split's join parameter.
fn joined_value(func: &mut TirFunction) -> ValueId {
    let value = func.fresh_value();
    func.value_types.insert(value, TirType::DynBox);
    value
}

/// A guard that passes when `param` is still `None` (the object is virtual
/// on this path); otherwise the path runs `otherwise_ops` and joins with the
/// materialized object.
fn is_none_guard(
    func: &mut TirFunction,
    param: ValueId,
    none: ValueId,
    otherwise_ops: Vec<TirOp>,
) -> Guard {
    let cond = func.fresh_value();
    func.value_types.insert(cond, TirType::Bool);
    Guard {
        setup: vec![TirOp::new(OpCode::Is, vec![param, none], vec![cond])],
        cond,
        proceed_when: true,
        otherwise: Some(param),
        otherwise_ops,
    }
}

/// Materialize the object an escape reads, at most once on the path; return
/// the value the escape reads instead of the virtual object.
#[allow(clippy::too_many_arguments, reason = "one site's rewrite state")]
fn escape(
    func: &mut TirFunction,
    plan: &Plan,
    fields: &Fields,
    held: Held,
    presence: Option<ValueId>,
    none: ValueId,
    (block, at): (BlockId, usize),
    ops: &mut Vec<TirOp>,
    splits: &mut Vec<Split>,
    stats: &mut PassStats,
) -> ValueId {
    let mut guards = Vec::new();
    match held {
        Held::Real(object) => return object,
        Held::Virtual => {}
        Held::Mixed(param) => {
            if let Some(flag) = presence {
                guards.push(Guard {
                    setup: Vec::new(),
                    cond: flag,
                    proceed_when: true,
                    otherwise: Some(none),
                    otherwise_ops: Vec::new(),
                });
            }
            guards.push(is_none_guard(func, param, none, Vec::new()));
        }
    }
    if let (Held::Virtual, Some(flag)) = (held, presence) {
        guards.push(Guard {
            setup: Vec::new(),
            cond: flag,
            proceed_when: true,
            otherwise: Some(none),
            otherwise_ops: Vec::new(),
        });
    }
    let mut make = Vec::new();
    let object = materialize(func, plan, fields, &mut make, stats);
    if guards.is_empty() {
        ops.extend(make);
        return object;
    }
    let joined = joined_value(func);
    splits.push(Split {
        block,
        at,
        guards,
        make,
        object,
        joined: Some(joined),
    });
    joined
}

/// Delete the publication parameters no write reads. A parameter is live
/// when an operation or a terminator's own operand reads it, or an edge
/// passes it to a block parameter that is not a dead publication parameter.
/// A dead parameter costs a register move on every edge into its block.
fn prune_publication_params(func: &mut TirFunction, candidates: HashSet<ValueId>) {
    // Edges between candidates: (passed value, receiving parameter).
    let mut feeds: Vec<(ValueId, ValueId)> = Vec::new();
    let mut live: HashSet<ValueId> = HashSet::default();
    for block in func.blocks() {
        for op in &block.ops {
            live.extend(op.operands.iter().copied());
        }
        block.terminator.for_each_direct_value(|value| {
            live.insert(value);
        });
        block.terminator.for_each_edge(|target, args| {
            for (arg, param) in args.iter().zip(&func.block(target).args) {
                if candidates.contains(&param.id) {
                    feeds.push((*arg, param.id));
                } else {
                    live.insert(*arg);
                }
            }
        });
    }
    loop {
        let before = live.len();
        for &(arg, param) in &feeds {
            if live.contains(&param) {
                live.insert(arg);
            }
        }
        if live.len() == before {
            break;
        }
    }
    let dead: HashSet<ValueId> = candidates
        .into_iter()
        .filter(|value| !live.contains(value))
        .collect();
    if dead.is_empty() {
        return;
    }
    let removed: HashMap<BlockId, Vec<bool>> = func
        .block_entries()
        .filter(|(_, block)| block.args.iter().any(|arg| dead.contains(&arg.id)))
        .map(|(bid, block)| {
            (
                bid,
                block
                    .args
                    .iter()
                    .map(|arg| dead.contains(&arg.id))
                    .collect(),
            )
        })
        .collect();
    for block in func.blocks_mut() {
        block.args.retain(|arg| !dead.contains(&arg.id));
        block.terminator.for_each_edge_mut(|target, args| {
            if let Some(mask) = removed.get(target) {
                let mut index = 0;
                args.retain(|_| {
                    let keep = !mask[index];
                    index += 1;
                    keep
                });
            }
        });
    }
    for value in dead {
        func.value_types.remove(&value);
    }
}

/// The object root a write names: the allocation or a web parameter.
fn object_root(plan: &Plan, write: &TirOp) -> ValueId {
    super::value_identity::resolve_copy(&plan.object_of, write.operands[0])
}

/// Emit the allocation and its fields, in layout order; returns the
/// object. The allocation is fixed-size: it raises nothing, so it needs no
/// check, on a normal path or with an exception pending.
fn materialize(
    func: &mut TirFunction,
    plan: &Plan,
    fields: &Fields,
    ops: &mut Vec<TirOp>,
    stats: &mut PassStats,
) -> ValueId {
    let object = func.fresh_value();
    match &plan.kind {
        Kind::Instance { class, template } => {
            func.value_types.insert(object, TirType::DynBox);
            let mut allocation = TirOp::new(OpCode::ObjectAllocPlanned, vec![*class], vec![object]);
            allocation.payload = template.payload.clone();
            allocation.inherit_source_from(template);
            allocation.set_simple_ir_var(template.simple_ir_var());
            allocation.set_simple_ir_out(template.simple_ir_out());
            allocation.set_simple_ir_result_names(template.simple_ir_result_names().to_vec());
            allocation.set_definition_facts(template.definition_facts().clone());
            allocation.set_routing(template.routing().clone());
            allocation.set_flags(template.flags());
            allocation.copy_exact_result_proof_from(template);
            if let Some(custody) = template.argument_custody() {
                allocation.set_argument_custody(custody);
            }
            allocation.set_exception_frame_metadata(template.exception_frame_metadata());
            allocation.source_span = plan.span;
            ops.push(allocation);
            for (&offset, &field) in fields {
                let value = match field {
                    Field::Value(value) => value,
                    Field::Missing => continue,
                    field => unreachable!("a materialization reads {field:?}"),
                };
                let mut store = TirOp::new(OpCode::StoreAttr, vec![object, value], vec![])
                    .with_field_offset(offset);
                store.origin = Some(OpKind::Store);
                // A fresh instance's in-order first store over the missing word.
                store.mark_proof(ProofKind::Nothrow);
                store.mark_proof(ProofKind::CallbackFree);
                store.source_span = plan.span;
                ops.push(store);
            }
            stats.ops_added += 1 + fields.len();
        }
        Kind::Constructor { template } => {
            let ty = func
                .value_types
                .get(&plan.root)
                .cloned()
                .unwrap_or(TirType::DynBox);
            func.value_types.insert(object, ty);
            let mut construct = template.clone();
            construct.operands = fields
                .values()
                .map(|field| match field {
                    Field::Value(value) => *value,
                    field => unreachable!("a constructor's field is {field:?}"),
                })
                .collect();
            construct.results = vec![object];
            ops.push(construct);
            stats.ops_added += 1;
        }
    }
    object
}
