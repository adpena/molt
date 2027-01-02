//! The value-flow fixed point over live regions.
//!
//! Every constraint only adds: an object to a value, an edge, a live region.
//! So the order of work cannot change the result.

mod calls;
mod cells;
mod effects;
pub mod fingerprint;
mod import_calls;
mod imports;
mod keywords;
mod lookup;
mod regions;
mod report;
mod result;
mod returns;
mod spellings;
mod transfer;
mod unseen;
mod values;
mod watchers;
pub use super::extent::ResultKind;
use image::ImportCause;
pub use result::Bottom;
use result::{Flow, Given, Raise};
pub mod image;

use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::PythonString;
use molt_codegen_abi::{RuntimeCallable, RuntimeRoot};
use molt_python_identity::PythonIdentity;
use ruff_python_ast::ConversionFlag;

use super::extent::{self, Argument, CompareOrder, Extent, Op, Operator, Pass, Run, Site};
use super::room::{Exhausted, Refused, Table, admit, buckets, room, room_exact};
use super::sets::{self, Chunk, Sets};
use super::{ANY, IntMap, IntSet, Literal, NONE, Names, STAR};
use crate::catalog_generated::{
    CANONICAL_IMPORT_MODULES, DictLookup, FRAME_LOCALS, INTRINSIC_ACQUISITION_IDENTITIES,
    ImportArgumentRole, ImportBehavior, OPTIONAL_INTRINSIC_ACQUISITION_IDENTITIES, TargetProperty,
    canonical_import_identity, canonical_member_identities, import_callable,
    intrinsic_callable_identity, intrinsic_target_property, sym,
};
use crate::closed_world::incidences::{Incidences, OriginId};
use crate::closed_world::program::ProgramSource;
use crate::closed_world::scan::package_relative_name;
use crate::tree::{Node, NodeId};
use crate::value::{PyInt, Scalar};

/// The search's own id of a source that it gave. The solve hands it back as
/// the importer of a later request, and it reads nothing from it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SourceId(pub u32);

/// A source the loader selected for a module name.
pub struct Loaded {
    /// Runtime dependencies of this exact source revision, supplied by its provider.
    pub runtime_imports: &'static [&'static str],
    pub source: std::sync::Arc<ProgramSource>,
    pub is_package: bool,
    pub id: SourceId,
}

/// Who asks for a module. The search admits some sources only for some
/// uses, so a name alone is no request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Use {
    /// The build names it as a root.
    Root,
    /// Each program needs it: a support root that the solve loads itself,
    /// or a parent package of one. The search never takes it from outside
    /// the product's own sources.
    Support,
    /// Live code of this source imports it.
    Import(SourceId),
    /// The runtime or a native operation asks for it.
    Native,
    /// Unseen code can ask for it.
    Unseen,
}

/// What the module search has for a name.
pub enum Load {
    Source(Loaded),
    /// A package with no source of its own: a namespace package. It has no
    /// body. The solve asks for each member by its full name.
    Namespace,
    /// No source has this name: a native module, or no module.
    Absent,
    /// A source has this name and it does not parse. Its import raises and
    /// binds nothing.
    Invalid,
    /// A source has this name, and the search keeps it out for this use.
    /// The import raises and binds nothing. Another use can still admit it.
    Excluded,
    /// The loader could not establish a provider answer. A failed
    /// transaction cannot become a negative dependency or a guest error.
    Failed(Box<str>),
}

/// The build's module search. It locates and parses one name for one use.
/// The solve asks for nothing more: lowering runs beside it.
pub trait Sources {
    /// Requests in the same class must select the same source or refusal.
    /// A source ID identifies one immutable revision, including its provider's runtime imports, throughout this solve.
    fn access(&self, usage: Use) -> Access {
        Access::Specific(usage)
    }
    fn load(&mut self, name: &str, usage: Use) -> Load;
    /// A solve that has not ended tells its counts. Observation only.
    fn pulse(&mut self, _: &Pulse) {}
}

/// What a solve has counted at one moment.
#[derive(Clone, Copy, Debug)]
pub struct Pulse {
    /// The fixed point is reached. Only the check of the results is left.
    pub settled: bool,
    pub steps: usize,
    /// Set words offered to a join.
    pub words: u64,
    /// Objects given to a constraint.
    pub fed: u64,
    pub cycle_visits: usize,
    pub cycles: usize,
    pub values: usize,
    pub objects: usize,
    pub cells: usize,
    /// Objects that unseen code holds.
    pub held: usize,
    /// Copy, load, store and call edges.
    pub edges: [usize; 4],
    pub queued: usize,
    pub missed: usize,
    /// Rules that a merge made equal to another rule of the same value.
    pub twins: usize,
    /// Rules that did all of their work, and the objects not fed to them.
    pub finished: usize,
    pub unfed: u64,
    pub set_bytes: usize,
    pub edge_bytes: usize,
    pub watcher_bytes: usize,
}

/// The search can coalesce equivalent requests before any I/O.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Access {
    Independent,
    Specific(Use),
}

/// An answer to one request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Known {
    Module(u32),
    Absent,
    Invalid,
    Excluded,
}

impl Known {
    fn module(self) -> Option<u32> {
        match self {
            Known::Module(module) => Some(module),
            Known::Absent | Known::Invalid | Known::Excluded => None,
        }
    }
}

/// A pending dependency remains an import operand after activation. The
/// state belongs to the admitted identity, including aliases of a method.
#[derive(Clone, Copy)]
enum Loader {
    Unrooted,
    Pending(&'static [RuntimeRoot]),
    Active,
}

/// Publication and attribute lookup are different operations. A builtin
/// value is never a receiver inventory. Every attribute is positive evidence
/// for one selector, never evidence about a missing selector.
#[derive(Clone, Copy, Debug)]
pub struct NativeMember<'a> {
    pub name: &'a str,
    source: MemberSource<'a>,
}

#[derive(Clone, Copy, Debug)]
enum MemberSource<'a> {
    Published(Published),
    Attribute {
        owner: &'a str,
        read: NativeRead<&'a str>,
    },
}

impl<'a> NativeMember<'a> {
    pub const fn callable(name: &'a str) -> Self {
        Self {
            name,
            source: MemberSource::Published(Published::Callable),
        }
    }

    pub const fn value(name: &'a str) -> Self {
        Self {
            name,
            source: MemberSource::Published(Published::Value),
        }
    }

    pub const fn attribute(owner: &'a str, name: &'a str, read: NativeRead<&'a str>) -> Self {
        Self {
            name,
            source: MemberSource::Attribute { owner, read },
        }
    }
}

/// The defining type survives a lookup through a subclass. A method binds
/// until a call or escape. A descriptor can run at the read itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeRead<T> {
    Method(T),
    Descriptor(T),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Published {
    Callable,
    Value,
}

/// Reverse the work list in diagnostics to expose order-dependent transfers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WorkOrder {
    #[default]
    Oldest,
    Newest,
}

/// The runtime entries that finish an import for which the registry of the
/// program has no row. Each declares the modules that its body imports.
#[derive(Clone, Copy, Debug)]
pub struct ImportEntries {
    /// Searches for the module and raises for one that is absent.
    pub search: RuntimeCallable,
    /// The `__path__` of a namespace package calls this for its portions.
    pub namespace: RuntimeCallable,
}

/// Work scheduling can vary. The semantics of source and native effects cannot.
#[derive(Clone, Copy, Debug, Default)]
pub struct SolveOptions {
    pub order: WorkOrder,
    pub limit: Option<Duration>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Kind {
    Star,
    Any,
    /// `a`: the scalar. Column b holds its ScalarOrigin.
    Constant,
    /// A nonempty set of terminal strings. Column a is the producing
    /// field and b its private spelling row.
    Text,
    /// `a`: the module.
    Module,
    /// The mapping that names the cells of object `a`.
    Space,
    /// `a`: the function.
    Function,
    /// `a`: the class.
    Class,
    /// `a`: the class object.
    Instance,
    /// `a`: the native type's name.
    Container,
    /// `a`: the function object, `b`: its set of receivers.
    Bound,
    /// `a`: the native name, `b`: the receiver.
    Native,
    /// The function that finds a runtime entry by name.
    Finder,
    /// Cells named by a mapping. The registry and frame namespaces have
    /// no owner in `b`. Keyword defaults belong to function `b` in frame `a`.
    Names,
    /// `super()`. `a`: the value of the class cell, `b`: of the first
    /// parameter.
    Super,
}

#[derive(Clone, Copy)]
enum MemberUse {
    Read,
    Invoke(Run),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum MemberAccess {
    Read(u32),
    Store(u32),
    Delete,
}

/// All receivers of the same operation share its dispatches. Preserve the
/// original operand identities even when their value sets later coalesce.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct CallOperands {
    arguments: Run,
    dst: u32,
    from: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct CallSiteId(u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Invocation {
    callee: u32,
    site: CallSiteId,
}

/// A site owns its immutable operands for the life of the solve. Neither a
/// receiver merge nor a delayed default can change what the caller supplied.
#[derive(Default)]
struct CallSites(indexmap::IndexSet<CallOperands, std::hash::BuildHasherDefault<super::IntHasher>>);

impl CallSites {
    fn intern(&mut self, operands: CallOperands) -> CallSiteId {
        let request = 2 * self.0.capacity() * (size_of::<CallOperands>() + size_of::<usize>());
        admit(Table::CallSites, self.0.try_reserve(1), || request);
        let (index, _) = self.0.insert_full(operands);
        CallSiteId(u32::try_from(index).expect("call site ID overflow"))
    }

    fn operands(&self, site: CallSiteId) -> CallOperands {
        self.0[site.0 as usize]
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.0.len()
    }

    fn bytes(&self) -> usize {
        // Estimate the hash and position plus a control byte per site.
        // Actual bucket rounding is reflected in the allocator peak.
        self.0.capacity() * (size_of::<CallOperands>() + 2 * size_of::<usize>() + 1)
    }
}

/// Only initial dispatch can share a previously completed binding.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BindingPhase {
    Dispatch,
    Replacement,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum RelativeBinding {
    Statement { member: u32, leaf: bool },
    Call { fromlist: u32, leaf: bool },
}

/// A source scalar permits one text-producing transformation. Computed
/// spellings are still exact inputs to readers, including imports. Giving
/// them a distinct tag in column b keeps joins independent of arrival order.
#[repr(u32)]
#[derive(Clone, Copy)]
enum ScalarOrigin {
    Source = NONE,
    Terminal = 0,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum FormatUse {
    Body(u32),
    Projection,
}

/// The first parameter can also take a named operand. A pack starts
/// after the fixed parameters and records the possibility of no surplus.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Head {
    PositionalOnly,
    Named(u32),
    Pack(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Keywords {
    One(u32),
    /// All fields are read by the same call.
    Arguments(Run),
    /// Each destination is itself an independently readable pack field.
    Forwarded {
        call: u32,
        projection: u32,
    },
}

/// Both operations enumerate the selected object's exports. Only the
/// statement publishes those members into its caller's namespace.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum ExportUse {
    Bind,
    Prepare,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Constraint {
    Format {
        fragments: Option<spellings::Affixes>,
        conversion: ConversionFlag,
        dst: u32,
        usage: FormatUse,
    },
    Member {
        target: u32,
        access: MemberAccess,
        from: u32,
    },
    Attribute {
        name: u32,
        dst: u32,
        from: u32,
    },
    SetAttribute {
        name: u32,
        src: u32,
        from: u32,
    },
    DeleteAttribute {
        name: u32,
        from: u32,
    },
    Item {
        key: u32,
        dst: u32,
        from: u32,
    },
    SetItem {
        key: u32,
        src: u32,
        from: u32,
    },
    /// On a key: read (`src` is `NONE`) or write one cell of `space`.
    Key {
        space: u32,
        src: u32,
        dst: u32,
    },
    Contents {
        dst: u32,
    },
    /// Individual arguments supplied by a spread.
    Keyword {
        keys: Keywords,
        dst: u32,
    },
    First {
        skip: u32,
        rest: Run,
        dst: u32,
        head: Head,
    },
    /// Resume the remaining arguments if a preceding pack can be empty.
    Resume {
        rest: Run,
        dst: u32,
        head: Head,
    },
    Unpack {
        plan: extent::Unpack,
        from: u32,
    },
    Iterate {
        dst: u32,
        from: u32,
    },
    /// Positional expansion can also request a size hint.
    Spread {
        dst: u32,
    },
    Next {
        dst: u32,
        from: u32,
    },
    Slot {
        name: u32,
        arguments: Run,
        dst: u32,
        from: u32,
    },
    ImportSpread(import_calls::ImportCursor),
    ImportPack(import_calls::ImportCursor, import_calls::Pack),
    PackageContext {
        package: u32,
    },
    PackagePath {
        module: u32,
        package: u32,
    },
    PackageParent {
        dst: u32,
    },
    ImportArgument {
        dst: u32,
    },
    Initializer {
        arguments: Run,
        from: u32,
    },
    /// The first value of a previously missing default resumes this call.
    Rebind(Invocation),
    /// Positional defaults align to the right of the positional slots.
    Defaults {
        function: u32,
    },
    Call {
        site: CallSiteId,
    },
    Test {
        then: u32,
        other: u32,
        from: u32,
    },
    /// On the left operand.
    Left {
        operator: Operator,
        left: u32,
        right: u32,
        dst: u32,
        from: u32,
    },
    /// On the right operand of a binary operation with a left operand.
    Reflected {
        name: u32,
        arguments: Run,
        compare: bool,
        dst: u32,
        from: u32,
    },
    /// On one operand of a comparison.
    Truth {
        node: u32,
        side: u8,
    },
    Await {
        dst: u32,
        from: u32,
    },
    DeleteItem {
        key: u32,
        from: u32,
    },
    /// On a key of the names of `space`.
    DeleteKey {
        space: u32,
    },
    /// On a key: a slice of `object` holds the same things.
    Slice {
        sliced: u32,
        dst: u32,
    },
    /// On the first argument of `super()` in a method of `above`.
    Super {
        above: u32,
        name: u32,
        dst: u32,
        from: u32,
    },
    /// On the classes of `receiver`: each definition of `name` in them. With
    /// a `class`: on [`Derived::Accepted`] of it.
    SuperOf {
        above: u32,
        receiver: u32,
        class: u32,
        name: u32,
        dst: u32,
        from: u32,
    },
    /// On the bases of a class: what each one and its bases define after
    /// `above` in the order that `super()` searches.
    InheritAfter {
        above: u32,
        name: u32,
        dst: u32,
    },
    /// On the bases of a class: is one of them below `above`?
    Below {
        above: u32,
        dst: u32,
    },
    /// On what a class defines for `__class__` or `__getattribute__`: with
    /// one that is not native, its objects can say that they are of any class.
    Accept {
        dst: u32,
    },
    /// On one base expression of `class`: its place before `above`.
    Order {
        class: u32,
        above: u32,
    },
    InheritAll {
        name: u32,
        dst: u32,
    },
    /// On a mapping that becomes `object.__dict__`.
    Adopt {
        object: u32,
    },
    /// On each possible object supplied by the registry.
    Exports {
        full: u32,
        from: u32,
        usage: ExportUse,
    },
    /// A name from this particular object's export list. The read does not
    /// depend on the path that found the object, so all paths share it.
    Exported {
        source: u32,
        from: u32,
        usage: ExportUse,
    },
    /// A name that an export list gives to the package `full`. It can be a
    /// child of the requested path, whichever object the registry holds.
    ExportedChild {
        full: u32,
        from: u32,
        usage: ExportUse,
    },
    /// On a definition that a write or a delete (`src` is `NONE`) of an
    /// attribute of `receiver` finds in the types.
    Descriptor {
        receiver: u32,
        src: u32,
        from: u32,
    },
    /// On the names in a `fromlist`.
    FromList {
        full: u32,
        dst: u32,
        from: u32,
    },
    Level {
        globals: u32,
        name: u32,
        fromlist: u32,
        dst: u32,
        from: u32,
    },
    /// A value found through a type, read for `receiver`.
    Bind {
        receiver: u32,
        class: u32,
        dst: u32,
        from: u32,
    },
    /// On the bases of a class: continue a lookup of `name`.
    Inherit {
        name: u32,
        dst: u32,
    },
    /// On the metaclasses of `class`: look `name` up for it.
    Meta {
        receiver: u32,
        name: u32,
        dst: u32,
        from: u32,
    },
    /// On the bases of `class`: what a class statement asks of each.
    Base {
        class: u32,
        from: u32,
    },
    /// On the metaclasses of `class`: construct it.
    Construct {
        class: u32,
        from: u32,
    },
    /// On the definitions of `mro` that the metaclass `meta` gives `class`.
    Ordered {
        class: u32,
        meta: u32,
        from: u32,
    },
    /// On the namespace values of `class`.
    Named {
        class: u32,
        from: u32,
    },
    Find {
        finder: Acquisition,
        dst: u32,
    },
    /// On a module name that a call imports.
    ImportName {
        package: u32,
        fromlist: u32,
        level: u32,
        leaf: bool,
        dst: u32,
        from: u32,
    },
    Relative {
        level: u32,
        name: u32,
        binding: RelativeBinding,
        dst: u32,
        from: u32,
        /// The import statement, or `NONE` for a call.
        at: u32,
    },
    Hold,
    /// Closed import facts from a collection, alongside the open result.
    ExportSequence {
        dst: u32,
    },
    /// On an argument of an open method: `dst` can be a container of what it
    /// reaches.
    Reached {
        dst: u32,
    },
    /// On the globals that `eval` or `exec` gets.
    Evaluated {
        from: u32,
    },
}

/// One import statement: the names it gives and where it runs. A `lazy`
/// import keeps it until code reads the name.
#[derive(Clone, Copy)]
struct Lazy {
    from: u32,
    /// The statement.
    at: u32,
    name: u32,
    level: u32,
    member: u32,
    leaf: bool,
}

/// The values that one constraint derives, by what they stand for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Derived {
    /// Stores through exposed names, independent of call argument binding.
    FrameStores(u32),
    /// Caller-specific parameter or field result and its destination.
    Returned(u32, u32),
    /// Input of a pointwise field after any intervening frame stores.
    ReturnOperand(u32, u32),
    /// The objects that a function is bound to. It has one `self` for all.
    Receivers(u32),
    /// Replacement code can produce an arbitrary result, even for a
    /// call rejected by the original signature.
    CodeResult(u32),
    /// Values supplied by assignments to defaults, keyed by formal slot.
    Default(u32),
    /// What seen code stores to a name of an object that unseen code holds.
    Store(u32),
    /// The classes of an instance or a module.
    Classes(u32),
    /// Each definition of a name in a class and all its bases.
    Every(u32, u32),
    /// Each definition of a name that `super()` can find in the first class
    /// from a method of the second.
    After(u32, u32, u32),
    /// Is the first class the second or a subclass of it? Then it has a value.
    Below(u32, u32),
    /// Does `super()` in a method of the second class accept an object of the
    /// first? Then it has a value. The receiver, the name and the result do
    /// not change the answer, so they share it.
    Accepted(u32, u32),
    /// What `__await__` of an object gives.
    Waiter(u32),
    /// The namespace that a metaclass gets.
    Namespace(u32),
    /// What the types of an object define for a name, not bound.
    Raw(u32, u32),
    /// One private spelling row per field, separate from its public value.
    Spellings(u32),
    /// The conversion result of one replacement field, before formatting.
    Converted(u32),
    /// What iteration of a value gives.
    Element(u32),
    /// The names in `__all__` of each object that a requested path can be.
    ExportNames(u32),
    /// The entries that a key meets in one frame.
    Entries(u32, u32),
    /// The containers that a key can cut a part from.
    Sliced(u32, u32),
    /// The result of an implicit call to a bound method.
    Entry(u32),
    /// Positional or keyword values together with their protocol effects.
    Spread(u32),
    Keywords(u32),
    /// Values assigned to keys with no concrete spelling.
    UnknownEntry(u32),
    /// The values that can supply any non-explicit keyword of this call.
    KeywordRest(Run),
    ImportKeyword(Run, u32),
    /// A canonical interval of a pack's ordered field projections.
    KeywordRange(u32, u32),
    /// Ordered first parameter of one run, keyed by allowed keyword.
    FirstArgument(Run, u32),
    FirstPositional(Run),
    /// Positional values after expansion begins, before choosing a callee.
    PositionalTail(Run),
    /// Head values and the existence of an empty alternative for *args.
    PackHead(u32),
    EmptyPack(u32),
    /// What `__iter__` of an object gives.
    Iterator(u32),
    /// A hook of the first object bound to the second.
    Hook(u32, u32, u32),
    /// The arguments of the nested constructions of a class.
    Joined(u32),
    TupleItems(u32),
    ModuleName(u32),
    PackagePath(u32),
    Package(u32),
    ImportArgument(u32),
}

/// The operands of one comparison. The result needs only the sorts of the
/// two operands, and the pairs of constants.
struct Comparison {
    operator: Operator,
    dst: u32,
    /// By operand: one bit for each sort.
    sorts: [u8; 2],
    constants: [Vec<u32>; 2],
    /// The results that `dst` has: false, true, unknown.
    given: [bool; 3],
}

const UNSORTED: u8 = u8::MAX;
/// The objects of this sort differ, or there are too many sorts.
const OWN: u8 = 64;

const OPEN: u8 = 1;
const UNKNOWN: u8 = 2;
const SCALAR: u8 = 4;
const BUILTIN: u8 = 8;
const OTHER: u8 = 16;

/// Is a class before another in each search order that has both? A subclass
/// is. `Free` is final. `Open` and `Before` can change into each other: a base
/// with a new class is `Open` until that class has an answer. No reader tells
/// the two apart, so only the step to `Free` is an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Order {
    /// A base has no value yet, so the class does not exist yet.
    Open,
    Before,
    Free,
}

/// Stores to an ordinary dictionary need only their aggregate contents
/// until an expansion reads a particular keyword. Retain the original
/// watcher ids, then publish to the key cells for all subsequent stores.
enum FieldDemand {
    Deferred(u32),
    /// Readers waiting for newly materialized names, via the link column.
    Observed {
        readers: u32,
        added: u32,
        deferred: u32,
    },
}

struct Module {
    /// The source and the search's id of it. `None`: a namespace package.
    origin: Option<(std::sync::Arc<ProgramSource>, SourceId)>,
    /// The id of its first frame.
    frame: u32,
    name: u32,
    /// The name of its package, as the loader sets it. `NONE`: no package.
    package: u32,
    object: u32,
    value: u32,
    region: u32,
    argument: u32,
    constants: Vec<u32>,
    extent: Rc<Extent>,
}

impl Module {
    /// The tree of a module that has an operation, a function or a class.
    fn tree(&self) -> &crate::tree::Tree {
        let (source, _) = (self.origin.as_ref()).expect("only a source gives a module code");
        source.tree()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
enum Acquisition {
    Required,
    Optional,
}

impl Acquisition {
    fn of(identity: PythonIdentity) -> Option<Self> {
        if identity
            .mask()
            .intersects(OPTIONAL_INTRINSIC_ACQUISITION_IDENTITIES)
        {
            Some(Self::Optional)
        } else if identity.mask().intersects(INTRINSIC_ACQUISITION_IDENTITIES) {
            Some(Self::Required)
        } else {
            None
        }
    }
}

fn import_operand(id: PythonIdentity) -> bool {
    import_callable(id).is_some() || Acquisition::of(id).is_some()
}

struct Function {
    /// Last attribute watcher to read this namespace through a bound
    /// method with no native definition. A different reader replaces it.
    bound_reader: u32,
    /// The most recent completed binding with only receiver edges left.
    bound_call: Option<calls::BoundCall>,
    /// Source callable that can perform an import or select a runtime entry.
    import: Option<PythonIdentity>,
    module: u32,
    local: u32,
}

struct Class {
    module: u32,
    local: u32,
    bases: u32,
    metas: u32,
    /// What `__prepare__` of a metaclass gives.
    prepared: u32,
}

#[derive(Default, Clone, Debug)]
pub struct Report {
    pub modules: Vec<String>,
    /// Registry entries whose value includes a module with a different name.
    pub aliases: Vec<(String, String)>,
    /// Set words joined and objects given to a constraint.
    pub cost: u64,
    /// Registry entries that can be each module that unseen code holds.
    pub open_entries: Vec<String>,
    /// Unseen code holds the registry, so an entry without a row here is one
    /// of those too.
    pub open_registry: bool,
    /// `module:name:line`, for each body that can run.
    pub bodies: Vec<String>,
    /// `module:name:line`, for each class statement that can run.
    pub classes: Vec<String>,
    /// `module:line`, for each live test of a value without an object.
    pub empty: Vec<String>,
    /// Reached operations with a value for each operand, no value for the
    /// result, and no proof that they raise.
    pub bottom: Vec<Bottom>,
    /// Those that the proof covers.
    pub raising: usize,
    /// Modules whose source does not parse.
    pub invalid: Vec<String>,
    /// Modules that the search kept out for each use that asked.
    pub excluded: Vec<String>,
    pub unknown_imports: usize,
    /// Native operations without a rule here that live code calls.
    pub unmodelled: IntSet<u32>,
    /// All activations when the coverage oracle requested them.
    pub natives: Vec<String>,
    pub open_natives: Vec<String>,
    pub solve: Duration,
    pub load: Duration,
    /// The part of `solve` that checks the results after a fixed point.
    pub check: Duration,
    /// Estimated logical payload capacity for the principal tables, excluding allocator and hash index overhead.
    pub bytes: usize,
    pub values: usize,
    pub objects: usize,
    /// Values that a rule made for an object, a name or another value.
    pub derived: usize,
    pub cells: usize,
    pub held: Vec<(&'static str, usize)>,
    /// Objects by kind. A bound object also shows its receivers.
    pub kinds: std::collections::BTreeMap<String, usize>,
    /// Edges by the constraint family that made them.
    pub edges: Vec<(&'static str, usize)>,
    pub cycles: usize,
    pub words: u64,
    pub steps: usize,
    pub largest: Vec<(usize, String)>,
    /// The time limit ended the solve, so no row is a result.
    pub unfinished: bool,
    /// Values the cycle searches visited.
    pub cycle_visits: usize,
}

const EDGE_FAMILIES: [&str; 4] = ["copy", "load", "store", "call"];
const COPY: usize = 0;
const LOAD: usize = 1;
const STORE: usize = 2;
const CALL: usize = 3;

/// These labels describe uncertainty. They never select a callable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenOperation {
    Unmodelled,
    Operator,
    Call,
    Descriptor,
}

impl OpenOperation {
    fn label(self, words: &Words) -> u32 {
        match self {
            Self::Unmodelled => words.unmodelled,
            Self::Operator => words.operator,
            Self::Call => words.callee,
            Self::Descriptor => words.descriptor,
        }
    }
}

/// Concrete allocations enter the escape sink from Process onwards.
/// Incoming edges remain necessary until both abstract markers are present.
#[derive(Clone, Copy)]
enum Exposure {
    Local,
    Process(First),
    Complete(First),
}

#[derive(Clone, Copy)]
struct First {
    cause: ExposureCause<image::NameId>,
    dst: u32,
    charged: u64,
}

/// The transfer that first made the whole heap visible to unseen code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExposureCause<N> {
    Native(N),
    Open(OpenOperation),
}

/// A scheduling observation only. Never used to select effects or seal an image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessExposure<'a> {
    pub cause: ExposureCause<&'a str>,
    /// Module and line of the original destination, if source-backed.
    pub destination: Option<(&'a str, u32)>,
    /// Solver work charged up to the transition.
    pub charged: u64,
}

/// The names the operations of the language look up.
macro_rules! words {
    ($($field:ident = $text:expr,)+) => {
        struct Words { rest: u32, $($field: u32,)+ }
        impl Words {
            fn new(names: &mut Names) -> Self {
                Self { rest: Names::AGGREGATE, $($field: names.id($text),)+ }
            }
        }
    };
}

words! {
    object = "object", type_ = "type", function = "function", method = "method",
    module = "module", native = "builtin_function_or_method", dict = "dict",
    contains = "__contains__", index = "__index__", eq = "__eq__", hash = "__hash__", delete = "__delete__",
    delitem = "__delitem__", await_ = "__await__", keys = "keys", globals = "__globals__", eval_globals = "globals",
    frame_globals = "f_globals", bases = "__bases__", tuple = "tuple", slice = "slice",
    super_ = "super", unmodelled = "operation without a rule",
    new = "__new__", init = "__init__", call = "__call__", get = "__get__", set = "__set__",
    getattr = "__getattr__", getattribute = "__getattribute__", setattr = "__setattr__",
    getitem = "__getitem__", setitem = "__setitem__", class_getitem = "__class_getitem__",
    iter = "__iter__", next = "__next__", bool_ = "__bool__", len = "__len__", del = "__del__",
    prepare = "__prepare__", init_subclass = "__init_subclass__", set_name = "__set_name__",
    mro = "mro", mro_entries = "__mro_entries__", delattr = "__delattr__", value = "value", metaclass = "metaclass",
    format = molt_codegen_abi::NameId::DunderFormat.as_str(),
    length_hint = molt_codegen_abi::NameId::DunderLengthHint.as_str(),
    repr = molt_codegen_abi::NameId::DunderRepr.as_str(),
    str_ = molt_codegen_abi::NameId::DunderStr.as_str(),
    string = Scalar::Str(PythonString::new()).type_name(),
    dunder_name = "__name__", package = "__package__", aiter = "__aiter__", anext = "__anext__",
    result = "result of a constant", list = "list", set_ = "set", all = "__all__", operator = "operator on an open value",
    callee = "call of an open value", descriptor = "open descriptor", constant = "constant",
}

pub struct Solver<'a> {
    names: Names,
    words: Words,
    sources: &'a mut dyn Sources,
    options: SolveOptions,
    report: Report,
    sets: Sets,
    copied: Vec<Chunk>,

    // Values.
    parent: Vec<u32>,
    queued: Vec<Pending>,
    escapes: std::collections::VecDeque<u32>,
    edges: values::CopyEdges,
    watchers: Vec<u32>,
    links: watchers::Subscriptions,
    cycle_tried: IntSet<(u32, u32)>,
    cycle_search: values::CycleSearch,
    constraints: watchers::Watchers,
    queue: std::collections::VecDeque<u32>,

    // Objects.
    kind: Vec<Kind>,
    /// Objects given to a constraint.
    fed: u64,
    /// Input words since the last delivery poll, shared by nested readers.
    delivery_words: usize,
    /// Immutable input and binding behavior, indexed by the object set's word.
    operand_masks: Vec<transfer::OperandMask>,
    binding_rows: values::BindingRows,
    import_masks: Vec<transfer::ImportMask>,
    a: Vec<u32>,
    b: Vec<u32>,
    held: Vec<bool>,
    cells_held: Vec<bool>,
    object_cells: Vec<u32>,
    every: Vec<u32>,
    cell_rows: Vec<(u32, u32, u32)>,
    cells: IntMap<(u32, u32), u32>,
    lookups: IntMap<(u32, u32), u32>,
    // Only class-local hits can still need a subscription to bases.
    deferred_lookups: IntMap<u32, lookup::PendingNames>,
    indefinite: IntSet<(u32, u32)>,
    definite: IntSet<(u32, u32)>,
    bound_lookups: IntMap<(u32, u32), u32>,
    made: IntMap<(u8, u32, u32), u32>,
    singles: IntMap<u32, u32>,
    /// What one side of a merge did not see: its edges and constraints, and
    /// the members.
    missed: Vec<([Vec<u32>; 2], Vec<sets::Chunk>)>,
    replay: values::Replay,
    /// The values of `singles` for a class.
    single_classes: IntSet<u32>,
    /// Destinations of each source module in registration order.
    star_targets: cells::Registrations,
    /// Owning module for a live display. Its allocation site already
    /// records the shape and range of the initial operands.
    displays: IntMap<u32, u32>,
    fields: IntMap<u32, FieldDemand>,
    /// Mapping operands and observed names by destination pack.
    forwarding: keywords::Forwarding,
    call_sites: CallSites,
    /// (Operation, concrete callee) -> stable dispatch effect origin.
    called: watchers::Dispatches,
    effects: effects::Effects,
    derived: IntMap<Derived, u32>,
    /// Original lookup key for a value fed back through key comparison.
    /// Derivation identity stays fixed even when copy cycles merge values.
    entry_keys: IntMap<u32, u32>,
    runs: IntMap<Box<[Argument]>, Run>,
    lazies: IntMap<(u32, u32), Vec<Lazy>>,
    names_read: IntSet<(u32, u32)>,

    // Program.
    arguments: Vec<Argument>,
    import_calls: import_calls::Calls,
    /// One append-only dictionary. Its index is the scalar ID and its
    /// value is the first constant object, of either origin.
    literals: indexmap::IndexMap<Literal, u32>,
    spellings: IntMap<u32, spellings::Row>,
    /// Scalar IDs are dense. A literal's type is always known, its
    /// name is interned only when a consumer uses it as a key.
    scalar_types: Vec<u32>,
    scalar_names: Vec<u32>,
    /// Name ID to the singleton value of its terminal spelling.
    reflected: Vec<u32>,
    modules: Vec<Module>,
    /// Inventory for reports, reach and unique installation, never admission.
    by_name: IntMap<u32, Known>,
    import_entries: Option<ImportEntries>,
    /// The member of a package that is no submodule. If the package has no
    /// such attribute either, the run time searches for the submodule.
    probed: IntSet<u32>,
    requests: IntMap<(u32, Access), Known>,
    functions: Vec<Function>,
    classes: Vec<Class>,
    live: Vec<bool>,
    region_module: Vec<u32>,
    frame_module: Vec<u32>,
    /// Intern each demanded definition once, across all its inheritors.
    qualified: IntMap<(u32, u32), u32>,
    parts: IntMap<u32, (NativeRead<u32>, u32)>,
    identities: IntMap<u32, Option<PythonIdentity>>,
    indefinite_all: IntSet<u32>,
    classes_made: IntSet<u32>,
    /// Stores through the globals of any frame.
    broadcasts: cells::GlobalWrites,
    /// The slots of an object that show its annotations.
    annotation_names: [u32; 3],
    dict_name: u32,
    class_name: u32,
    frame_locals: u32,
    registry: u32,
    every_globals: u32,
    every_locals: u32,
    local_targets: IntMap<u32, Vec<u32>>,
    /// The module cells of each name, by their modules.
    globals_named: cells::GlobalCells,
    /// `sys.platform` of the target, from the build's request.
    platform: Option<Box<str>>,
    completion: Completion,
    local_writes: IntMap<u32, u32>,
    globals_shown: bool,
    locals_shown: bool,
    exposure: Exposure,
    /// One reporting bit per OpenOperation. Effects still belong to each origin.
    reported_operations: u8,
    regions: Vec<u32>,
    published: IntMap<u32, Published>,
    natives: unseen::Members,
    scalar_owners: [u32; CONSTANT_TYPES.len()],
    /// Possible native receivers and requested selectors meet once per pair.
    native_dispatch: Incidences<(u32, NativeDemand)>,
    /// Intern the ABI entry on first use. Most solves demand few natives.
    runtime_imports: IntMap<u32, Loader>,
    /// Selector to qualified method for a provider-confirmed open receiver.
    rooted_methods: IntMap<u32, u32>,
    /// The reductions of the runtime objects that live code makes.
    reductions: Vec<u32>,
    /// Independent activation witness for the coverage oracle only.
    observed: Option<IntSet<u32>>,

    void: u32,
    held_values: u32,
    allocated: u32,
    raised: u32,
    unknown: u32,
    builtins: u32,
    /// Snapshots are detached while delivery can register more readers.
    prior: Vec<Chunk>,
    members: Vec<u32>,
    edge_counts: [usize; 4],
    end: Option<Instant>,
    /// What the tables may hold.
    memory: Option<usize>,
    /// The work at which the sources get the next counts.
    next_pulse: u64,
    /// The region whose operation runs now.
    now: u32,
    comparisons: Vec<Comparison>,
    /// The one class object of a class cell, if its statement runs once.
    cell_class: IntMap<u32, u32>,
    orders: IntMap<(u32, u32), Order>,
    /// The classes that each class was compared with.
    compared: IntMap<u32, Vec<u32>>,
    /// The subclasses whose order used this order.
    order_users: IntMap<(u32, u32), Vec<u32>>,
    /// The definitions that `super()` finds if the order becomes `Free`.
    order_reads: IntMap<(u32, u32), Vec<(u32, u32)>>,
    /// Classes with an assignment to `__bases__`.
    rebased: IntSet<u32>,
    /// The type alone decided what the constraint did now.
    typed: bool,
    demand: imports::ImportDemand,
    /// The modules that the run time loads for each program.
    support: Vec<u32>,
    pending_source_imports: Vec<u32>,
    /// The watcher, shared value or dispatch that owns nested effects.
    origin: Option<effects::Origin>,
    /// The operation that runs now, and the native whose modules load now.
    site: u32,
    rooted: u32,
    /// The modules that start the solve are imported now. No code asks.
    starting: bool,
    /// By object: its sort, or `UNSORTED`.
    sorts: Vec<u8>,
    sort_ids: IntMap<(u8, u32), u8>,
}

fn spelling(symbol: crate::symbol::Symbol) -> &'static str {
    sym::SPELLINGS[symbol.index()]
}

/// The types of the constants of a source.
const CONSTANT_TYPES: [&str; 8] = [
    "NoneType", "bool", "int", "float", "complex", "str", "bytes", "ellipsis",
];

impl Constraint {
    /// The rule with the current ID of each value that it names. Objects,
    /// names and frames have one ID for life. A run of arguments, a call site
    /// and an operand not listed here keep theirs, so equal means equal work,
    /// and unequal proves nothing.
    fn current(mut self, root: impl Fn(u32) -> u32) -> Self {
        use Constraint as C;
        let values = match &mut self {
            C::Key { src, dst, .. } => [Some(src), Some(dst)],
            C::Item { key, dst, .. } => [Some(key), Some(dst)],
            C::SetItem { key, src, .. } => [Some(key), Some(src)],
            C::SetAttribute { src, .. } => [Some(src), None],
            C::DeleteItem { key, .. } => [Some(key), None],
            C::Attribute { dst, .. }
            | C::Format { dst, .. }
            | C::Contents { dst }
            | C::Keyword { dst, .. }
            | C::First { dst, .. }
            | C::Resume { dst, .. }
            | C::Iterate { dst, .. }
            | C::Spread { dst }
            | C::Next { dst, .. }
            | C::Await { dst, .. }
            | C::Slot { dst, .. }
            | C::Super { dst, .. }
            | C::SuperOf { dst, .. }
            | C::Accept { dst }
            | C::InheritAfter { dst, .. }
            | C::InheritAll { dst, .. }
            | C::Inherit { dst, .. }
            | C::Meta { dst, .. }
            | C::Bind { dst, .. }
            | C::Find { dst, .. }
            | C::PackageParent { dst }
            | C::Level { dst, .. }
            | C::ImportName { dst, .. }
            | C::FromList { dst, .. }
            | C::ExportSequence { dst }
            | C::Relative { dst, .. } => [Some(dst), None],
            _ => [None, None],
        };
        for value in values.into_iter().flatten() {
            if *value != NONE {
                *value = root(*value);
            }
        }
        self
    }

    /// The value that an object of the watched value must reach. `None`: the
    /// constraint only acts, or another constraint of the same operation has
    /// the duty.
    fn result(self, sites: &CallSites) -> Option<u32> {
        use Constraint as C;
        match self {
            C::Attribute { dst, .. }
            | C::Item { dst, .. }
            | C::Format { dst, .. }
            | C::Contents { dst }
            | C::Keyword { dst, .. }
            | C::First { dst, .. }
            | C::Resume { dst, .. }
            | C::Iterate { dst, .. }
            | C::Spread { dst }
            | C::Next { dst, .. }
            | C::Await { dst, .. }
            | C::Slot { dst, .. }
            | C::Super { dst, .. }
            | C::SuperOf { dst, .. }
            | C::Accept { dst }
            | C::InheritAfter { dst, .. }
            | C::InheritAll { dst, .. }
            | C::Inherit { dst, .. }
            | C::Meta { dst, .. }
            | C::Bind { dst, .. }
            | C::Find { dst, .. }
            | C::PackageParent { dst }
            | C::Level { dst, .. }
            | C::ImportName { dst, .. }
            | C::Relative { dst, .. } => Some(dst),
            C::Rebind(Invocation { site, .. }) | C::Call { site } => Some(sites.operands(site).dst),
            C::Key { src, dst, .. } => (src == NONE).then_some(dst),
            // `Truth` gives the result of the other operators.
            C::Left { operator, dst, .. } => {
                matches!(operator, Operator::Arithmetic { .. }).then_some(dst)
            }
            C::Reflected { compare, dst, .. } => (!compare).then_some(dst),
            // `Item` gives the contents; this adds the container.
            C::Slice { .. }
            | C::Unpack { .. }
            | C::Truth { .. }
            | C::FromList { .. }
            | C::ExportSequence { .. }
            | C::Reached { .. }
            | C::Member { .. }
            | C::SetAttribute { .. }
            | C::DeleteAttribute { .. }
            | C::SetItem { .. }
            | C::DeleteItem { .. }
            | C::DeleteKey { .. }
            | C::PackagePath { .. }
            | C::PackageContext { .. }
            | C::ImportPack(..)
            | C::ImportSpread(_)
            | C::ImportArgument { .. }
            | C::Initializer { .. }
            | C::Defaults { .. }
            | C::Test { .. }
            | C::Order { .. }
            | C::Below { .. }
            | C::Adopt { .. }
            | C::Exports { .. }
            | C::Exported { .. }
            | C::ExportedChild { .. }
            | C::Descriptor { .. }
            | C::Base { .. }
            | C::Construct { .. }
            | C::Named { .. }
            | C::Ordered { .. }
            | C::Hold
            | C::Evaluated { .. } => None,
        }
    }
}

/// Values may acquire an escape effect while a copy is waiting.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pending {
    Idle,
    Copy,
    Escape,
}

#[derive(Clone, Copy, Eq, PartialEq, Hash)]
enum NativeDemand {
    Attribute,
    Slot,
}

enum Projection {
    /// The opaque alternative already gives the result.
    Absorbed,
    /// Interpret this particular operand with its ordinary rule.
    Transfer,
}

/// Publication belongs to one completed solve. Reports are only observations.
#[derive(PartialEq, Eq)]
enum Completion {
    Fresh,
    Running,
    Settled,
    Extended,
    ConflictingProvider(u32),
    ConflictingMember(u32, u32),
    SourceFailure(u32, Box<str>),
    MissingRoot(u32, image::RootRefusal),
    Exhausted(Exhausted),
}

impl<'a> Solver<'a> {
    pub fn new(
        sources: &'a mut dyn Sources,
        members: &[NativeMember<'_>],
        options: SolveOptions,
    ) -> Self {
        let mut names = Names::default();
        let words = Words::new(&mut names);
        let mut slot = |symbol| names.id(spelling(symbol));
        let annotation_names = [
            sym::DUNDER_ANNOTATIONS,
            sym::DUNDER_ANNOTATE,
            sym::DUNDER_CONDITIONAL_ANNOTATIONS,
        ]
        .map(&mut slot);
        let (dict_name, class_name) = (slot(sym::DUNDER_DICT), slot(sym::DUNDER_CLASS));
        let frame_locals = names.id(FRAME_LOCALS);
        let mut solver = Self {
            scalar_owners: CONSTANT_TYPES.map(|ty| names.id(ty)),
            names,
            words,
            sources,
            options,
            report: Report::default(),
            sets: Sets::default(),
            copied: Vec::new(),
            parent: Vec::new(),
            queued: Vec::new(),
            escapes: std::collections::VecDeque::new(),
            edges: values::CopyEdges::default(),
            watchers: Vec::new(),
            links: watchers::Subscriptions::default(),
            cycle_tried: IntSet::default(),
            cycle_search: values::CycleSearch::default(),
            constraints: watchers::Watchers::default(),
            queue: std::collections::VecDeque::new(),
            kind: Vec::new(),
            fed: 0,
            delivery_words: 0,
            operand_masks: Vec::new(),
            binding_rows: values::BindingRows::default(),
            import_masks: Vec::new(),
            a: Vec::new(),
            b: Vec::new(),
            held: Vec::new(),
            cells_held: Vec::new(),
            object_cells: Vec::new(),
            every: Vec::new(),
            cell_rows: Vec::new(),
            cells: IntMap::default(),
            lookups: IntMap::default(),
            deferred_lookups: IntMap::default(),
            indefinite: IntSet::default(),
            definite: IntSet::default(),
            bound_lookups: IntMap::default(),
            made: IntMap::default(),
            singles: IntMap::default(),
            missed: Vec::new(),
            replay: values::Replay::default(),
            single_classes: IntSet::default(),
            star_targets: cells::Registrations::default(),
            displays: IntMap::default(),
            fields: IntMap::default(),
            forwarding: keywords::Forwarding::default(),
            call_sites: CallSites::default(),
            called: watchers::Dispatches::default(),
            effects: effects::Effects::default(),
            derived: IntMap::default(),
            entry_keys: IntMap::default(),
            runs: IntMap::default(),
            lazies: IntMap::default(),
            names_read: IntSet::default(),
            arguments: Vec::new(),
            import_calls: import_calls::Calls::default(),
            literals: indexmap::IndexMap::new(),
            spellings: IntMap::default(),
            scalar_types: Vec::new(),
            scalar_names: Vec::new(),
            reflected: Vec::new(),
            modules: Vec::new(),
            by_name: IntMap::default(),
            import_entries: None,
            probed: IntSet::default(),
            requests: IntMap::default(),
            functions: Vec::new(),
            classes: Vec::new(),
            live: Vec::new(),
            region_module: Vec::new(),
            frame_module: Vec::new(),
            parts: IntMap::default(),
            identities: IntMap::default(),
            indefinite_all: IntSet::default(),
            classes_made: IntSet::default(),
            broadcasts: cells::GlobalWrites::default(),
            annotation_names,
            dict_name,
            class_name,
            frame_locals,
            registry: NONE,
            every_globals: NONE,
            every_locals: NONE,
            local_targets: IntMap::default(),
            globals_named: cells::GlobalCells::default(),
            platform: None,
            completion: Completion::Fresh,
            local_writes: IntMap::default(),
            globals_shown: false,
            locals_shown: false,
            exposure: Exposure::Local,
            reported_operations: 0,
            regions: Vec::new(),
            published: IntMap::default(),
            natives: unseen::Members::default(),
            native_dispatch: Incidences::default(),
            runtime_imports: IntMap::default(),
            rooted_methods: IntMap::default(),
            reductions: Vec::new(),
            observed: None,
            qualified: IntMap::default(),
            void: 0,
            held_values: 0,
            allocated: 0,
            raised: 0,
            unknown: 0,
            builtins: NONE,
            prior: Vec::new(),
            members: Vec::new(),
            edge_counts: [0; 4],
            end: None,
            memory: None,
            next_pulse: 0,
            now: NONE,
            comparisons: Vec::new(),
            cell_class: IntMap::default(),
            orders: IntMap::default(),
            compared: IntMap::default(),
            order_users: IntMap::default(),
            order_reads: IntMap::default(),
            rebased: IntSet::default(),
            typed: false,
            demand: imports::ImportDemand::default(),
            support: Vec::new(),
            pending_source_imports: Vec::new(),
            origin: None,
            site: NONE,
            rooted: NONE,
            starting: false,
            sorts: Vec::new(),
            sort_ids: IntMap::default(),
        };
        let star = solver.object(Kind::Star, 0, NONE);
        let any = solver.object(Kind::Any, solver.words.constant, NONE);
        debug_assert_eq!((star, any), (STAR, ANY));
        for &member in members {
            if let Err((owner, name)) = solver.admit_member(member) {
                solver.completion = Completion::ConflictingMember(owner, name);
                solver.report.unfinished = true;
                break;
            }
        }
        solver.void = solver.value();
        solver.allocated = solver.value();
        solver.held_values = solver.value();
        let held = solver.held_values;
        solver.watch(held, Constraint::Hold);
        solver.raised = solver.value();
        solver.unknown = solver.value();
        let unknown = solver.unknown;
        solver.add(unknown, ANY);
        solver.registry = solver.object(Kind::Names, NONE, NONE);
        solver.every_globals = solver.object(Kind::Names, NONE, NONE);
        solver.every_locals = solver.object(Kind::Names, NONE, NONE);
        // The runtime prints an exception that no handler takes.
        let raised = solver.raised;
        solver.edge(raised, held, COPY);
        solver
    }

    fn admit_member(&mut self, member: NativeMember<'_>) -> Result<(), (u32, u32)> {
        let name = member.name;
        let selector = self.names.id(name);
        let (owner, read) = match member.source {
            MemberSource::Published(binding) => {
                if self
                    .published
                    .insert(selector, binding)
                    .is_some_and(|old| old != binding)
                {
                    let builtins = self
                        .names
                        .id(crate::catalog_generated::BUILTINS_MODULE_NAME);
                    return Err((builtins, selector));
                }
                return Ok(());
            }
            MemberSource::Attribute { owner, read } => (self.names.id(owner), read),
        };
        let read = match read {
            NativeRead::Method(definer) => NativeRead::Method(self.names.id(definer)),
            NativeRead::Descriptor(definer) => NativeRead::Descriptor(self.names.id(definer)),
        };
        // The defining attribute is shared by all its inheritors. Check
        // both keys before any lookup can give the definition a mode.
        let (NativeRead::Method(definer) | NativeRead::Descriptor(definer)) = read;
        for ty in [definer, owner] {
            self.natives.declare(ty, selector, read)?;
        }

        // An inherited method can witness the defining entry even when the
        // provider supplies no separate row for its base.
        if read == NativeRead::Method(self.words.object)
            && !self.rooted_methods.contains_key(&selector)
            && let Some(&(_, callable)) = RuntimeCallable::ROOTED_OBJECT_METHODS
                .iter()
                .find(|(member, _)| member.as_str() == name)
        {
            let method = self.member_name(read, selector);
            self.runtime_imports
                .insert(method, Loader::Pending(callable.runtime_roots()));
            self.rooted_methods.insert(selector, method);
        }
        Ok(())
    }

    fn fresh(&mut self) -> bool {
        match self.completion {
            Completion::Fresh => true,
            Completion::ConflictingMember(_, _) => false,
            _ => {
                self.completion = Completion::Extended;
                false
            }
        }
    }

    /// Read progress without altering the evidence required by seal.
    pub fn report(&self) -> &Report {
        &self.report
    }

    /// Record native activations independently of import resolution. A
    /// product solve needs only import requests and unmodelled effects.
    pub fn observe_natives(&mut self) {
        if self.fresh() {
            self.observed = Some(IntSet::default());
        }
    }

    pub fn run(&mut self, root: &str) -> Report {
        self.solve(&[root.to_owned()]);
        self.finish()
    }

    /// The run time loads these modules for each program, after the builtins
    /// and before the first root. No code of the program asks for them. Each
    /// is a support root: the search takes it from the product's own sources.
    pub fn support(&mut self, names: &[&str]) {
        if !self.fresh() {
            return;
        }
        for name in names {
            let name = self.names.id(name);
            self.support.push(name);
        }
    }

    /// The program runs on the target that `sys.platform` names so.
    pub fn target_platform(&mut self, platform: &str) {
        if self.fresh() {
            self.platform = Some(platform.into());
        }
    }

    /// The program runs with this import system, so the modules that its
    /// entries declare are live when an import can need them.
    pub fn import_system(&mut self, entries: ImportEntries) {
        if self.fresh() {
            self.import_entries = Some(entries);
        }
    }

    /// End the solve when its tables hold more than `bytes`.
    pub fn memory_budget(&mut self, bytes: usize) {
        if self.fresh() {
            self.memory = Some(bytes);
        }
    }

    /// The fixed point of the programs that start with these modules.
    pub fn solve(&mut self, roots: &[String]) {
        if !self.fresh() {
            return;
        }
        self.completion = Completion::Running;
        // A table without room unwinds from the middle of a transfer. The
        // completion then refuses each later use of the half-done state.
        let run = std::panic::AssertUnwindSafe(|| self.fixed_point(roots));
        if let Err(panic) = std::panic::catch_unwind(run) {
            match panic.downcast::<Refused>() {
                Ok(refused) => self.exhaust(refused.table, Some(refused.bytes)),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
    }

    fn exhaust(&mut self, table: Table, request_bytes: Option<usize>) {
        let tables = self.tables();
        self.report.unfinished = true;
        self.completion = Completion::Exhausted(Exhausted {
            table,
            table_bytes: tables
                .iter()
                .find(|row| row.0 == table)
                .map_or(0, |row| row.1),
            request_bytes,
            held_bytes: tables.iter().map(|row| row.1).sum(),
            budget_bytes: self.memory,
        });
    }

    /// Small allocations have no refusal of their own, so the sum of all
    /// tables has a bound too.
    fn weigh(&mut self) {
        let Some(budget) = self.memory else {
            return;
        };
        let tables = self.tables();
        if tables.iter().map(|row| row.1).sum::<usize>() > budget
            && let Some(&(largest, _)) = tables.iter().max_by_key(|row| row.1)
        {
            self.exhaust(largest, None);
        }
    }

    fn fixed_point(&mut self, roots: &[String]) {
        let start = Instant::now();
        self.end = self.options.limit.map(|limit| start + limit);
        // Every global name continues in the builtins.
        let builtins = CANONICAL_IMPORT_MODULES
            .iter()
            .find(|name| canonical_import_identity(name) == Some(PythonIdentity::BUILTINS_MODULE));
        if let Some(name) = builtins {
            let name = self.names.id(name);
            if let Some(module) = self.import_for(name, Some(Use::Support)).module() {
                self.builtins = self.modules[module as usize].object;
            }
        }
        for name in std::mem::take(&mut self.support) {
            if !self.require_root(name, Use::Support) {
                return;
            }
        }
        self.starting = true;
        for root in roots {
            let root = self.names.id(root);
            if !self.require_root(root, Use::Root) {
                break;
            }
        }
        self.starting = false;
        self.settle();
        // Values only grow, so the settled program decides each probe.
        if self.probed.iter().any(|&cell| self.nothing(cell)) {
            self.search_modules();
            self.settle();
        }
        if !self.report.unfinished && self.completion == Completion::Running && !roots.is_empty() {
            self.completion = Completion::Settled;
        }
        self.report.solve = start.elapsed().saturating_sub(self.report.load);
    }

    fn settle(&mut self) {
        let mut delta = Vec::new();
        let mut subscribers = Vec::new();
        while !self.late() {
            if self.propagate_effect() || self.catch_up() {
                continue;
            }
            // An installed source may ask the runtime for another module.
            // Drain after admitting the provider so cycles reuse the published
            // answer and no request inherits the caller's import site.
            if let Some(name) = self.pending_source_imports.pop() {
                self.import_for(name, Some(Use::Native));
                continue;
            }
            // Escape is an effect of the producer. Drain it before letting
            // another region or ordinary consumer observe its cells.
            if self.escapes.is_empty()
                && let Some(region) = self.regions.pop()
            {
                self.now = region;
                self.activate(region);
                self.site = NONE;
                self.now = NONE;
                continue;
            }
            let value = if let Some(value) = self.escapes.pop_front() {
                value
            } else if let Some(value) = self.queue.pop_front() {
                // Its delta can have moved to the escape queue.
                if self.queued[value as usize] != Pending::Copy {
                    continue;
                }
                value
            } else {
                break;
            };
            self.queued[value as usize] = Pending::Idle;
            let value = self.find(value);
            self.sets.take_delta(value, &mut delta);
            if delta.is_empty() {
                continue;
            }
            self.report.steps += 1;
            // These have the delta from here on, so a merge counts it as seen
            // by them. The merge links the lists anew, so read them first.
            subscribers.clear();
            subscribers.extend(self.edges.targets(value).iter().rev().copied());
            let split = subscribers.len();
            subscribers.extend(self.list(self.watchers[value as usize]));
            let (edges, watchers) = subscribers.split_at(split);
            if !self.forward(Some(value), edges, &delta) {
                break;
            }
            self.deliver(watchers, &delta);
        }
        self.pulse(true);
        let start = Instant::now();
        self.check_results();
        self.report.check += start.elapsed();
    }

    fn pulse(&mut self, settled: bool) {
        let pulse = Pulse {
            settled,
            steps: self.report.steps,
            words: self.sets.words_joined,
            fed: self.fed,
            cycle_visits: self.report.cycle_visits,
            cycles: self.report.cycles,
            values: self.parent.len(),
            objects: self.kind.len(),
            cells: self.cells.len(),
            held: self.sets.len(self.root(self.held_values)),
            edges: self.edge_counts,
            queued: self.queue.len() + self.escapes.len(),
            missed: self.missed.len(),
            twins: self.constraints.twins(),
            finished: self.constraints.finishes(),
            unfed: self.constraints.unfed(),
            set_bytes: self.sets.bytes(),
            edge_bytes: self.edges.bytes(),
            watcher_bytes: self.constraints.bytes() + self.links.bytes(),
        };
        self.sources.pulse(&pulse);
    }

    fn cost(&self) -> u64 {
        self.sets.words_joined + self.fed
    }

    // At most 64 candidate objects per input word. Charge before dispatch:
    // a transfer can install another reader and replay its history before
    // returning. The number of accepted objects is only known afterwards.
    const POLL_WORDS: usize = 1024;

    fn admit_delivery(&mut self, words: usize) -> bool {
        if self.report.unfinished {
            return false;
        }
        if self.end.is_some() {
            self.delivery_words += words;
            if self.delivery_words >= Self::POLL_WORDS {
                self.delivery_words = 0;
                return !self.late();
            }
        }
        true
    }

    fn late(&mut self) -> bool {
        self.observe();
        if self.end.is_some_and(|end| Instant::now() >= end) {
            self.report.unfinished = true;
        }
        self.report.unfinished
    }
}
