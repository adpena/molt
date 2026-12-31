//! One source as constraints. Ids are dense in the source; the solver adds
//! the base of the module when it activates a region.
//!
//! The solver builds each admitted source directly with its own name table.
//! Operation operands never need a second pass to rewrite name IDs.

use std::collections::HashMap;

use crate::PythonString;
use ruff_python_ast::{CmpOp, ConversionFlag, UnaryOp};

use super::{Literal, NONE, Names};
use crate::catalog_generated::SyntaxMember;
use crate::closed_world::program::ProgramSource;
use crate::closed_world::scan::CompilerImport;
use crate::closed_world::scope::{ScopeId, ScopeTree, Storage};
use crate::lexical;
use crate::symtable::{BindingId, ImplicitClassName, Lookup, NameAccess};
use crate::tree::{Node, NodeId, Tree};
use crate::value::{PyInt, Scalar};

/// How one argument binds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Pass {
    Positional,
    /// Any number of arguments of any kind, each from the value itself.
    Each,
    Star,
    Keyword(u32),
    Mapping,
}

pub type Argument = (Pass, u32);

/// A binary operation of the language, with the slots that it calls.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Operator {
    Is {
        negated: bool,
    },
    /// The result for two known constants is known.
    Compare {
        order: CompareOrder,
        forward: u32,
        reflected: u32,
    },
    Arithmetic {
        forward: u32,
        reflected: u32,
        /// `NONE` outside an augmented assignment.
        in_place: u32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CompareOrder {
    Equal,
    NotEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
}

/// The code whose names an operation sees.
#[derive(Clone, Debug, Default)]
pub struct LexicalFrame {
    /// The class site of a class body, or `NONE`.
    pub class: u32,
    /// The function index, or `NONE` outside functions.
    pub function: u32,
    /// The class cell around a function, for `super()`, or `NONE`.
    pub class_cell: u32,
    scopes: Vec<ScopeId>,
    /// `(name, value)` of each local and free variable.
    pub locals: Vec<(u32, u32)>,
}

/// A run of an argument, value or parameter column.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Run {
    pub start: u32,
    pub length: u32,
}

impl Run {
    pub fn range(self) -> std::ops::Range<usize> {
        self.start as usize..(self.start + self.length) as usize
    }
}

/// What an eager from-import reads before writing its ordinary binding.
/// Each name is an id in the same table as the rest of this extent.
#[derive(Clone, Copy, Debug)]
pub enum FromSource {
    Registry { name: u32, level: u32, member: u32 },
    Native(u32),
    Inert,
}

/// One unpack reserves its results contiguously, then the imprecise
/// iterator output and, if starred, a distinct middle payload. Only
/// the result run is mandatory. An empty middle is a valid list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Unpack {
    pub outputs: Run,
    pub star: Option<Starred>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Starred {
    pub position: u32,
    pub list: u32,
}

impl Unpack {
    pub(super) fn element(self) -> u32 {
        self.outputs.start + self.outputs.length
    }

    pub(super) fn target(self, position: u32) -> u32 {
        if self.star.is_some_and(|s| s.position == position) {
            self.element() + 1
        } else {
            self.outputs.start + position
        }
    }

    pub(super) fn accepts(self, length: u32) -> bool {
        match self.star {
            Some(_) => length >= self.outputs.length - 1,
            None => length == self.outputs.length,
        }
    }

    /// Map an operand of an admitted sequence to the corresponding
    /// destination. The suffix is numbered from the right.
    pub(super) fn destination(self, index: u32, length: u32) -> u32 {
        debug_assert!(self.accepts(length) && index < length);
        let position = match self.star {
            Some(star) if index >= star.position => {
                let remaining = length - index;
                star.position
                    .max(self.outputs.length.saturating_sub(remaining))
            }
            _ => index,
        };
        self.target(position)
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Op {
    /// A site of this source makes its object.
    Object {
        dst: u32,
        object: u32,
    },
    Constant {
        dst: u32,
        value: u32,
    },
    /// Fixed prefix and suffix as local constants when the field stands
    /// alone without a spec. Otherwise only its protocol effects are known.
    Format {
        src: u32,
        fragments: Option<[u32; 2]>,
        conversion: ConversionFlag,
        dst: u32,
    },
    /// Some constant.
    Any {
        dst: u32,
    },
    /// A value this extent does not model.
    Open {
        dst: u32,
    },
    Copy {
        src: u32,
        dst: u32,
    },
    Global {
        name: u32,
        dst: u32,
    },
    SetGlobal {
        name: u32,
        src: u32,
    },
    ClassName {
        class: u32,
        name: u32,
        dst: u32,
    },
    SetClassName {
        class: u32,
        name: u32,
        src: u32,
    },
    Attribute {
        object: u32,
        name: u32,
        dst: u32,
    },
    SetAttribute {
        object: u32,
        name: u32,
        src: u32,
    },
    DeleteAttribute {
        object: u32,
        name: u32,
    },
    Item {
        object: u32,
        key: u32,
        dst: u32,
    },
    SetItem {
        object: u32,
        key: u32,
        src: u32,
    },
    /// Every cell of the object.
    Contents {
        src: u32,
        dst: u32,
    },
    Unpack {
        src: u32,
        plan: Unpack,
    },
    Iterate {
        src: u32,
        dst: u32,
    },
    Slot {
        object: u32,
        name: u32,
        arguments: Run,
        dst: u32,
    },
    Call {
        callee: u32,
        arguments: Run,
        dst: u32,
    },
    Import {
        name: u32,
        level: u32,
        leaf: bool,
        dst: u32,
    },
    ImportFrom {
        source: FromSource,
        dst: u32,
    },
    /// A `lazy` statement of the module: the import runs when code reads
    /// the global `binding`.
    ImportLazy {
        binding: u32,
        name: u32,
        level: u32,
        member: u32,
        leaf: bool,
    },
    ImportStar {
        name: u32,
        level: u32,
    },
    Test {
        src: u32,
        then: u32,
        other: u32,
    },
    Binary {
        operator: Operator,
        left: u32,
        right: u32,
        dst: u32,
    },
    /// An await of a value.
    Await {
        src: u32,
        dst: u32,
    },
    DeleteItem {
        object: u32,
        key: u32,
    },
    /// An operation that this extent does not break down.
    Unmodelled {
        arguments: Run,
        dst: u32,
    },
    Raise {
        src: u32,
    },
    /// Any value that a live region raises, or unseen code.
    Caught {
        dst: u32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Site {
    Function(u32),
    Class(u32),
    /// A display, generator or argument pack, with the native type's name.
    Container(u32, Run),
    /// A fixed-length immutable sequence, including the empty tuple.
    Tuple(u32, Run),
    /// A fresh list consumed only by its immediate unpack.
    ImmediateList(u32, Run),
    /// The first element is known, but a spread can change the length.
    TupleHead(u32, Run),
    /// A dictionary display with adjacent key and value operands.
    Pairs(u32, Run),
    /// A tuple of surplus positional arguments.
    Args(u32),
    /// A dictionary of surplus keywords, owned by this local function.
    Kwargs(u32, u32),
}

impl Site {
    /// An empty mapping can still acquire named entries through later stores.
    pub(super) fn initial(self) -> Option<Run> {
        match self {
            Self::Container(_, initial) if initial.length != 0 => Some(initial),
            Self::Tuple(_, initial)
            | Self::ImmediateList(_, initial)
            | Self::TupleHead(_, initial)
            | Self::Pairs(_, initial) => Some(initial),
            Self::Args(_)
            | Self::Kwargs(..)
            | Self::Container(..)
            | Self::Class(_)
            | Self::Function(_) => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Function {
    pub node: NodeId,
    pub name: u32,
    /// Positional parameters, then keyword-only ones: `(name, value)`.
    pub parameters: Vec<(u32, u32)>,
    pub positional_only: u32,
    pub positional: u32,
    /// The value and the argument pack of `*args` and `**kwargs`.
    pub star: (u32, u32),
    pub mapping: (u32, u32),
    /// `(parameter value, default value)`, copied by the definition.
    pub defaults: Vec<(u32, u32)>,
    pub result: u32,
    /// Proven pointwise operations from a parameter to this result.
    /// An empty run uses the shared body result.
    pub(super) return_path: Run,
    /// The object a call returns when the body suspends.
    pub generator: u32,
    pub region: u32,
    /// Annotations run when a reader asks for them.
    pub annotations: u32,
    pub module_level: bool,
    pub frame: u32,
}

impl Function {
    pub(super) fn named_parameters(&self) -> &[(u32, u32)] {
        &self.parameters[self.positional_only as usize..]
    }
}

#[derive(Clone, Debug)]
pub struct Class {
    pub node: NodeId,
    pub name: u32,
    /// `__name__`: the name before private-name mangling.
    pub title: u32,
    /// The statement runs at most once in one run of the module.
    pub once: bool,
    pub bases: Run,
    pub keywords: Run,
    pub result: u32,
    /// Names each run of the body binds and never deletes.
    pub definite: Vec<u32>,
    pub cell: u32,
    /// Annotations run when a reader asks for them.
    pub annotations: u32,
}

#[derive(Default)]
pub struct Extent {
    pub values: u32,
    /// The node that made each value, for messages.
    pub origins: Vec<NodeId>,
    /// Sorted by region; `regions[r]..regions[r + 1]` is region `r`.
    pub ops: Vec<Op>,
    /// The frame of each operation.
    pub op_frames: Vec<u32>,
    /// The node of each operation, for messages.
    pub op_nodes: Vec<NodeId>,
    pub frames: Vec<LexicalFrame>,
    pub regions: Vec<u32>,
    pub arguments: Vec<Argument>,
    /// Values placed directly into fresh displays, before any mutation.
    pub elements: Vec<u32>,
    pub sites: Vec<Site>,
    pub functions: Vec<Function>,
    /// Indices in ops, in evaluation order. Each run belongs to one function.
    pub(super) return_ops: Vec<u32>,
    pub classes: Vec<Class>,
    pub constants: Vec<Scalar>,
    /// Values that one copy cycle of one region joins.
    pub cycles: Vec<(u32, u32)>,
}

// One temporary dense column for the module. A second producer, even
// in a dormant region, makes the value shared. No proof depends on
// which call or frame first becomes visible to the solver.
#[derive(Clone, Copy)]
enum Producer {
    Unwritten,
    Parameter,
    Operation(u32),
    Shared,
}

impl Producer {
    fn record(&mut self, producer: Self) {
        *self = match self {
            Self::Unwritten => producer,
            _ => Self::Shared,
        };
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ResultKind {
    Object,
    Constant,
    Format,
    Any,
    Open,
    Copy,
    Global,
    ClassName,
    Attribute,
    Item,
    Contents,
    Iterate,
    Unpack,
    Slot,
    Call,
    Import,
    ImportFrom,
    Binary,
    Await,
    Unmodelled,
    Caught,
}

/// Operands that must have a value before a result is required.
pub(super) enum Inputs {
    None,
    One(u32),
    Pair(u32, u32),
    Call(u32, Run),
    Arguments(Run),
}

impl Op {
    /// One producer description for return paths and final result checks.
    pub(super) fn result(self) -> Option<(ResultKind, Run, Inputs)> {
        use ResultKind as K;
        let (kind, dst, inputs) = match self {
            Op::Unpack { src, plan } => return Some((K::Unpack, plan.outputs, Inputs::One(src))),
            Op::Object { dst, .. } => (K::Object, dst, Inputs::None),
            Op::Constant { dst, .. } => (K::Constant, dst, Inputs::None),
            Op::Format { src, dst, .. } => (K::Format, dst, Inputs::One(src)),
            Op::Any { dst } => (K::Any, dst, Inputs::None),
            Op::Open { dst } => (K::Open, dst, Inputs::None),
            Op::Caught { dst } => (K::Caught, dst, Inputs::None),
            Op::Copy { src, dst } => (K::Copy, dst, Inputs::One(src)),
            Op::Global { dst, .. } => (K::Global, dst, Inputs::None),
            Op::ClassName { dst, .. } => (K::ClassName, dst, Inputs::None),
            Op::Attribute { object, dst, .. } => (K::Attribute, dst, Inputs::One(object)),
            Op::Item { object, key, dst } => (K::Item, dst, Inputs::Pair(object, key)),
            Op::Contents { src, dst } => (K::Contents, dst, Inputs::One(src)),
            Op::Iterate { src, dst } => (K::Iterate, dst, Inputs::One(src)),
            Op::Slot {
                object,
                arguments,
                dst,
                ..
            } => (K::Slot, dst, Inputs::Call(object, arguments)),
            Op::Call {
                callee,
                arguments,
                dst,
            } => (K::Call, dst, Inputs::Call(callee, arguments)),
            Op::Import { dst, .. } => (K::Import, dst, Inputs::None),
            Op::ImportFrom { dst, .. } => (K::ImportFrom, dst, Inputs::None),
            Op::Binary {
                left, right, dst, ..
            } => (K::Binary, dst, Inputs::Pair(left, right)),
            Op::Await { src, dst } => (K::Await, dst, Inputs::One(src)),
            Op::Unmodelled { arguments, dst } => (K::Unmodelled, dst, Inputs::Arguments(arguments)),
            Op::SetGlobal { .. }
            | Op::SetClassName { .. }
            | Op::SetAttribute { .. }
            | Op::DeleteAttribute { .. }
            | Op::SetItem { .. }
            | Op::DeleteItem { .. }
            | Op::ImportLazy { .. }
            | Op::ImportStar { .. }
            | Op::Test { .. }
            | Op::Raise { .. } => return None,
        };
        Some((
            kind,
            Run {
                start: dst,
                length: 1,
            },
            inputs,
        ))
    }

    /// Only these transfers distribute over a union of argument values.
    pub(super) fn pointwise_input(self) -> Option<u32> {
        match self {
            Self::Copy { src, .. } | Self::Format { src, .. } => Some(src),
            _ => None,
        }
    }
}

impl Extent {
    fn plan_returns(
        &mut self,
        scopes: &ScopeTree,
        locals: impl Iterator<Item = (ScopeId, u32, u32)>,
    ) {
        if self.functions.is_empty() {
            return;
        }
        let mut producers = vec![Producer::Unwritten; self.values as usize];
        let mut owners = vec![None; self.values as usize];
        for (owner, _, slot) in locals {
            owners[slot as usize] = Some(owner);
        }
        // A frame dictionary can merge same-named locations. A write
        // through either spelling must remain visible through both.
        for frame in &self.frames {
            for pair in frame.locals.windows(2) {
                if pair[0].0 == pair[1].0 {
                    for &(_, slot) in pair {
                        producers[slot as usize] = Producer::Shared;
                    }
                }
            }
        }
        for f in &self.functions {
            for &(_, slot) in &f.parameters {
                producers[slot as usize].record(Producer::Parameter);
            }
            for slot in [f.star.0, f.mapping.0] {
                if slot != NONE {
                    producers[slot as usize] = Producer::Shared;
                }
            }
        }
        for (at, &op) in self.ops.iter().enumerate() {
            if let Some((_, outputs, _)) = op.result() {
                for dst in outputs.range() {
                    producers[dst].record(Producer::Operation(at as u32));
                }
            }
        }
        for f in &mut self.functions {
            if f.generator != NONE {
                continue;
            }
            let Some(scope) = scopes.scope_of(f.node) else {
                continue;
            };
            let region = f.region as usize;
            let ops = self.regions[region]..self.regions[region + 1];
            let start = self.return_ops.len();
            let mut value = f.result;
            // A simple path visits at most the operations in its
            // region. A longer walk has entered a copy cycle.
            for _ in ops.clone() {
                let Producer::Operation(at) = producers[value as usize] else {
                    break;
                };
                if !ops.contains(&at) {
                    break;
                }
                let Some(src) = self.ops[at as usize].pointwise_input() else {
                    break;
                };
                if owners[src as usize].is_some_and(|id| id != scope) {
                    break;
                }
                self.return_ops.push(at);
                if matches!(producers[src as usize], Producer::Parameter) {
                    if f.parameters.iter().any(|&(_, p)| p == src) {
                        self.return_ops[start..].reverse();
                        f.return_path = Run {
                            start: start as u32,
                            length: (self.return_ops.len() - start) as u32,
                        };
                    }
                    break;
                }
                value = src;
            }
            if f.return_path.length == 0 {
                self.return_ops.truncate(start);
            }
        }
    }
}

impl Extent {
    /// The extent of a module with no body: a namespace package. It is what
    /// a source with no statement gives.
    pub fn bodiless() -> Self {
        Extent {
            frames: vec![LexicalFrame {
                class: NONE,
                function: NONE,
                class_cell: NONE,
                ..LexicalFrame::default()
            }],
            regions: vec![0; MODULE_ANNOTATIONS as usize + 2],
            ..Extent::default()
        }
    }
}

/// A region, frame and source node accompany each operation until we
/// split the sorted rows into the extent's columns.
type PendingOp = (u32, u32, NodeId, Op);

impl Extent {
    /// Index the sorted regions and find their copy cycles in the same scan.
    fn index_regions(&mut self, count: u32, ops: &[PendingOp]) {
        // A value can participate in several regions. One-based stamps
        // distinguish their edges without clearing the column each time.
        #[derive(Clone, Copy, Default)]
        struct LastCopy {
            read: u32,
            written: u32,
        }

        let mut last = vec![LastCopy::default(); self.values as usize];
        self.regions = Vec::with_capacity(count as usize + 1);
        self.regions.push(0);
        let mut at = 0;
        for region in 0..count {
            let start = at;
            let stamp = region + 1;
            let mut possible = false;
            while at < ops.len() && ops[at].0 == region {
                if let Op::Copy { src, dst } = ops[at].3 {
                    // On the last edge of any nontrivial cycle the source
                    // has already been written and the destination read.
                    let (src, dst) = (src as usize, dst as usize);
                    possible |= last[src].written == stamp && last[dst].read == stamp;
                    last[src].read = stamp;
                    last[dst].written = stamp;
                }
                at += 1;
            }
            self.regions.push(at as u32);
            if possible {
                // Confirm the candidate with every edge in source order
                // so the solver gets the same merge representatives.
                let edges = ops[start..at].iter().filter_map(|row| match row.3 {
                    Op::Copy { src, dst } => Some((src, dst)),
                    _ => None,
                });
                let graph = petgraph::graphmap::DiGraphMap::<u32, ()>::from_edges(edges);
                petgraph::algo::TarjanScc::new().run(&graph, |component| {
                    for &value in &component[1..] {
                        self.cycles.push((component[0], value));
                    }
                });
            }
        }
        debug_assert_eq!(at, ops.len());
    }
}

struct Builder<'a> {
    source: &'a ProgramSource,
    tree: &'a Tree,
    scopes: &'a ScopeTree,
    names: &'a mut Names,
    out: Extent,
    ops: Vec<PendingOp>,
    frame: u32,
    /// The region that evaluates the annotations of the module or class.
    annotations: u32,
    literals: HashMap<Literal, u32>,
    locals: HashMap<BindingId, (ScopeId, u32, u32)>,
    region: u32,
    region_count: u32,
    scope: ScopeId,
    class: u32,
    /// The class cell of the class body around the current code.
    class_cell: u32,
    function: Option<(u32, u32)>,
    at: NodeId,
}

/// An exact literal can feed another operation without creating a
/// provisional value or a dynamic dispatch in the discovery graph.
enum Operand {
    Literal(NodeId, Scalar),
    Emitted(u32),
}

/// A spread of a fresh list or tuple contributes its operands, in
/// order. All other spreads retain their iteration site. A nested
/// unstarred display is one operand regardless of its length.
enum Segment {
    One(NodeId),
    Iterate(NodeId),
}

impl Segment {
    fn node(self) -> NodeId {
        match self {
            Self::One(id) | Self::Iterate(id) => id,
        }
    }
}

struct Positionals<'a> {
    tree: &'a Tree,
    rest: &'a [NodeId],
    pending: Vec<&'a [NodeId]>,
}

impl<'a> Positionals<'a> {
    fn new(tree: &'a Tree, rest: &'a [NodeId]) -> Self {
        Self {
            tree,
            rest,
            pending: Vec::new(),
        }
    }

    fn display(tree: &'a Tree, value: NodeId) -> Option<&'a [NodeId]> {
        match tree.node(value) {
            Node::Tuple { elts, .. } | Node::List { elts, .. } => Some(elts),
            _ => None,
        }
    }
}

impl Iterator for Positionals<'_> {
    type Item = Segment;

    fn next(&mut self) -> Option<Segment> {
        loop {
            let Some((&node, tail)) = self.rest.split_first() else {
                self.rest = self.pending.pop()?;
                continue;
            };
            self.rest = tail;
            let Node::Starred { value, .. } = self.tree.node(node) else {
                return Some(Segment::One(node));
            };
            let Some(inner) = Self::display(self.tree, *value) else {
                return Some(Segment::Iterate(node));
            };
            if !tail.is_empty() {
                self.pending.push(tail);
            }
            self.rest = inner;
        }
    }
}

enum Display {
    List,
    Tuple,
}

enum Place {
    Open,
    Local(u32),
    Global(u32),
    Class(u32, u32),
}

/// The region of a module that evaluates its annotations.
pub const MODULE_ANNOTATIONS: u32 = 1;

pub(super) fn build(source: &ProgramSource, names: &mut Names) -> Extent {
    let tree = source.tree();
    let mut builder = Builder {
        source,
        tree,
        scopes: source.lexical_scopes(),
        names,
        out: Extent::default(),
        ops: Vec::new(),
        frame: 0,
        literals: HashMap::new(),
        locals: HashMap::new(),
        region: 0,
        region_count: MODULE_ANNOTATIONS + 1,
        annotations: MODULE_ANNOTATIONS,
        scope: ScopeId::MODULE,
        class: NONE,
        class_cell: NONE,
        function: None,
        at: Tree::ROOT,
    };
    builder.out.frames.push(LexicalFrame {
        class: NONE,
        function: NONE,
        class_cell: NONE,
        ..LexicalFrame::default()
    });
    if let Node::Module { body } = tree.node(Tree::ROOT) {
        builder.suite(body);
    }
    builder.finish()
}

impl<'a> Builder<'a> {
    fn finish(mut self) -> Extent {
        self.ops.sort_by_key(|row| row.0);
        self.out.index_regions(self.region_count, &self.ops);
        for frame in &mut self.out.frames {
            frame.locals = self
                .locals
                .values()
                .filter(|(scope, _, _)| frame.scopes.contains(scope))
                .map(|&(_, name, value)| (name, value))
                .collect();
            frame.locals.sort_unstable();
        }
        self.out.op_frames = self.ops.iter().map(|row| row.1).collect();
        self.out.op_nodes = self.ops.iter().map(|row| row.2).collect();
        self.out.ops = self.ops.into_iter().map(|row| row.3).collect();
        self.out
            .plan_returns(self.scopes, self.locals.values().copied());
        self.out
    }

    fn value(&mut self) -> u32 {
        self.out.values += 1;
        self.out.origins.push(self.at);
        self.out.values - 1
    }

    fn emit(&mut self, op: Op) {
        self.ops.push((self.region, self.frame, self.at, op));
    }

    fn new_region(&mut self) -> u32 {
        self.region_count += 1;
        self.region_count - 1
    }

    /// Run `body` in `region` and come back.
    fn within<T>(&mut self, region: u32, body: impl FnOnce(&mut Self) -> T) -> T {
        let saved = std::mem::replace(&mut self.region, region);
        let out = body(self);
        self.region = saved;
        out
    }

    fn arguments(&mut self, rows: &[Argument]) -> Run {
        let start = self.out.arguments.len() as u32;
        self.out.arguments.extend_from_slice(rows);
        Run {
            start,
            length: rows.len() as u32,
        }
    }

    fn site(&mut self, site: Site) -> u32 {
        self.out.sites.push(site);
        self.out.sites.len() as u32 - 1
    }

    fn container(&mut self, kind: &str, parts: &[u32]) -> u32 {
        self.allocate_container(kind, parts, Site::Container)
    }

    fn allocate_container(&mut self, kind: &str, parts: &[u32], site: fn(u32, Run) -> Site) -> u32 {
        let object = self.container_site(kind, parts, site);
        let dst = self.value();
        self.emit(Op::Object { dst, object });
        dst
    }

    fn container_site(&mut self, kind: &str, parts: &[u32], site: fn(u32, Run) -> Site) -> u32 {
        let kind = self.names.id(kind);
        // Construction stores directly into fresh storage. Key protocols
        // for sets and mappings are modeled at their own expression sites.
        let initial = Run {
            start: self.out.elements.len() as u32,
            length: parts.len() as u32,
        };
        self.out.elements.extend_from_slice(parts);
        self.site(site(kind, initial))
    }

    fn any(&mut self) -> u32 {
        let dst = self.value();
        self.emit(Op::Any { dst });
        dst
    }

    fn open(&mut self) -> u32 {
        let dst = self.value();
        self.emit(Op::Open { dst });
        dst
    }

    /// The one way out for an operation without a rule here: unseen code
    /// gets the operands and gives the result.
    fn unmodelled(&mut self, operands: &[u32]) -> u32 {
        let rows: Vec<Argument> = operands
            .iter()
            .map(|&row| (Pass::Positional, row))
            .collect();
        let arguments = self.arguments(&rows);
        let dst = self.value();
        self.emit(Op::Unmodelled { arguments, dst });
        dst
    }

    fn await_(&mut self, src: u32) -> u32 {
        let dst = self.value();
        self.emit(Op::Await { src, dst });
        dst
    }

    fn iterate(&mut self, src: u32, is_async: bool) -> u32 {
        if is_async {
            let iterator = self.slot(src, "__aiter__", &[]);
            let step = self.slot(iterator, "__anext__", &[]);
            return self.await_(step);
        }
        let dst = self.value();
        self.emit(Op::Iterate { src, dst });
        dst
    }

    /// `key` goes into a hash table that holds `table`'s contents.
    ///
    /// The keys share one value. One value for each key would compare each of
    /// them with the whole table: keys times contents for a display.
    fn hashed(&mut self, keys: &[u32], table: u32) {
        let key = match *keys {
            [] => return,
            [key] => key,
            _ => {
                let all = self.value();
                for &key in keys {
                    self.copy(key, all);
                }
                all
            }
        };
        self.slot(key, "__hash__", &[]);
        let known = self.value();
        self.emit(Op::Contents {
            src: table,
            dst: known,
        });
        self.slot(key, "__eq__", &[known]);
        self.slot(known, "__eq__", &[key]);
    }

    /// The constant that a literal node holds.
    fn literal(&mut self, value: Option<Scalar>) -> u32 {
        match value {
            Some(value) => self.constant(value),
            None => self.any(),
        }
    }

    fn scalar(&mut self, value: Scalar) -> u32 {
        let next = self.out.constants.len() as u32;
        let constants = &mut self.out.constants;
        *self
            .literals
            .entry(Literal(value))
            .or_insert_with_key(|key| {
                constants.push(key.0.clone());
                next
            })
    }

    fn constant(&mut self, value: Scalar) -> u32 {
        let value = self.scalar(value);
        let dst = self.value();
        self.emit(Op::Constant { dst, value });
        dst
    }

    fn copy(&mut self, src: u32, dst: u32) {
        self.emit(Op::Copy { src, dst });
    }

    fn local(&mut self, binding: BindingId, scope: ScopeId, name: u32) -> u32 {
        if let Some(&(_, _, value)) = self.locals.get(&binding) {
            return value;
        }
        let value = self.value();
        self.locals.insert(binding, (scope, name, value));
        value
    }

    fn place(&mut self, site: NodeId, name: &str) -> Place {
        let id = self.names.id(name);
        let symbols = self.scopes.symbols();
        self.located(symbols.resolve(site), symbols.binding_id(site), id)
    }

    fn located(&mut self, access: NameAccess, binding: Option<BindingId>, id: u32) -> Place {
        match self.scopes.project(access.storage) {
            Storage::Fast | Storage::Cell(_) => {
                // An inline read can address a fast binding outside its own scope.
                let Some(binding) = binding else {
                    return Place::Open;
                };
                let Some(scope) = access
                    .owner
                    .and_then(|owner| self.scopes.execution_scope(owner))
                else {
                    return Place::Open;
                };
                Place::Local(self.local(binding, scope, id))
            }
            Storage::ClassNamespace => Place::Class(self.class, id),
            Storage::Global => Place::Global(id),
            Storage::TypeParameterCell(_) | Storage::UnresolvedOwner => Place::Open,
        }
    }

    /// The place of a name that the class body `node` itself uses.
    fn implicit(&mut self, node: NodeId, name: ImplicitClassName) -> Place {
        let id = self.names.id(name.text());
        match self.scopes.symbols().implicit(node, name) {
            // The class namespace holds a global that the body only reads.
            Some((access, binding))
                if access.lookup != Lookup::Class
                    || matches!(access.storage, crate::symtable::Storage::Cell(_)) =>
            {
                self.located(access, binding, id)
            }
            _ => Place::Class(self.class, id),
        }
    }

    /// The implicit stores of a class body that leave its namespace. Without
    /// them a later read of the global or the cell would find it unbound.
    fn implicit_stores(&mut self, node: NodeId, body: &[NodeId]) {
        for name in ImplicitClassName::STORES {
            let place = self.implicit(node, name);
            if matches!(place, Place::Class(..)) {
                continue;
            }
            let Some(plan) = self.source.class_statement(node) else {
                return;
            };
            let source_keys = self.source.target().minor() >= 13;
            let src = match name {
                ImplicitClassName::Name => unreachable!("a load"),
                ImplicitClassName::Module => {
                    let place = self.implicit(node, ImplicitClassName::Name);
                    let captured = matches!(place, Place::Local(_));
                    let id = self.names.id(ImplicitClassName::Name.text());
                    self.load(place, captured, id)
                }
                ImplicitClassName::Qualname => {
                    self.constant(Scalar::Str(plan.qualname.as_ref().into()))
                }
                ImplicitClassName::FirstLine if source_keys => {
                    self.constant(Scalar::Int(PyInt::Small(plan.first_line.into())))
                }
                ImplicitClassName::Doc => {
                    let Some(doc) = body
                        .first()
                        .and_then(|&first| self.tree.statement_docstring(first))
                    else {
                        continue;
                    };
                    self.literal(doc.scalar())
                }
                ImplicitClassName::StaticAttributes if source_keys => {
                    let names: Vec<u32> = plan
                        .static_attributes
                        .iter()
                        .map(|name| self.constant(Scalar::Str(name.as_ref().into())))
                        .collect();
                    self.container("tuple", &names)
                }
                // The solver has no value for a type parameter tuple of a
                // class, an annotate function or a cell.
                ImplicitClassName::TypeParameters if !plan.parameters.is_empty() => self.open(),
                ImplicitClassName::Annotate if !plan.code.deferred_annotations.is_empty() => {
                    self.open()
                }
                ImplicitClassName::ClassDictCell if plan.code.class_cells.namespace => self.open(),
                ImplicitClassName::ClassCell if plan.code.class_cells.class => self.open(),
                _ => continue,
            };
            self.store(place, src);
        }
    }

    fn read(&mut self, site: NodeId, name: &str) -> u32 {
        let place = self.place(site, name);
        let captured = self.class != NONE && matches!(self.scopes.resolve(site), Storage::Cell(_));
        let name = self.names.id(name);
        self.load(place, captured, name)
    }

    /// `captured`: a class body reads a cell of an enclosing scope.
    fn load(&mut self, place: Place, captured: bool, name: u32) -> u32 {
        match place {
            Place::Local(value) if captured => {
                // LOAD_FROM_DICT_OR_DEREF consults the class mapping before
                // falling through to the captured location.
                let dst = self.value();
                self.emit(Op::ClassName {
                    class: self.class,
                    name,
                    dst,
                });
                self.copy(value, dst);
                dst
            }
            Place::Local(value) => value,
            Place::Open => self.unmodelled(&[]),
            Place::Global(name) => {
                let dst = self.value();
                self.emit(Op::Global { name, dst });
                dst
            }
            Place::Class(class, name) => {
                let dst = self.value();
                self.emit(Op::ClassName { class, name, dst });
                // An unbound name falls through to the globals.
                self.emit(Op::Global { name, dst });
                dst
            }
        }
    }

    fn write(&mut self, site: NodeId, name: &str, src: u32) {
        let place = self.place(site, name);
        self.store(place, src);
    }

    fn store(&mut self, place: Place, src: u32) {
        match place {
            Place::Open => {
                self.unmodelled(&[src]);
            }
            Place::Local(dst) => self.copy(src, dst),
            Place::Global(name) => self.emit(Op::SetGlobal { name, src }),
            Place::Class(class, name) => self.emit(Op::SetClassName { class, name, src }),
        }
    }

    fn assign(&mut self, target: NodeId, src: u32) {
        self.at = target;
        match self.tree.node(target) {
            Node::Name { id, .. } => self.write(target, id, src),
            Node::Attribute { value, attr, .. } => {
                let object = self.expression(*value);
                let name = self.names.id(attr);
                self.emit(Op::SetAttribute { object, name, src });
            }
            Node::Subscript { value, slice, .. } => {
                let object = self.expression(*value);
                let key = self.expression(*slice);
                self.emit(Op::SetItem { object, key, src });
            }
            Node::Starred { value, .. } => {
                let packed = self.container("list", &[src]);
                self.assign(*value, packed);
            }
            Node::List { elts, .. } | Node::Tuple { elts, .. } => {
                let outputs = Run {
                    start: self.out.values,
                    length: elts.len() as u32,
                };
                for _ in elts {
                    self.value();
                }
                // One shared result for alternatives that require iteration.
                self.value();
                let star = elts
                    .iter()
                    .position(|&id| matches!(self.tree.node(id), Node::Starred { .. }))
                    .map(|position| {
                        let middle = self.value();
                        let list = self.container_site("list", &[middle], Site::Container);
                        Starred {
                            position: position as u32,
                            list,
                        }
                    });
                let plan = Unpack { outputs, star };
                self.emit(Op::Unpack { src, plan });
                for (index, &element) in elts.iter().enumerate() {
                    let target = match self.tree.node(element) {
                        Node::Starred { value, .. } => *value,
                        _ => element,
                    };
                    self.assign(target, outputs.start + index as u32);
                }
            }
            other => {
                let parts = self.children(other);
                self.unmodelled(&[&parts[..], &[src]].concat());
            }
        }
    }

    /// Source lowering ensures the provider and reads its attribute.
    /// There is no local binding and no from-list submodule search.
    fn syntax_member(&mut self, role: SyntaxMember) -> u32 {
        let (module, member) = role.binding();
        let object = self.value();
        let name = self.names.id(module);
        self.emit(Op::Import {
            name,
            level: 0,
            leaf: true,
            dst: object,
        });
        let name = self.names.id(member);
        let dst = self.value();
        self.emit(Op::Attribute { object, name, dst });
        dst
    }

    fn construct(&mut self, role: SyntaxMember, operands: &[u32]) -> u32 {
        let callee = self.syntax_member(role);
        let args: Vec<_> = operands
            .iter()
            .map(|&value| (Pass::Positional, value))
            .collect();
        self.call(callee, &args)
    }

    fn item(&mut self, object: u32, key: u32) -> u32 {
        let dst = self.value();
        self.emit(Op::Item { object, key, dst });
        dst
    }

    /// Parameter cells precede their delayed evaluators. Keep every
    /// captured operand until the solver has a precise evaluator object.
    fn parameters(&mut self, parameters: &[NodeId]) -> Vec<u32> {
        let tree = self.tree;
        let mut values = Vec::with_capacity(parameters.len());
        for &parameter in parameters {
            let node = tree.node(parameter);
            let name = match node {
                Node::TypeVar { name, .. }
                | Node::TypeVarTuple { name, .. }
                | Node::ParamSpec { name, .. } => name,
                _ => unreachable!("type parameter"),
            };
            let spelling = self.constant(Scalar::Str(name.as_ref().into()));
            let kind = self.constant(Scalar::Str(node.kind().as_str().into()));
            let value = self.construct(SyntaxMember::Parameter, &[spelling, kind]);
            self.write(parameter, name, value);
            values.push(value);
        }
        for (&parameter, &value) in parameters.iter().zip(&values) {
            let parts = self.children(tree.node(parameter));
            if !parts.is_empty() {
                let evaluator = self.unmodelled(&parts);
                self.construct(
                    SyntaxMember::Evaluators,
                    &[value, evaluator, evaluator, evaluator],
                );
            }
        }
        values
    }

    /// A reader of the annotations gets the value from unseen code.
    fn annotation(&mut self, annotation: NodeId) {
        let value = self.expression(annotation);
        self.unmodelled(&[value]);
    }

    /// The values of the children of a node without a rule.
    fn children(&mut self, node: &Node) -> Vec<u32> {
        let mut nodes = Vec::new();
        node.for_each_child(|child| nodes.push(child));
        self.expressions(nodes)
    }

    fn slot(&mut self, object: u32, name: &str, rows: &[u32]) -> u32 {
        let rows: Vec<Argument> = rows.iter().map(|&row| (Pass::Positional, row)).collect();
        let arguments = self.arguments(&rows);
        let name = self.names.id(name);
        let dst = self.value();
        self.emit(Op::Slot {
            object,
            name,
            arguments,
            dst,
        });
        dst
    }

    fn call(&mut self, callee: u32, rows: &[Argument]) -> u32 {
        let arguments = self.arguments(rows);
        let dst = self.value();
        self.emit(Op::Call {
            callee,
            arguments,
            dst,
        });
        dst
    }

    /// String literal keys cannot run user code. Replacements retain the
    /// first insertion position and the last value. Evaluate every value
    /// in source order, including ones that will be overwritten.
    fn literal_fields(
        &mut self,
        keys: &[Option<NodeId>],
        values: &[NodeId],
    ) -> Option<indexmap::IndexMap<&'a str, (NodeId, u32)>> {
        let tree = self.tree;
        let spelling = |key: Option<NodeId>| match tree.node(key?) {
            Node::Constant { value } => value.as_str(),
            _ => None,
        };
        if !keys.iter().all(|&key| spelling(key).is_some()) {
            return None;
        }
        let mut fields = indexmap::IndexMap::with_capacity(keys.len());
        for (&key, &item) in keys.iter().zip(values) {
            let name = spelling(key).expect("literal field");
            fields.insert(name, (key.expect("literal key"), self.expression(item)));
        }
        Some(fields)
    }

    /// Preserve positions and literal keywords of fixed-size argument
    /// displays before container flow joins their contents. A spread
    /// inside a display runs its own protocol at its own source site.
    fn passed(&mut self, args: &[NodeId], keywords: &[NodeId]) -> Vec<Argument> {
        let mut rows = Vec::with_capacity(args.len() + keywords.len());
        for &argument in args {
            let Node::Starred { value, .. } = self.tree.node(argument) else {
                rows.push((Pass::Positional, self.expression(argument)));
                continue;
            };
            // Preflight syntax only. An opaque inner spread must run at
            // its own site, before the call expands the outer container.
            if let Some(elts) = Positionals::display(self.tree, *value)
                && Positionals::new(self.tree, elts).all(|s| matches!(s, Segment::One(_)))
            {
                for item in Positionals::new(self.tree, elts) {
                    rows.push((Pass::Positional, self.expression(item.node())));
                }
            } else {
                rows.push((Pass::Star, self.expression(*value)));
            }
        }
        let tree = self.tree;
        for &keyword in keywords {
            let Node::Keyword { arg, value } = tree.node(keyword) else {
                continue;
            };
            if let Some(name) = arg {
                rows.push((Pass::Keyword(self.names.id(name)), self.expression(*value)));
                continue;
            }
            if let Node::Dict { keys, values } = tree.node(*value)
                && let Some(fields) = self.literal_fields(keys, values)
            {
                rows.extend(
                    fields
                        .into_iter()
                        .map(|(key, (_, value))| (Pass::Keyword(self.names.id(key)), value)),
                );
            } else {
                rows.push((Pass::Mapping, self.expression(*value)));
            }
        }
        rows
    }

    fn test(&mut self, src: u32) -> (u32, u32) {
        let (then, other) = (self.new_region(), self.new_region());
        self.emit(Op::Test { src, then, other });
        (then, other)
    }

    /// Emit a suite. Return whether control cannot reach its end.
    fn suite(&mut self, body: &[NodeId]) -> bool {
        let (region, at) = (self.region, self.at);
        let left = body.iter().any(|&statement| {
            self.at = statement;
            self.statement(statement)
        });
        (self.region, self.at) = (region, at);
        left
    }

    /// Emit a statement. It may leave `region` narrowed for the statements
    /// after it, when one arm of a branch leaves the suite.
    fn statement(&mut self, node: NodeId) -> bool {
        let tree = self.tree;
        match tree.node(node) {
            Node::FunctionDef {
                name,
                args,
                body,
                decorator_list,
                type_params,
                ..
            } => {
                let decorators: Vec<u32> =
                    decorator_list.iter().map(|&d| self.expression(d)).collect();
                self.parameters(type_params);
                let mut value = self.definition(node, name, *args, Ok(body));
                for &decorator in decorators.iter().rev() {
                    value = self.call(decorator, &[(Pass::Positional, value)]);
                }
                self.write(node, name, value);
            }
            Node::ClassDef {
                name,
                bases,
                keywords,
                body,
                decorator_list,
                type_params,
            } => {
                let decorators: Vec<u32> =
                    decorator_list.iter().map(|&d| self.expression(d)).collect();
                let mut params = self.parameters(type_params);
                let generic = if params.is_empty() {
                    None
                } else {
                    let generic = self.syntax_member(SyntaxMember::Generic);
                    for (&param, value) in type_params.iter().zip(&mut params) {
                        if matches!(tree.node(param), Node::TypeVarTuple { .. }) {
                            let unpack = self.syntax_member(SyntaxMember::Unpack);
                            *value = self.item(unpack, *value);
                        }
                    }
                    let arguments = self.container("tuple", &params);
                    Some(self.item(generic, arguments))
                };
                let mut value = self.class_statement(node, name, bases, keywords, body, generic);
                for &decorator in decorators.iter().rev() {
                    value = self.call(decorator, &[(Pass::Positional, value)]);
                }
                self.write(node, name, value);
            }
            Node::Return { value } => {
                let src = match value {
                    Some(value) => self.expression(*value),
                    None => self.constant(Scalar::None),
                };
                if let Some((result, _)) = self.function {
                    self.copy(src, result);
                }
                return true;
            }
            Node::Delete { targets } => {
                for &target in targets {
                    self.delete(target);
                }
            }
            Node::Assign { targets, value, .. } => {
                let src = self.expression(*value);
                for &target in targets {
                    self.assign(target, src);
                }
            }
            Node::TypeAlias {
                name,
                type_params,
                value,
            } => {
                let params = self.parameters(type_params);
                let tuple = self.container("tuple", &params);
                let value = self.expression(*value);
                let evaluator = self.unmodelled(&[value]);
                let simple = match tree.node(*name) {
                    Node::Name { id, .. } => self.constant(Scalar::Str(id.as_ref().into())),
                    _ => self.open(),
                };
                let module = self.open();
                let qualname = self.open();
                let alias = self.construct(
                    SyntaxMember::Alias,
                    &[simple, evaluator, tuple, module, qualname],
                );
                self.assign(*name, alias);
            }
            Node::AugAssign { target, value, .. } => {
                let left = self.expression(*target);
                let right = self.expression(*value);
                let dst = self.binary(left, node, right, true);
                self.assign(*target, dst);
            }
            Node::AnnAssign {
                target,
                annotation,
                value,
                ..
            } => {
                if let Some(value) = value {
                    let src = self.expression(*value);
                    self.assign(*target, src);
                }
                if self.function.is_none() && !self.tree.future_annotations() {
                    let region = self.annotations;
                    self.within(region, |this| this.annotation(*annotation));
                }
            }
            Node::For {
                target,
                iter,
                body,
                orelse,
                is_async,
            } => {
                let src = self.expression(*iter);
                let dst = self.iterate(src, *is_async);
                self.assign(*target, dst);
                self.suite(body);
                self.suite(orelse);
            }
            Node::While { test, body, orelse } => {
                let src = self.expression(*test);
                let (then, other) = self.test(src);
                self.within(then, |this| this.suite(body));
                self.within(other, |this| this.suite(orelse));
            }
            Node::If { test, body, orelse } => {
                let src = self.expression(*test);
                let (then, other) = self.test(src);
                let left = self.within(then, |this| this.suite(body));
                let right = self.within(other, |this| this.suite(orelse));
                match (left, right) {
                    (true, true) => return true,
                    (true, false) => self.region = other,
                    (false, true) => self.region = then,
                    (false, false) => {}
                }
            }
            Node::With {
                items,
                body,
                is_async,
            } => {
                for &item in items {
                    if let Node::WithItem {
                        context_expr,
                        optional_vars,
                    } = tree.node(item)
                    {
                        let manager = self.expression(*context_expr);
                        let (enter, exit) = if *is_async {
                            ("__aenter__", "__aexit__")
                        } else {
                            ("__enter__", "__exit__")
                        };
                        let mut entered = self.slot(manager, enter, &[]);
                        if *is_async {
                            entered = self.await_(entered);
                        }
                        if let Some(target) = optional_vars {
                            self.assign(*target, entered);
                        }
                        let caught = self.value();
                        self.emit(Op::Caught { dst: caught });
                        let none = self.constant(Scalar::None);
                        self.copy(none, caught);
                        let left = self.slot(manager, exit, &[caught, caught, caught]);
                        let src = if *is_async { self.await_(left) } else { left };
                        self.test(src);
                    }
                }
                self.suite(body);
            }
            Node::Match { subject, cases } => {
                let subject = self.expression(*subject);
                for &case in cases {
                    if let Node::MatchCase {
                        pattern,
                        guard,
                        body,
                    } = tree.node(case)
                    {
                        self.pattern(*pattern, subject);
                        let region = match guard {
                            Some(guard) => {
                                let src = self.expression(*guard);
                                self.test(src).0
                            }
                            None => self.region,
                        };
                        self.within(region, |this| this.suite(body));
                    }
                }
            }
            Node::Raise { exc, cause } => {
                for &value in exc.iter().chain(cause) {
                    let src = self.expression(value);
                    self.emit(Op::Raise { src });
                }
                return true;
            }
            Node::Try {
                body,
                handlers,
                orelse,
                finalbody,
                ..
            } => {
                self.suite(body);
                for &handler in handlers {
                    if let Node::ExceptHandler { type_, name, body } = tree.node(handler) {
                        self.at = handler;
                        if let Some(type_) = type_ {
                            // The match reads the bases; it calls nothing.
                            self.expression(*type_);
                        }
                        if let Some(name) = name {
                            let caught = self.value();
                            self.emit(Op::Caught { dst: caught });
                            self.write(handler, name, caught);
                        }
                        self.suite(body);
                    }
                }
                self.suite(orelse);
                return self.suite(finalbody);
            }
            Node::Assert { test, msg } => {
                let src = self.expression(*test);
                let (_, other) = self.test(src);
                if let Some(msg) = msg {
                    self.within(other, |this| this.expression(*msg));
                }
            }
            Node::Import { names, is_lazy } => {
                for &alias in names {
                    if let Node::Alias { name, asname } = tree.node(alias) {
                        let id = self.names.id(name);
                        if *is_lazy {
                            let binding = self.names.id(tree.import_binding(alias));
                            self.emit(Op::ImportLazy {
                                binding,
                                name: id,
                                level: 0,
                                member: NONE,
                                leaf: asname.is_some(),
                            });
                            continue;
                        }
                        let dst = self.value();
                        self.emit(Op::Import {
                            name: id,
                            level: 0,
                            leaf: asname.is_some(),
                            dst,
                        });
                        self.write(alias, tree.import_binding(alias), dst);
                    }
                }
            }
            Node::ImportFrom {
                module,
                names,
                level,
                is_lazy,
            } => {
                let provider = CompilerImport::of(tree.node(node));
                let name = self.names.id(module.as_deref().unwrap_or(""));
                for &alias in names {
                    let Node::Alias { name: member, .. } = tree.node(alias) else {
                        continue;
                    };
                    if &**member == "*" {
                        self.emit(Op::ImportStar {
                            name,
                            level: *level,
                        });
                        continue;
                    }
                    if *is_lazy {
                        let member = self.names.id(member);
                        let binding = self.names.id(tree.import_binding(alias));
                        self.emit(Op::ImportLazy {
                            binding,
                            name,
                            level: *level,
                            member,
                            leaf: true,
                        });
                        continue;
                    }
                    let source = match provider {
                        Some(provider) => match provider.callable(member) {
                            Some(binding) => FromSource::Native(self.names.id(binding.symbol)),
                            None => FromSource::Inert,
                        },
                        None => FromSource::Registry {
                            name,
                            level: *level,
                            member: self.names.id(member),
                        },
                    };
                    let dst = self.value();
                    self.emit(Op::ImportFrom { source, dst });
                    self.write(alias, tree.import_binding(alias), dst);
                }
            }
            Node::Expr { value } => {
                self.expression(*value);
            }
            Node::Break | Node::Continue => return true,
            Node::Pass | Node::Global { .. } | Node::Nonlocal { .. } => {}
            other => {
                let parts = self.children(other);
                self.unmodelled(&parts);
            }
        }
        false
    }

    fn delete(&mut self, target: NodeId) {
        match self.tree.node(target) {
            Node::Attribute { value, attr, .. } => {
                let object = self.expression(*value);
                let name = self.names.id(attr);
                self.emit(Op::DeleteAttribute { object, name });
                let key = self.any();
                self.slot(object, "__delattr__", &[key]);
            }
            Node::Subscript { value, slice, .. } => {
                let object = self.expression(*value);
                let key = self.expression(*slice);
                self.emit(Op::DeleteItem { object, key });
            }
            Node::Tuple { elts, .. } | Node::List { elts, .. } => {
                for &element in elts {
                    self.delete(element);
                }
            }
            // A read of the name can now miss, and each read already
            // continues to the next place.
            Node::Name { .. } => {}
            other => {
                let parts = self.children(other);
                self.unmodelled(&parts);
            }
        }
    }

    fn pattern(&mut self, pattern: NodeId, subject: u32) {
        let tree = self.tree;
        match tree.node(pattern) {
            Node::MatchValue { value } => {
                let value = self.expression(*value);
                self.compared(subject, CmpOp::Eq, value);
            }
            Node::MatchSingleton { value } => {
                let value = self.literal(value.scalar());
                self.compared(subject, CmpOp::Is, value);
            }
            Node::MatchSequence { patterns } => {
                self.slot(subject, "__len__", &[]);
                let key = self.any();
                let part = self.value();
                self.emit(Op::Item {
                    object: subject,
                    key,
                    dst: part,
                });
                let rest = self.iterate(subject, false);
                self.copy(rest, part);
                for &inner in patterns {
                    self.pattern(inner, part);
                }
            }
            Node::MatchMapping {
                keys,
                patterns,
                rest,
            } => {
                let keys = self.expressions(keys.iter().copied());
                let part = self.unmodelled(&[&keys[..], &[subject]].concat());
                for key in keys {
                    self.emit(Op::Item {
                        object: subject,
                        key,
                        dst: part,
                    });
                }
                for &inner in patterns {
                    self.pattern(inner, part);
                }
                if let Some(rest) = rest {
                    let packed = self.container("dict", &[part]);
                    self.write(pattern, rest, packed);
                }
            }
            Node::MatchClass {
                cls,
                patterns,
                kwd_attrs,
                kwd_patterns,
            } => {
                let class = self.expression(*cls);
                // `isinstance`, then the attributes that `__match_args__` names.
                let part = self.unmodelled(&[class, subject]);
                for &inner in patterns {
                    self.pattern(inner, part);
                }
                for (attr, &inner) in kwd_attrs.iter().zip(kwd_patterns) {
                    let name = self.names.id(attr);
                    let dst = self.value();
                    self.emit(Op::Attribute {
                        object: subject,
                        name,
                        dst,
                    });
                    self.pattern(inner, dst);
                }
            }
            Node::MatchStar { name } => {
                if let Some(name) = name {
                    let packed = self.container("list", &[subject]);
                    self.write(pattern, name, packed);
                }
            }
            Node::MatchAs {
                pattern: child,
                name,
            } => {
                if let Some(inner) = child {
                    self.pattern(*inner, subject);
                }
                if let Some(name) = name {
                    self.write(pattern, name, subject);
                }
            }
            Node::MatchOr { patterns } => {
                for &inner in patterns {
                    self.pattern(inner, subject);
                }
            }
            other => {
                let parts = self.children(other);
                self.unmodelled(&[&parts[..], &[subject]].concat());
            }
        }
    }

    /// Enter the scope of `node`, run `body`, and come back.
    fn scoped<T>(&mut self, node: NodeId, body: impl FnOnce(&mut Self) -> T) -> T {
        let scope = self.scopes.scope_of(node).unwrap_or(self.scope);
        let saved = std::mem::replace(&mut self.scope, scope);
        self.out.frames[self.frame as usize].scopes.push(scope);
        let out = body(self);
        self.scope = saved;
        out
    }

    fn definition(
        &mut self,
        node: NodeId,
        name: &str,
        arguments: NodeId,
        body: Result<&[NodeId], NodeId>,
    ) -> u32 {
        let tree = self.tree;
        let Node::Arguments {
            posonlyargs,
            args,
            vararg,
            kwonlyargs,
            kw_defaults,
            kwarg,
            defaults,
        } = tree.node(arguments)
        else {
            return self.open();
        };
        let scope = self.scopes.scope_of(node).unwrap_or(self.scope);
        let mut default_values: Vec<(NodeId, u32)> = Vec::new();
        let positional: Vec<NodeId> = posonlyargs.iter().chain(args).copied().collect();
        let first = positional.len() - defaults.len().min(positional.len());
        for (&parameter, &default) in positional[first..].iter().zip(defaults) {
            default_values.push((parameter, self.expression(default)));
        }
        for (&parameter, default) in kwonlyargs.iter().zip(kw_defaults) {
            if let Some(default) = default {
                default_values.push((parameter, self.expression(*default)));
            }
        }
        let parameter = |this: &mut Self, node: NodeId| {
            let Node::Arg { arg, .. } = tree.node(node) else {
                return (NONE, NONE);
            };
            let name = this.names.id(arg);
            let value = match this.scopes.symbols().binding_id(node) {
                Some(binding) => this.local(binding, scope, name),
                None => this.unmodelled(&[]),
            };
            (name, value)
        };
        let parameters: Vec<(u32, u32)> = positional
            .iter()
            .chain(kwonlyargs)
            .map(|&node| parameter(self, node))
            .collect();
        let defaults = default_values
            .into_iter()
            .map(|(node, value)| (parameter(self, node).1, value))
            .collect();
        let tuple = self.names.id("tuple");
        let dict = self.names.id("dict");
        let star = match vararg {
            Some(node) => (parameter(self, *node).1, self.site(Site::Args(tuple))),
            None => (NONE, NONE),
        };
        let mapping = match kwarg {
            Some(node) => (
                parameter(self, *node).1,
                self.site(Site::Kwargs(dict, self.out.functions.len() as u32)),
            ),
            None => (NONE, NONE),
        };
        let result = self.value();
        let suspends = matches!(tree.node(node), Node::FunctionDef { is_async: true, .. })
            || self.yields(body);
        let generator = if suspends {
            let kind = self.names.id("generator");
            self.site(Site::Container(kind, Run::default()))
        } else {
            NONE
        };
        let region = self.new_region();
        let annotations = self.new_region();
        let name = self.names.id(name);
        let index = self.out.functions.len() as u32;
        self.out.functions.push(Function {
            node,
            name,
            parameters,
            positional_only: posonlyargs.len() as u32,
            positional: positional.len() as u32,
            star,
            mapping,
            defaults,
            result,
            return_path: Run::default(),
            generator,
            region,
            annotations,
            module_level: self.scope == ScopeId::MODULE,
            frame: self.out.frames.len() as u32,
        });
        let frame = self.push_frame(NONE, index);
        let object = self.site(Site::Function(index));
        let dst = self.value();
        self.emit(Op::Object { dst, object });
        if !tree.future_annotations() {
            self.within(annotations, |this| {
                for annotation in lexical::function_annotations(tree, node) {
                    this.annotation(annotation);
                }
            });
        }
        let class = std::mem::replace(&mut self.class, NONE);
        let function = self.function.replace((result, generator));
        self.within(region, |this| {
            this.scoped(node, |this| match body {
                Ok(body) => {
                    if !this.suite(body) {
                        let none = this.constant(Scalar::None);
                        this.copy(none, result);
                    }
                }
                Err(expression) => {
                    let value = this.expression(expression);
                    this.copy(value, result);
                }
            });
        });
        self.function = function;
        self.class = class;
        self.frame = frame;
        dst
    }

    /// Enter the frame of a class body or a function; give the old one.
    fn push_frame(&mut self, class: u32, function: u32) -> u32 {
        let outer = &self.out.frames[self.frame as usize];
        let scopes = if outer.function == NONE && self.scope == ScopeId::MODULE {
            Vec::new()
        } else {
            outer.scopes.clone()
        };
        let class_cell = if function == NONE {
            NONE
        } else if outer.class == NONE {
            outer.class_cell
        } else {
            self.class_cell
        };
        self.out.frames.push(LexicalFrame {
            class,
            function: if function == NONE {
                outer.function
            } else {
                function
            },
            class_cell,
            scopes,
            locals: Vec::new(),
        });
        let frame = self.out.frames.len() as u32 - 1;
        std::mem::replace(&mut self.frame, frame)
    }

    fn yields(&self, body: Result<&[NodeId], NodeId>) -> bool {
        let mut pending: Vec<NodeId> = match body {
            Ok(body) => body.to_vec(),
            Err(expression) => vec![expression],
        };
        while let Some(node) = pending.pop() {
            match self.tree.node(node) {
                Node::Yield { .. } | Node::YieldFrom { .. } => return true,
                Node::ClassDef { .. }
                | Node::Lambda { .. }
                | Node::FunctionDef { .. }
                | Node::GeneratorExp { .. } => {}
                inner => inner.for_each_child(|child| pending.push(child)),
            }
        }
        false
    }

    /// No function or loop has the statement in it.
    fn runs_once(&self, node: NodeId) -> bool {
        let mut at = self.tree.parent(node);
        while let Some(outer) = at {
            if matches!(
                self.tree.node(outer),
                Node::FunctionDef { .. } | Node::For { .. } | Node::While { .. }
            ) {
                return false;
            }
            at = self.tree.parent(outer);
        }
        true
    }

    fn class_statement(
        &mut self,
        node: NodeId,
        name: &str,
        bases: &[NodeId],
        keywords: &[NodeId],
        body: &[NodeId],
        generic: Option<u32>,
    ) -> u32 {
        let mut base_rows = self.passed(bases, &[]);
        if let Some(base) = generic {
            base_rows.push((Pass::Positional, base));
        }
        let bases = self.arguments(&base_rows);
        let keyword_rows = self.passed(&[], keywords);
        let keywords = self.arguments(&keyword_rows);
        let name = self.names.id(name);
        let index = self.out.classes.len() as u32;
        let object = self.site(Site::Class(index));
        let scope = self.scopes.scope_of(node).unwrap_or(self.scope);
        let class_cell = self.names.id("__class__");
        let symbols = self.scopes.symbols();
        let cell = match symbols
            .block_for(node, false)
            .and_then(|block| symbols.class_object_binding(block))
        {
            Some(binding) => self.local(binding, scope, class_cell),
            None => self.value(),
        };
        let result = self.value();
        let definite = self.definite(scope, body);
        let annotations = self.new_region();
        let title = self.tree.definition_name(node).unwrap_or_default();
        let title = self.names.id(title);
        self.out.classes.push(Class {
            node,
            name,
            title,
            once: self.runs_once(node),
            bases,
            keywords,
            result,
            definite,
            cell,
            annotations,
        });
        let annotations = std::mem::replace(&mut self.annotations, annotations);
        let class = std::mem::replace(&mut self.class, object);
        let function = self.function.take();
        let frame = self.push_frame(object, NONE);
        let outer_cell = std::mem::replace(&mut self.class_cell, cell);
        self.scoped(node, |this| {
            this.implicit_stores(node, body);
            this.suite(body)
        });
        self.class_cell = outer_cell;
        self.annotations = annotations;
        self.frame = frame;
        self.function = function;
        self.class = class;
        self.emit(Op::Object {
            dst: result,
            object,
        });
        result
    }

    /// The names a class body binds on every run and does not clear.
    fn definite(&mut self, scope: ScopeId, body: &[NodeId]) -> Vec<u32> {
        let tree = self.tree;
        let cleared: Vec<&str> = self
            .scopes
            .scope(scope)
            .declarations
            .clears
            .iter()
            .filter_map(|&node| match tree.node(node) {
                Node::Name { id, .. } => Some(&**id),
                Node::ExceptHandler { name, .. } => name.as_deref(),
                _ => None,
            })
            .collect();
        let mut out = Vec::new();
        for &statement in body {
            let mut bind = |site: NodeId, name: &str| {
                if matches!(self.scopes.resolve(site), Storage::ClassNamespace)
                    && !cleared.contains(&name)
                {
                    out.push(self.names.id(name));
                }
            };
            match tree.node(statement) {
                Node::FunctionDef { name, .. } | Node::ClassDef { name, .. } => {
                    bind(statement, name)
                }
                Node::Assign { targets, .. } => {
                    for &target in targets {
                        if let Node::Name { id, .. } = tree.node(target) {
                            bind(target, id);
                        }
                    }
                }
                _ => {}
            }
        }
        out
    }

    fn binary(&mut self, left: u32, node: NodeId, right: u32, in_place: bool) -> u32 {
        use ruff_python_ast::Operator as O;
        let op = match self.tree.node(node) {
            Node::BinOp { op, .. } | Node::AugAssign { op, .. } => *op,
            _ => O::Add,
        };
        let stem = match op {
            O::Add => "add",
            O::Sub => "sub",
            O::Mult => "mul",
            O::MatMult => "matmul",
            O::Div => "truediv",
            O::Mod => "mod",
            O::Pow => "pow",
            O::LShift => "lshift",
            O::RShift => "rshift",
            O::BitOr => "or",
            O::BitXor => "xor",
            O::BitAnd => "and",
            O::FloorDiv => "floordiv",
        };
        let forward = self.names.id(&format!("__{stem}__"));
        let reflected = self.names.id(&format!("__r{stem}__"));
        let in_place = if in_place {
            self.names.id(&format!("__i{stem}__"))
        } else {
            NONE
        };
        let dst = self.value();
        self.emit(Op::Binary {
            operator: Operator::Arithmetic {
                forward,
                reflected,
                in_place,
            },
            left,
            right,
            dst,
        });
        dst
    }

    fn compared(&mut self, left: u32, op: CmpOp, right: u32) -> u32 {
        use CompareOrder as C;
        let (order, forward, reflected) = match op {
            CmpOp::Is | CmpOp::IsNot => {
                let dst = self.value();
                let negated = op == CmpOp::IsNot;
                self.emit(Op::Binary {
                    operator: Operator::Is { negated },
                    left,
                    right,
                    dst,
                });
                return dst;
            }
            CmpOp::In | CmpOp::NotIn => {
                // The slot of a table or a sequence compares its elements.
                self.slot(right, "__contains__", &[left]);
                let part = self.iterate(right, false);
                self.slot(part, "__eq__", &[left]);
                self.slot(left, "__eq__", &[part]);
                self.slot(left, "__hash__", &[]);
                return self.any();
            }
            CmpOp::Eq => (C::Equal, "__eq__", "__eq__"),
            CmpOp::NotEq => {
                // The default `__ne__` calls `__eq__`.
                self.slot(left, "__eq__", &[right]);
                self.slot(right, "__eq__", &[left]);
                (C::NotEqual, "__ne__", "__ne__")
            }
            CmpOp::Lt => (C::Less, "__lt__", "__gt__"),
            CmpOp::LtE => (C::LessEqual, "__le__", "__ge__"),
            CmpOp::Gt => (C::Greater, "__gt__", "__lt__"),
            CmpOp::GtE => (C::GreaterEqual, "__ge__", "__le__"),
        };
        let forward = self.names.id(forward);
        let reflected = self.names.id(reflected);
        let dst = self.value();
        self.emit(Op::Binary {
            operator: Operator::Compare {
                order,
                forward,
                reflected,
            },
            left,
            right,
            dst,
        });
        dst
    }

    fn comprehension(
        &mut self,
        node: NodeId,
        kind: &str,
        parts: &[NodeId],
        generators: &[NodeId],
    ) -> u32 {
        let tree = self.tree;
        let object = {
            let kind = self.names.id(kind);
            self.site(Site::Container(kind, Run::default()))
        };
        let result = self.value();
        self.emit(Op::Object {
            dst: result,
            object,
        });
        let outer = self.scope;
        let saved = self.region;
        self.scoped(node, |this| {
            for (index, &generator) in generators.iter().enumerate() {
                let Node::Comprehension {
                    target,
                    iter,
                    ifs,
                    is_async,
                } = tree.node(generator)
                else {
                    continue;
                };
                // The first iterable runs in the enclosing scope.
                let inner = this.scope;
                if index == 0 {
                    this.scope = outer;
                }
                let src = this.expression(*iter);
                this.scope = inner;
                let dst = this.iterate(src, *is_async);
                this.assign(*target, dst);
                for &test in ifs {
                    let src = this.expression(test);
                    this.region = this.test(src).0;
                }
            }
            for (index, &part) in parts.iter().enumerate() {
                let src = this.expression(part);
                if index == 0 && matches!(kind, "set" | "dict") {
                    this.hashed(&[src], result);
                }
                let key = this.any();
                this.emit(Op::SetItem {
                    object: result,
                    key,
                    src,
                });
            }
        });
        self.region = saved;
        result
    }

    fn expressions(&mut self, nodes: impl IntoIterator<Item = NodeId>) -> Vec<u32> {
        nodes
            .into_iter()
            .map(|node| self.expression(node))
            .collect()
    }

    fn formatted(
        &mut self,
        src: u32,
        conversion: ConversionFlag,
        fragments: Option<[u32; 2]>,
    ) -> u32 {
        let dst = self.value();
        self.emit(Op::Format {
            src,
            fragments,
            conversion,
            dst,
        });
        dst
    }

    /// Classify before emitting effects. Several flowing fields would
    /// require a relation between their values, not a Cartesian product.
    fn joined_string(&mut self, parts: &[NodeId]) -> u32 {
        let mut prefix = PythonString::new();
        let mut suffix = PythonString::new();
        let mut field = None;
        for &part in parts {
            match self.tree.node(part) {
                Node::FormattedValue {
                    value,
                    conversion,
                    format_spec: None,
                } if field.is_none() => {
                    field = Some((part, *value, *conversion));
                    continue;
                }
                Node::Constant { value } => {
                    if let Some(Scalar::Str(text)) = value.scalar() {
                        let fragment = if field.is_none() {
                            &mut prefix
                        } else {
                            &mut suffix
                        };
                        fragment.push_python_string(&text);
                        continue;
                    }
                }
                _ => {}
            }
            for &part in parts {
                self.expression(part);
            }
            return self.any();
        }
        let Some((part, value, conversion)) = field else {
            return self.constant(Scalar::Str(prefix));
        };
        let saved = std::mem::replace(&mut self.at, part);
        let src = self.expression(value);
        let prefix = self.scalar(Scalar::Str(prefix));
        let suffix = self.scalar(Scalar::Str(suffix));
        let dst = self.formatted(src, conversion, Some([prefix, suffix]));
        self.at = saved;
        dst
    }

    fn materialize(&mut self, operand: Operand) -> u32 {
        match operand {
            Operand::Emitted(value) => value,
            Operand::Literal(node, scalar) => {
                let saved = std::mem::replace(&mut self.at, node);
                let value = self.constant(scalar);
                self.at = saved;
                value
            }
        }
    }

    fn expression(&mut self, node: NodeId) -> u32 {
        let operand = self.operand(node);
        self.materialize(operand)
    }

    fn operand(&mut self, node: NodeId) -> Operand {
        let tree = self.tree;
        let saved = std::mem::replace(&mut self.at, node);
        let value = match tree.node(node) {
            Node::Constant { value } => {
                if let Some(value) = value.scalar() {
                    self.at = saved;
                    return Operand::Literal(node, value);
                }
                self.any()
            }
            Node::BoolOp { op, values } => {
                let dst = self.value();
                let region = self.region;
                for (index, &operand) in values.iter().enumerate() {
                    let src = self.expression(operand);
                    self.copy(src, dst);
                    if index + 1 < values.len() {
                        let (then, other) = self.test(src);
                        self.region = match op {
                            ruff_python_ast::BoolOp::And => then,
                            ruff_python_ast::BoolOp::Or => other,
                        };
                    }
                }
                self.region = region;
                dst
            }
            Node::NamedExpr { target, value } => {
                let src = self.expression(*value);
                self.assign(*target, src);
                src
            }
            Node::BinOp { left, op, right } => {
                let left = self.operand(*left);
                let right = self.operand(*right);
                if *op == ruff_python_ast::Operator::Add
                    && let (Operand::Literal(_, a), Operand::Literal(_, b)) = (&left, &right)
                    && let Some(result) = a.fold_add(b)
                {
                    self.at = saved;
                    return Operand::Literal(node, result);
                }
                let left = self.materialize(left);
                let right = self.materialize(right);
                self.binary(left, node, right, false)
            }
            Node::UnaryOp { op, operand } => {
                let input = self.operand(*operand);
                if let Operand::Literal(_, scalar) = &input
                    && let Some(result) = scalar.fold_unary(*op)
                {
                    self.at = saved;
                    return Operand::Literal(node, result);
                }
                let src = self.materialize(input);
                match op {
                    UnaryOp::Not => {
                        let dst = self.value();
                        let (then, other) = self.test(src);
                        for (region, truth) in [(then, false), (other, true)] {
                            self.within(region, |this| {
                                let value = this.constant(Scalar::Bool(truth));
                                this.copy(value, dst);
                            });
                        }
                        dst
                    }
                    UnaryOp::Invert => self.slot(src, "__invert__", &[]),
                    UnaryOp::UAdd => self.slot(src, "__pos__", &[]),
                    UnaryOp::USub => self.slot(src, "__neg__", &[]),
                }
            }
            Node::Lambda { args, body } => self.definition(node, "<lambda>", *args, Err(*body)),
            Node::IfExp { test, body, orelse } => {
                let src = self.expression(*test);
                let (then, other) = self.test(src);
                let dst = self.value();
                for (region, arm) in [(then, *body), (other, *orelse)] {
                    self.within(region, |this| {
                        let value = this.expression(arm);
                        this.copy(value, dst);
                    });
                }
                dst
            }
            Node::Dict { keys, values } => {
                let (mut parts, mut hashed) = (Vec::new(), Vec::new());
                if let Some(fields) = self.literal_fields(keys, values) {
                    for (key, value) in fields.into_values() {
                        let key = self.expression(key);
                        hashed.push(key);
                        parts.extend([key, value]);
                    }
                } else {
                    for (key, &value) in keys.iter().zip(values) {
                        let value = self.expression(value);
                        match key {
                            Some(key) => {
                                let key = self.expression(*key);
                                hashed.push(key);
                                parts.push(key);
                                parts.push(value);
                            }
                            None => {
                                let dst = self.value();
                                self.emit(Op::Contents { src: value, dst });
                                self.emit(Op::Iterate { src: value, dst });
                                parts.push(dst);
                            }
                        }
                    }
                }
                let table = if keys.iter().all(Option::is_some) {
                    self.allocate_container("dict", &parts, Site::Pairs)
                } else {
                    self.container("dict", &parts)
                };
                self.hashed(&hashed, table);
                table
            }
            Node::Set { elts } => {
                let parts = self.expressions(elts.iter().copied());
                let table = self.container("set", &parts);
                self.hashed(&parts, table);
                table
            }
            Node::List { elts, .. } => self.display(Display::List, elts),
            Node::Tuple { elts, .. } => self.display(Display::Tuple, elts),
            Node::ListComp { elt, generators } => {
                self.comprehension(node, "list", &[*elt], generators)
            }
            Node::SetComp { elt, generators } => {
                self.comprehension(node, "set", &[*elt], generators)
            }
            Node::DictComp {
                key,
                value,
                generators,
            } => {
                let parts: Vec<NodeId> = std::iter::once(*key).chain(*value).collect();
                self.comprehension(node, "dict", &parts, generators)
            }
            Node::GeneratorExp { elt, generators } => {
                self.comprehension(node, "generator", &[*elt], generators)
            }
            Node::Await { value } => {
                let src = self.expression(*value);
                self.await_(src)
            }
            Node::Yield { value } => {
                let src = match value {
                    Some(value) => self.expression(*value),
                    None => self.constant(Scalar::None),
                };
                if let Some((result, _)) = self.function {
                    self.copy(src, result);
                }
                self.open()
            }
            Node::YieldFrom { value } => {
                let src = self.expression(*value);
                let dst = self.value();
                self.emit(Op::Iterate { src, dst });
                if let Some((result, _)) = self.function {
                    self.copy(dst, result);
                }
                dst
            }
            Node::Compare {
                left,
                ops,
                comparators,
            } => {
                let mut left = self.expression(*left);
                let dst = self.value();
                let region = self.region;
                for (index, (&op, &right)) in ops.iter().zip(comparators).enumerate() {
                    if index > 0 {
                        self.region = self.test(dst).0;
                    }
                    let right = self.expression(right);
                    let value = self.compared(left, op, right);
                    self.copy(value, dst);
                    left = right;
                }
                self.region = region;
                dst
            }
            Node::Call {
                func,
                args,
                keywords,
            } => {
                let callee = self.expression(*func);
                let rows = self.passed(args, keywords);
                self.call(callee, &rows)
            }
            Node::FormattedValue {
                value,
                format_spec,
                conversion,
            } => {
                let value = self.expression(*value);
                if let Some(spec) = format_spec {
                    self.expression(*spec);
                }
                self.formatted(value, *conversion, None)
            }
            Node::JoinedStr { values } => self.joined_string(values),
            Node::Interpolation {
                value,
                text,
                format_spec,
                ..
            } => {
                let captured = self.expression(*value);
                let expression = self.constant(Scalar::Str(text.as_ref().into()));
                let conversion = self.any();
                let spec = match format_spec {
                    Some(node) => self.expression(*node),
                    None => self.any(),
                };
                self.construct(
                    SyntaxMember::Interpolation,
                    &[captured, expression, conversion, spec],
                )
            }
            Node::TemplateStr { values } => {
                let parts = self.expressions(values.iter().copied());
                self.construct(SyntaxMember::Template, &parts)
            }
            Node::Attribute { value, attr, .. } => {
                let object = self.expression(*value);
                let name = self.names.id(attr);
                let dst = self.value();
                self.emit(Op::Attribute { object, name, dst });
                dst
            }
            Node::Subscript { value, slice, .. } => {
                let object = self.expression(*value);
                let key = self.expression(*slice);
                self.item(object, key)
            }
            Node::Starred { value, .. } => {
                let src = self.expression(*value);
                let dst = self.value();
                self.emit(Op::Iterate { src, dst });
                dst
            }
            Node::Name { id, .. } => self.read(node, id),
            Node::Slice { lower, upper, step } => {
                let parts = self.expressions(lower.iter().chain(upper).chain(step).copied());
                self.container("slice", &parts)
            }
            other => {
                let parts = self.children(other);
                self.unmodelled(&parts)
            }
        };
        self.at = saved;
        Operand::Emitted(value)
    }

    /// A list has fixed positions at the first read only if there
    /// is no intervening use of its identity. Even another assignment
    /// target can publish or mutate it before destructuring.
    fn immediately_unpacked(&self) -> bool {
        let Some(parent) = self.tree.parent(self.at) else {
            return false;
        };
        let Node::Assign { targets, value, .. } = self.tree.node(parent) else {
            return false;
        };
        *value == self.at
            && matches!(&targets[..], [target] if matches!(
                self.tree.node(*target),
                Node::Tuple { .. } | Node::List { .. }
            ))
    }

    fn display(&mut self, kind: Display, elements: &[NodeId]) -> u32 {
        let mut parts = Vec::with_capacity(elements.len());
        let mut first_spread = None;
        for segment in Positionals::new(self.tree, elements) {
            if matches!(segment, Segment::Iterate(_)) {
                first_spread.get_or_insert(parts.len());
            }
            parts.push(self.expression(segment.node()));
        }
        match kind {
            Display::Tuple => {
                let site = match first_spread {
                    None => Site::Tuple,
                    Some(0) => Site::Container,
                    Some(_) => Site::TupleHead,
                };
                self.allocate_container("tuple", &parts, site)
            }
            Display::List if first_spread.is_none() && self.immediately_unpacked() => {
                self.allocate_container("list", &parts, Site::ImmediateList)
            }
            Display::List => self.container("list", &parts),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_cycles_require_mutual_reachability_within_one_region() {
        // Exhaust every ordering of four edges on three values, including
        // duplicate edges, self loops and candidates that are acyclic.
        for mut code in 0..9_u32.pow(4) {
            let mut ops = Vec::new();
            let mut reaches = [1_u8, 2, 4];
            for _ in 0..4 {
                let (src, dst) = (code % 3, code / 3 % 3);
                code /= 9;
                reaches[src as usize] |= 1 << dst;
                ops.push((1, 0, Tree::ROOT, Op::Copy { src, dst }));
            }
            for k in 0..3 {
                for i in 0..3 {
                    if reaches[i] & (1 << k) != 0 {
                        reaches[i] |= reaches[k];
                    }
                }
            }
            let mut extent = Extent {
                values: 3,
                ..Extent::default()
            };
            extent.index_regions(3, &ops);
            assert_eq!(extent.regions, [0, 0, 4, 4]);
            let mut merged = [0, 1, 2];
            for &(a, b) in &extent.cycles {
                assert_ne!(a, b);
                merged[b as usize] = a as usize;
            }
            for i in 0..3 {
                for j in 0..3 {
                    let mutual = reaches[i] & (1 << j) != 0 && reaches[j] & (1 << i) != 0;
                    assert_eq!(merged[i] == merged[j], mutual, "{ops:?}");
                }
            }
        }

        // Opposite copies in distinct regions do not form a cycle.
        let mut extent = Extent {
            values: 2,
            ..Extent::default()
        };
        extent.index_regions(
            4,
            &[
                (0, 0, Tree::ROOT, Op::Copy { src: 0, dst: 1 }),
                (2, 0, Tree::ROOT, Op::Copy { src: 1, dst: 0 }),
            ],
        );
        assert_eq!(extent.regions, [0, 1, 1, 2, 2]);
        assert!(extent.cycles.is_empty());
    }
}
