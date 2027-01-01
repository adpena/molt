//! The control-flow graph of one scope, in evaluation order.
//!
//! Each scope's code becomes basic blocks of [`Event`]s: name reads, writes
//! and deletes, effect points (an operation that may run Python code), and
//! nested definitions. Block terminators carry the test expression of each
//! conditional edge, so the solve can prune edges the way static truth
//! does (Wegman-Zadeck SCCP; `rsolve.core.design.md` 5.2, 5.7).
//!
//! Exceptions: inside a `try` body every event ends its block, and each such
//! block has an exceptional successor (the handler dispatch, or the
//! `finally` entry). An exceptional edge from a write or delete preserves
//! the state before the binding update. An effect can change bindings or
//! objects before it raises, so its exceptional edge carries its clobbers.
//! Outside every `try`, an exception leaves the scope (the raise exit).
//!
//! `finally` bodies are built once. Every path that enters one (fallthrough,
//! exception, `return`, `break`, `continue`) records its continuation, and the
//! body's end dispatches to all of them. That merge is sound and loses only
//! the correlation between entry path and continuation.
//!
//! `except E as e` deletes `e` on every path out of its handler. Each path has
//! its own delete, so none of them loses its state to another.

use std::collections::HashMap;

use crate::closed_world::scope::{ScopeId, ScopeKind, ScopeTree, Storage};
use crate::symbol::{LocalSymbol, LocalSymbols};
use crate::symtable::LexicalName;
use crate::tree::{Ctx, Node, NodeId, Tree};

/// A dense index of a block in one [`Cfg`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BlockId(pub u32);

impl BlockId {
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

/// Classify candidate *operands*, never the callee by spelling. Only a
/// bound import identity can use these reads. Starred arguments that need
/// runtime binding do not admit a static request.
pub(super) fn reads_import_metadata(tree: &Tree, node: NodeId) -> bool {
    use crate::catalog_generated::{ImportArgumentRole, import_callable};
    use molt_python_identity::PythonIdentity;
    match tree.node(node) {
        Node::ImportFrom { level: 1.., .. } => true,
        Node::Call { args, keywords, .. } => {
            let importer =
                import_callable(PythonIdentity::BUILTINS_IMPORT).expect("builtin import signature");
            let level = importer
                .argument_roles
                .iter()
                .position(|role| matches!(role, ImportArgumentRole::Level))
                .expect("level parameter");
            args.len() > level || keywords.iter().any(|&kw|
                matches!(tree.node(kw), Node::Keyword { arg: Some(name), .. } if name.as_ref() == importer.parameter_names[level]))
        }
        _ => false,
    }
}

/// The ordered globals read by Python's relative import protocol. No
/// per-scope name lookup or local namespace participates in these reads.
#[derive(Clone, Copy)]
pub(super) enum ImportSlot {
    Package,
    Spec,
    Name,
    Path,
}

impl ImportSlot {
    pub(super) const ALL: [Self; 4] = [Self::Package, Self::Spec, Self::Name, Self::Path];

    pub(super) const fn var(self) -> Var {
        use crate::symbol::sym;
        let symbol = match self {
            Self::Package => sym::DUNDER_PACKAGE,
            Self::Spec => sym::DUNDER_SPEC,
            Self::Name => sym::DUNDER_NAME,
            Self::Path => sym::DUNDER_PATH,
        };
        Var {
            name: LocalSymbol::from_catalog(symbol),
            storage: Storage::Global,
            isolate: None,
        }
    }
}

/// One variable of a scope: a name and where it lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Var {
    pub name: LocalSymbol,
    pub storage: Storage,
    /// The inline comprehension that owns this fast target. A captured
    /// target carries its owner in `Storage::Cell`.
    pub isolate: Option<NodeId>,
}

impl Var {
    /// Whether a callback may change this variable between two of the
    /// scope's own events (a memory location, `rsolve.core.design.md` 5.4).
    pub fn is_memory(&self) -> bool {
        // A class namespace is a mapping a callback can also write
        // (`_new_scope` puts class locals in the callback taint domain).
        matches!(
            self.storage,
            Storage::Global
                | Storage::Cell(_)
                | Storage::TypeParameterCell(_)
                | Storage::ClassNamespace
        )
    }
}

/// What an effect point is, for the solve's transfer functions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffectKind {
    /// A call, operator dispatch, attribute or subscript access, iteration
    /// step or other operation that may run Python code.
    Operation,
    /// Conversion of a conditional operand, after its evaluation.
    TruthConversion,
    /// An import declaration or the resolution of a deferred binding.
    Import,
    /// `await`, `yield` or `yield from`: other code runs while suspended.
    Suspend,
    /// A context manager's `__enter__` or `__exit__`.
    Context,
}

/// The binding sources shared by the solver and its exhaustive consumer proofs.
#[macro_export]
macro_rules! write_sources {
    ($consumer:ident) => {
        $consumer! {
        /// The value of an expression (an assignment's right side, a walrus or
        /// annotated assignment value).
        Value(NodeId),
        /// One element of what is assigned to this tuple, list or starred target
        /// node; [`Cfg::target_sources`] says what that is.
        Element(NodeId),
        /// The next item of this iterable expression (a `for` or comprehension).
        Iteration(NodeId),
        /// The `__enter__` result of this `with` item.
        ContextEnter(NodeId),
        /// A parameter of the scope's function.
        Parameter(NodeId),
        /// The function or class object a definition statement creates.
        Definition(NodeId),
        /// An alias. Its parent owns both the projection and the initialization policy.
        Import(NodeId),
        /// The exception an `except ... as` handler binds.
        Exception(NodeId),
        /// An augmented assignment's result (`x += v`, the right operand, target in the write event).
        Augmented(NodeId),
        /// The subject of a match capture. The write event identifies the pattern.
        Pattern(NodeId),
        /// A `type` statement's alias object.
        TypeAlias(NodeId),
        /// A keyed method call on `globals()` that may store or delete this
        /// global (`globals().pop("x")`, `globals().setdefault("x", v)`); the
        /// transfer decides from the receiver whether it does.
        NamespaceItem(NodeId),
        /// A method call on this name's value (`name.method(...)`, the call
        /// node): a builtin container method may change the value's contents,
        /// which the transfer rebinds (`MethodShape::receiver_after`); otherwise
        /// the binding keeps its value.
        Receiver(NodeId),
        }
    };
}

macro_rules! declare_sources {
    ($( $(#[$attr:meta])* $name:ident($ty:ty), )+) => {
        /// What a write stores. The solve evaluates it to the written value.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum WriteSource { $( $(#[$attr])* $name($ty), )+ }
    };
}
write_sources!(declare_sources);

impl WriteSource {
    /// Whether the write may bind the name to another object; a receiver
    /// update keeps the bound object and may change only its contents.
    pub fn binds(self) -> bool {
        !matches!(self, WriteSource::Receiver(_))
    }
}

/// One event in a block, in evaluation order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Read {
        var: Var,
        node: NodeId,
    },
    Write {
        var: Var,
        node: NodeId,
        source: WriteSource,
    },
    Delete {
        var: Var,
        node: NodeId,
    },
    Effect {
        node: NodeId,
        kind: EffectKind,
    },
    /// A nested scope's function or class object is created here.
    Define {
        node: NodeId,
    },
}

/// How a block ends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Terminator {
    /// Not yet ended (only while building).
    Open,
    Goto(BlockId),
    /// A conditional edge: `test`'s truth selects `then` or `orelse`.
    Branch {
        test: NodeId,
        then: BlockId,
        orelse: BlockId,
    },
    /// A `for` loop or comprehension step: the iterator yields (`next`) or is
    /// exhausted (`done`).
    Iterate {
        iter: NodeId,
        next: BlockId,
        done: BlockId,
    },
    /// Several continuations, e.g. the end of a `finally` body.
    Dispatch(Vec<BlockId>),
    Return,
    Raise,
}

#[derive(Clone, Debug)]
pub struct Block {
    pub events: Vec<Event>,
    pub terminator: Terminator,
    /// Where an exception raised by one of this block's events goes; `None`
    /// leaves the scope.
    pub exception: Option<BlockId>,
}

/// The two exceptional continuations of an import-only statement suite.
#[derive(Clone, Copy, Debug)]
pub struct ImportSuite {
    pub statement: NodeId,
    pub dispatch: BlockId,
    pub unhandled: BlockId,
}

/// The graph of one scope.
#[derive(Clone, Debug)]
pub struct Cfg {
    pub scope: ScopeId,
    pub blocks: Vec<Block>,
    pub entry: BlockId,
    /// What each tuple, list or starred assignment target receives, so a
    /// [`WriteSource::Element`] can name its container's value.
    pub target_sources: HashMap<NodeId, WriteSource>,
    /// Each `return` statement and the block that executes it.
    pub returns: Vec<(NodeId, BlockId)>,
    /// Initializer import suites and the dispatch block shared by all
    /// exceptional edges from each suite, including its final empty block.
    pub import_suites: Vec<ImportSuite>,
    /// Entry block of each top-level module statement, in source order.
    pub(super) module_statements: Vec<Option<BlockId>>,
    /// Read before a relative import or an eager class body, never after its effect.
    pub(super) import_sites: Vec<(NodeId, BlockId, usize)>,
    /// The block the scope's code falls off the end from, when its last
    /// statement does not leave (`return`, `raise`, `break`, `continue`):
    /// the body completes normally exactly when this block is reachable.
    pub exit: Option<BlockId>,
}

impl Cfg {
    /// The normal successors of a block.
    pub fn successors(&self, block: BlockId) -> Vec<BlockId> {
        match &self.blocks[block.index()].terminator {
            Terminator::Open | Terminator::Return | Terminator::Raise => Vec::new(),
            Terminator::Goto(target) => vec![*target],
            Terminator::Branch { then, orelse, .. } => vec![*then, *orelse],
            Terminator::Iterate { next, done, .. } => vec![*next, *done],
            Terminator::Dispatch(targets) => targets.clone(),
        }
    }

    /// Predecessors per block: (block, exceptional edge).
    pub fn predecessors(&self) -> Vec<Vec<(BlockId, bool)>> {
        let mut preds = vec![Vec::new(); self.blocks.len()];
        for index in 0..self.blocks.len() {
            let block = BlockId(index as u32);
            let mut seen = Vec::new();
            for target in self.successors(block) {
                if !seen.contains(&target) {
                    seen.push(target);
                    preds[target.index()].push((block, false));
                }
            }
            if let Some(handler) = self.blocks[index].exception {
                preds[handler.index()].push((block, true));
            }
        }
        preds
    }
}

/// Continuations of the innermost enclosing loop.
#[derive(Clone, Copy)]
struct LoopTargets {
    head: BlockId,
    after: BlockId,
}

/// Code that runs on each path out of an enclosing statement.
enum Cleanup {
    /// A `finally` body or a `with` exit: one body for all paths.
    Finally {
        entry: BlockId,
        continuations: Vec<BlockId>,
    },
    /// The delete of an `except ... as` name: one for each path. An exception
    /// of the delete goes to `outer`.
    Unbind {
        handler: NodeId,
        outer: Option<BlockId>,
    },
}

/// A cleanup that a jump must pass through.
struct CleanupFrame {
    cleanup: Cleanup,
    /// Loop depth when the frame was entered: a `break` or `continue` to a
    /// loop outside it passes through the frame.
    loop_depth: usize,
}

struct Builder<'t> {
    tree: &'t Tree,
    names: &'t mut LocalSymbols,
    projected: &'t mut [Option<LocalSymbol>],
    scopes: &'t ScopeTree,
    scope: ScopeId,
    blocks: Vec<Block>,
    current: BlockId,
    /// Innermost handler for raised exceptions, if inside a `try` body.
    handler: Option<BlockId>,
    loops: Vec<LoopTargets>,
    cleanups: Vec<CleanupFrame>,
    target_sources: HashMap<NodeId, WriteSource>,
    returns: Vec<(NodeId, BlockId)>,
    import_suites: Vec<ImportSuite>,
    import_sites: Vec<(NodeId, BlockId, usize)>,
}

/// Builds all graphs of one module. Each lexical symbol is admitted at
/// its first use in graph order. The relocation dies with this builder.
pub struct ModuleGraphs<'a> {
    tree: &'a Tree,
    scopes: &'a ScopeTree,
    names: LocalSymbols,
    projected: Vec<Option<LocalSymbol>>,
}

impl<'a> ModuleGraphs<'a> {
    pub fn new(tree: &'a Tree, scopes: &'a ScopeTree) -> Self {
        Self {
            tree,
            scopes,
            names: LocalSymbols::default(),
            projected: vec![None; scopes.symbols().writes.names.len()],
        }
    }

    pub fn into_names(self) -> LocalSymbols {
        self.names
    }

    /// Build the graph of one scope.
    ///
    /// Requires: `scope` is a scope of `scopes`, built from `tree`. Ensures:
    /// every event of the scope's own code appears once, in evaluation order,
    /// but the delete of a handler's name appears on each path out of it;
    /// nested scopes contribute only their enclosing expressions and a
    /// [`Event::Define`]; list, set and dict comprehensions are built inline
    /// (PEP 709 semantics: targets isolated, walrus targets bound outside),
    /// generator expressions are nested scopes.
    pub fn build(&mut self, scope: ScopeId) -> Cfg {
        let tree = self.tree;
        let scopes = self.scopes;
        let mut builder = Builder {
            tree,
            names: &mut self.names,
            projected: &mut self.projected,
            scopes,
            scope,
            blocks: Vec::new(),
            current: BlockId(0),
            handler: None,
            loops: Vec::new(),
            cleanups: Vec::new(),
            target_sources: HashMap::new(),
            returns: Vec::new(),
            import_suites: Vec::new(),
            import_sites: Vec::new(),
        };
        let entry = builder.new_block();
        builder.current = entry;
        let info = scopes.scope(scope);
        let exit;
        let mut module_statements = Vec::new();
        match info.kind {
            ScopeKind::Module => {
                if let Node::Module { body } = tree.node(info.node) {
                    for &statement in body {
                        module_statements.push(
                            (builder.block().terminator == Terminator::Open)
                                .then_some(builder.current),
                        );
                        builder.statement(statement);
                    }
                }
                exit = (builder.block().terminator == Terminator::Open).then_some(builder.current);
                builder.terminate(Terminator::Return);
            }
            ScopeKind::Function | ScopeKind::Class => {
                let regions = info
                    .regions
                    .as_ref()
                    .expect("a definition scope has regions");
                if info.kind == ScopeKind::Function {
                    builder.parameters();
                }
                let body = &regions.body;
                match tree.node(info.node) {
                    Node::Lambda { .. } => {
                        for &expression in body {
                            builder.expression(expression);
                        }
                    }
                    _ => builder.statements(body),
                }
                exit = (builder.block().terminator == Terminator::Open).then_some(builder.current);
                builder.terminate(Terminator::Return);
            }
            ScopeKind::Annotation => {
                builder.expression(info.node);
                exit = (builder.block().terminator == Terminator::Open).then_some(builder.current);
                builder.terminate(Terminator::Return);
            }
            ScopeKind::Comprehension => {
                builder.comprehension_body(info.node, true);
                exit = (builder.block().terminator == Terminator::Open).then_some(builder.current);
                builder.terminate(Terminator::Return);
            }
        }
        Cfg {
            scope,
            blocks: builder.blocks,
            entry,
            target_sources: builder.target_sources,
            returns: builder.returns,
            import_suites: builder.import_suites,
            module_statements,
            import_sites: builder.import_sites,
            exit,
        }
    }
}

impl Builder<'_> {
    fn new_block(&mut self) -> BlockId {
        let id = BlockId(u32::try_from(self.blocks.len()).expect("fewer than 2**32 blocks"));
        self.blocks.push(Block {
            events: Vec::new(),
            terminator: Terminator::Open,
            exception: None,
        });
        id
    }

    fn block(&mut self) -> &mut Block {
        &mut self.blocks[self.current.index()]
    }

    /// End the current block (if still open) and continue in a fresh one.
    fn terminate(&mut self, terminator: Terminator) {
        if self.block().terminator == Terminator::Open {
            // Iteration can raise after its iterable's read has completed.
            // A conditional's conversion has its own effect and handler edge.
            if matches!(terminator, Terminator::Iterate { .. }) {
                self.block().exception = self.handler;
            }
            self.block().terminator = terminator;
        }
    }

    /// Whether `target` is reachable from the entry over the edges built so
    /// far (normal and exceptional).
    fn reaches(&self, target: BlockId) -> bool {
        let mut seen = vec![false; self.blocks.len()];
        let mut work = vec![BlockId(0)];
        while let Some(block) = work.pop() {
            if block == target {
                return true;
            }
            if std::mem::replace(&mut seen[block.index()], true) {
                continue;
            }
            let data = &self.blocks[block.index()];
            work.extend(data.exception);
            match &data.terminator {
                Terminator::Open | Terminator::Return | Terminator::Raise => {}
                Terminator::Goto(next) => work.push(*next),
                Terminator::Branch { then, orelse, .. } => work.extend([*then, *orelse]),
                Terminator::Iterate { next, done, .. } => work.extend([*next, *done]),
                Terminator::Dispatch(targets) => work.extend(targets.iter().copied()),
            }
        }
        false
    }

    fn goto(&mut self, target: BlockId) {
        self.terminate(Terminator::Goto(target));
    }

    fn start(&mut self, block: BlockId) {
        self.current = block;
    }

    /// Record one event. Inside a `try` body each event gets its own block
    /// with the handler as exceptional successor.
    fn event(&mut self, event: Event) {
        if self.block().terminator != Terminator::Open {
            // Dead code after a jump still gets a (unreachable) block.
            let dead = self.new_block();
            self.start(dead);
        }
        if self.handler.is_some() && !self.block().events.is_empty() {
            let next = self.new_block();
            self.goto(next);
            self.start(next);
        }
        let metadata = match &event {
            Event::Effect {
                node,
                kind: EffectKind::Import | EffectKind::Operation,
            } if reads_import_metadata(self.tree, *node) => Some(*node),
            Event::Define { node } if self.scopes.package_captures.contains(node) => Some(*node),
            _ => None,
        };
        if let Some(node) = metadata {
            let position = self.block().events.len();
            self.import_sites.push((node, self.current, position));
        }
        self.block().events.push(event);
        if let Some(handler) = self.handler {
            self.block().exception = Some(handler);
            let next = self.new_block();
            self.goto(next);
            self.start(next);
        }
    }

    fn effect(&mut self, node: NodeId, kind: EffectKind) {
        self.event(Event::Effect { node, kind });
    }

    fn project_name(&mut self, lexical: LexicalName) -> LocalSymbol {
        *self.projected[lexical.index()].get_or_insert_with(|| {
            self.names
                .intern_str(lexical.spelling(self.scopes.symbols()))
        })
    }

    fn occurrence(&mut self, name: &str, node: NodeId) -> Var {
        let symbols = self.scopes.symbols();
        let (lexical, access) = symbols.occurrence(node);
        let storage = self.scopes.project(access.storage);
        let isolate = if storage == Storage::Fast {
            symbols.inline_access_owner(access)
        } else {
            None
        };
        // Storage belongs to the original site, spelling to the canonical
        // tree. Reuse requires both to denote the same identifier.
        let name = match lexical {
            Some(id) if id.spelling(symbols) == name => self.project_name(id),
            _ => self.names.intern_str(name),
        };
        Var {
            name,
            storage,
            isolate,
        }
    }

    fn read(&mut self, name: &str, node: NodeId) {
        let var = self.occurrence(name, node);
        self.event(Event::Read { var, node });
        // A semantic load observes the binding before it can run a deferred
        // initializer. Capturing the environment of a nested scope does not.
        if matches!(var.storage, Storage::Global | Storage::ClassNamespace)
            && self.scopes.deferred_globals.contains(name)
        {
            self.effect(node, EffectKind::Import);
        }
    }

    fn write(&mut self, name: &str, node: NodeId, source: WriteSource) {
        let var = self.occurrence(name, node);
        self.event(Event::Write { var, node, source });
    }

    fn delete(&mut self, name: &str, node: NodeId) {
        let var = self.occurrence(name, node);
        self.event(Event::Delete { var, node });
    }

    /// Delete the name of an `except ... as` handler. Python first stores None to
    /// it, so the delete cannot fail. Only a class body can have a mapping of the
    /// user, whose methods can raise.
    fn unbind(&mut self, handler: NodeId) {
        let Node::ExceptHandler {
            name: Some(name), ..
        } = self.tree.node(handler)
        else {
            return;
        };
        let var = self.occurrence(name, handler);
        let event = Event::Delete { var, node: handler };
        if var.storage == Storage::ClassNamespace {
            self.event(event);
            return;
        }
        let outer = self.handler.take();
        self.event(event);
        self.handler = outer;
        if outer.is_some() {
            let next = self.new_block();
            self.goto(next);
            self.start(next);
        }
    }

    /// Can the code before this point continue here?
    fn falls_through(&mut self) -> bool {
        self.block().terminator == Terminator::Open && self.reaches(self.current)
    }

    fn parameters(&mut self) {
        let node = self.scopes.scope(self.scope).node;
        let args = match self.tree.node(node) {
            Node::FunctionDef { args, .. } | Node::Lambda { args, .. } => *args,
            _ => return,
        };
        for parameter in crate::lexical::parameter_nodes(self.tree, args) {
            if let Node::Arg { arg, .. } = self.tree.node(parameter) {
                self.write(arg, parameter, WriteSource::Parameter(parameter));
            }
        }
    }

    fn statements(&mut self, body: &[NodeId]) {
        for &statement in body {
            self.statement(statement);
        }
    }

    /// Route a jump through every cleanup between here and its target.
    /// `loop_depth` is the depth of the loop a `break` or `continue` targets;
    /// `None` (return, raise) passes every enclosing frame.
    fn jump(&mut self, target: Terminator, loop_depth: Option<usize>) {
        if self.block().terminator != Terminator::Open {
            return;
        }
        let passes: Vec<usize> = self
            .cleanups
            .iter()
            .enumerate()
            .filter(|(_, frame)| loop_depth.is_none_or(|depth| frame.loop_depth >= depth))
            .map(|(index, _)| index)
            .collect();
        if passes.is_empty() {
            self.terminate(target);
            return;
        }
        let mut continuation = match target {
            Terminator::Goto(block) => block,
            other => {
                let terminal = self.new_block();
                self.blocks[terminal.index()].terminator = other;
                terminal
            }
        };
        // Outermost first: each frame continues to the next frame out, the
        // outermost to the target; the jump enters the innermost.
        for &index in &passes {
            let (handler, outer) = match &mut self.cleanups[index].cleanup {
                Cleanup::Finally {
                    entry,
                    continuations,
                } => {
                    continuations.push(continuation);
                    continuation = *entry;
                    continue;
                }
                Cleanup::Unbind { handler, outer } => (*handler, *outer),
            };
            let (from, raised) = (self.current, self.handler);
            let block = self.new_block();
            self.start(block);
            self.handler = outer;
            self.unbind(handler);
            self.goto(continuation);
            (self.current, self.handler) = (from, raised);
            continuation = block;
        }
        self.goto(continuation);
    }

    fn statement(&mut self, statement: NodeId) {
        let tree = self.tree;
        match tree.node(statement) {
            Node::FunctionDef { name, .. } | Node::ClassDef { name, .. } => {
                self.definition(statement);
                self.write(name, statement, WriteSource::Definition(statement));
            }
            Node::Return { value } => {
                if let Some(value) = *value {
                    self.expression(value);
                }
                self.returns.push((statement, self.current));
                self.jump(Terminator::Return, None);
            }
            Node::Delete { targets } => {
                for &target in targets {
                    self.target(target, None);
                }
            }
            Node::Assign { targets, value, .. } => {
                let value = *value;
                self.expression(value);
                for &target in targets {
                    self.target(target, Some(WriteSource::Value(value)));
                }
            }
            Node::TypeAlias { name, .. } => {
                // The value runs lazily; only the binding happens here.
                let name = *name;
                self.effect(statement, EffectKind::Operation);
                self.target(name, Some(WriteSource::TypeAlias(statement)));
            }
            Node::AugAssign { target, value, .. } => {
                let (target, value) = (*target, *value);
                self.augmented(target, value);
            }
            Node::AnnAssign {
                target,
                annotation,
                value,
                simple,
            } => {
                let (target, annotation, value, simple) = (*target, *annotation, *value, *simple);
                let module_or_class = matches!(
                    self.scopes.scope(self.scope).kind,
                    ScopeKind::Module | ScopeKind::Class
                );
                let eager = self.scopes.annotation_execution.is_eager();
                match value {
                    Some(value) => {
                        self.expression(value);
                        self.target(target, Some(WriteSource::Value(value)));
                    }
                    None if !simple => self.target_operands(target),
                    None => {}
                }
                // At module and class level an eager annotation is evaluated
                // (and, for a simple name, stored in `__annotations__`).
                if module_or_class && eager {
                    self.expression(annotation);
                    if simple {
                        self.effect(statement, EffectKind::Operation);
                    }
                }
                self.deferred_annotation(annotation);
            }
            Node::For {
                target,
                iter,
                body,
                orelse,
                ..
            } => {
                let (target, iter) = (*target, *iter);
                self.expression(iter);
                self.effect(iter, EffectKind::Operation);
                let head = self.new_block();
                self.goto(head);
                self.start(head);
                let step = self.new_block();
                let done = self.new_block();
                let after = self.new_block();
                self.terminate(Terminator::Iterate {
                    iter,
                    next: step,
                    done,
                });
                self.start(step);
                self.effect(iter, EffectKind::Operation);
                self.target(target, Some(WriteSource::Iteration(iter)));
                self.loops.push(LoopTargets { head, after });
                self.statements(body);
                self.loops.pop();
                self.goto(head);
                self.start(done);
                self.statements(orelse);
                self.goto(after);
                self.start(after);
            }
            Node::While { test, body, orelse } => {
                let test = *test;
                let head = self.new_block();
                self.goto(head);
                self.start(head);
                let then = self.new_block();
                let done = self.new_block();
                let after = self.new_block();
                self.condition(test, then, done);
                self.start(then);
                self.loops.push(LoopTargets { head, after });
                self.statements(body);
                self.loops.pop();
                self.goto(head);
                self.start(done);
                self.statements(orelse);
                self.goto(after);
                self.start(after);
            }
            Node::If { test, body, orelse } => {
                let test = *test;
                let then = self.new_block();
                let otherwise = self.new_block();
                let after = self.new_block();
                self.condition(test, then, otherwise);
                self.start(then);
                self.statements(body);
                self.goto(after);
                self.start(otherwise);
                self.statements(orelse);
                self.goto(after);
                self.start(after);
            }
            Node::With { items, body, .. } => {
                self.with_items(items, body);
            }
            Node::Match { subject, cases } => {
                let subject = *subject;
                self.expression(subject);
                let after = self.new_block();
                for &case in cases {
                    let Node::MatchCase {
                        pattern,
                        guard,
                        body,
                    } = tree.node(case)
                    else {
                        continue;
                    };
                    let (pattern, guard) = (*pattern, *guard);
                    let matched = self.new_block();
                    let next = self.new_block();
                    self.pattern(pattern, subject);
                    // Matching has two possible outcomes until the transfer proves a match.
                    self.terminate(Terminator::Dispatch(vec![matched, next]));
                    self.start(matched);
                    if let Some(guard) = guard {
                        let body_block = self.new_block();
                        self.condition(guard, body_block, next);
                        self.start(body_block);
                    }
                    self.statements(body);
                    self.goto(after);
                    self.start(next);
                }
                self.goto(after);
                self.start(after);
            }
            Node::Raise { exc, cause } => {
                let (exc, cause) = (*exc, *cause);
                if let Some(exc) = exc {
                    self.expression(exc);
                }
                if let Some(cause) = cause {
                    self.expression(cause);
                }
                self.effect(statement, EffectKind::Operation);
                self.raise();
            }
            Node::Try {
                body,
                handlers,
                orelse,
                finalbody,
                ..
            } => {
                self.try_statement(statement, body, handlers, orelse, finalbody);
            }
            Node::Assert { test, msg } => {
                let (test, msg) = (*test, *msg);
                let failed = self.new_block();
                let after = self.new_block();
                self.condition(test, after, failed);
                self.start(failed);
                if let Some(msg) = msg {
                    self.expression(msg);
                }
                self.effect(statement, EffectKind::Operation);
                self.raise();
                self.start(after);
            }
            Node::Import { names, .. } => {
                for &alias in names {
                    self.effect(alias, EffectKind::Import);
                    self.write(
                        tree.import_binding(alias),
                        alias,
                        WriteSource::Import(alias),
                    );
                }
            }
            Node::ImportFrom { names, .. } => {
                self.effect(statement, EffectKind::Import);
                for &alias in names {
                    let Node::Alias { name, asname } = tree.node(alias) else {
                        continue;
                    };
                    if &**name == "*" {
                        // A star import writes names the solve computes.
                        self.effect(alias, EffectKind::Import);
                        continue;
                    }
                    let bound = asname.as_deref().unwrap_or(name);
                    self.write(bound, alias, WriteSource::Import(alias));
                }
            }
            Node::Global { .. } | Node::Nonlocal { .. } | Node::Pass => {}
            Node::Expr { value } => {
                let value = *value;
                self.expression(value);
            }
            Node::Break => {
                if let Some(targets) = self.loops.last().copied() {
                    let depth = self.loops.len();
                    self.jump(Terminator::Goto(targets.after), Some(depth));
                }
            }
            Node::Continue => {
                if let Some(targets) = self.loops.last().copied() {
                    let depth = self.loops.len();
                    self.jump(Terminator::Goto(targets.head), Some(depth));
                }
            }
            _ => {
                // Not a statement: treat as an expression for robustness.
                self.expression(statement);
            }
        }
    }

    /// A raise goes to the innermost handler, else through any cleanup,
    /// else out of the scope.
    fn raise(&mut self) {
        match self.handler {
            Some(handler) => self.goto(handler),
            None => self.jump(Terminator::Raise, None),
        }
    }

    fn deferred_annotation(&mut self, expression: NodeId) {
        let Some(scope) = self.scopes.defined_annotation(self.scope, expression) else {
            return;
        };
        for var in self.outer_captures(scope) {
            self.event(Event::Read {
                var,
                node: expression,
            });
        }
        self.event(Event::Define { node: expression });
    }

    fn definition(&mut self, node: NodeId) {
        if let Some(scope) = self.scopes.scope_of(node)
            && let Some(regions) = &self.scopes.scope(scope).regions
        {
            for &expression in &regions.enclosing {
                self.expression(expression);
            }
            for &expression in &regions.annotations {
                self.deferred_annotation(expression);
            }
        }
        if let Some(scope) = self.scopes.scope_of(node)
            && matches!(self.tree.node(node), Node::ClassDef { .. })
        {
            // A class body runs here, reading the enclosing scope's bindings
            // as they stand now: capture each name it uses, so the solve can
            // start the body from these values (`LOAD_NAME` falls back to the
            // globals; free names read the enclosing cells).
            let mut captured = Vec::new();
            let scopes = self.scopes;
            for (name, place) in scopes.uses(scope) {
                // The class executes its own lookup. A namespace miss
                // reads globals even if its definer has a same-name local.
                let storage = match place {
                    Storage::ClassNamespace => Storage::Global,
                    storage => storage,
                };
                let var = Var {
                    name: self.project_name(name),
                    storage,
                    isolate: None,
                };
                captured.push(var);
                self.event(Event::Read { var, node });
            }
            // A nested class may publish a global without first reading it.
            // Its enclosing class must carry this slot through its own exit.
            if let Some(exports) = scopes.class_globals.get(&node) {
                for name in exports {
                    let var = Var {
                        name: self.names.intern_str(name),
                        storage: Storage::Global,
                        isolate: None,
                    };
                    if !captured.contains(&var) {
                        captured.push(var);
                        self.event(Event::Read { var, node });
                    }
                }
            }
            // The scopes nested in the body capture their global and free
            // names from the body's entry too, where the solve reads them
            // from these captures.
            for var in self.outer_captures(scope) {
                if !captured.contains(&var) {
                    captured.push(var);
                    self.event(Event::Read { var, node });
                }
            }
        }
        if let Some(scope) = self.scopes.scope_of(node)
            && matches!(
                self.tree.node(node),
                Node::FunctionDef { .. } | Node::Lambda { .. } | Node::GeneratorExp { .. }
            )
        {
            // A function body runs on activation, from what its global and
            // free names hold then: capture each here, so the solve can start
            // the body from this binding joined with every later one
            // (`_overlay_future_states`). A generator expression's body
            // starts from the bindings at its evaluation. The scopes nested
            // in the body read their outer names through the body's entry.
            for var in self.outer_captures(scope) {
                self.event(Event::Read { var, node });
            }
        }
        self.event(Event::Define { node });
        let decorated = matches!(
            self.tree.node(node),
            Node::FunctionDef { decorator_list, .. } | Node::ClassDef { decorator_list, .. }
                if !decorator_list.is_empty()
        );
        if matches!(self.tree.node(node), Node::ClassDef { .. }) || decorated {
            // Class creation runs the body and the metaclass; decorators run
            // arbitrary code.
            self.effect(node, EffectKind::Operation);
        }
    }

    /// The name whose value `call` calls a method of (`name.method(...)`),
    /// unless an operand rebinds that name first.
    fn receiver_name(&self, call: NodeId) -> Option<(NodeId, Box<str>)> {
        let tree = self.tree;
        let Node::Call {
            func,
            args,
            keywords,
        } = tree.node(call)
        else {
            return None;
        };
        let Node::Attribute { value, .. } = tree.node(*func) else {
            return None;
        };
        let Node::Name { id, ctx: Ctx::Load } = tree.node(*value) else {
            return None;
        };
        let rebinds = args.iter().chain(keywords).any(|&operand| {
            tree.walk(operand).into_iter().any(|node| {
                matches!(tree.node(node), Node::NamedExpr { target, .. }
                    if matches!(tree.node(*target), Node::Name { id: bound, .. } if bound == id))
            })
        });
        (!rebinds).then(|| (*value, id.clone()))
    }

    /// The first positional parameter of this scope's `def` when `call` is a
    /// call with no operands whose value is an attribute's receiver: the
    /// shape of `super().name`, whose zero-argument form binds that
    /// parameter (`_super_receiver_origins`).
    fn receiver_call_parameter(&self, call: NodeId) -> Option<(NodeId, Box<str>)> {
        let tree = self.tree;
        let Node::Call { args, keywords, .. } = tree.node(call) else {
            return None;
        };
        if !args.is_empty() || !keywords.is_empty() {
            return None;
        }
        let receiver = tree.parent(call).is_some_and(
            |parent| matches!(tree.node(parent), Node::Attribute { value, .. } if *value == call),
        );
        let info = self.scopes.scope(self.scope);
        if !receiver || info.kind != ScopeKind::Function {
            return None;
        }
        let Node::FunctionDef { args, .. } = tree.node(info.node) else {
            return None;
        };
        let Node::Arguments {
            posonlyargs,
            args: positional,
            ..
        } = tree.node(*args)
        else {
            return None;
        };
        let first = posonlyargs.iter().chain(positional).next()?;
        match tree.node(*first) {
            Node::Arg { arg, .. } => Some((*first, arg.clone())),
            _ => None,
        }
    }

    /// The global and free variables the code of `root` and of every scope
    /// nested in it reads from outside `root` (each name as the reading
    /// scope stores it). A class root's own names are read where it is
    /// defined, so only its nested scopes count.
    fn outer_captures(&mut self, root: ScopeId) -> Vec<Var> {
        let subtree = self.scopes.subtree(root);
        let class_root = self.scopes.scope(root).kind == ScopeKind::Class;
        let mut vars = Vec::new();
        for index in subtree.clone() {
            let scope = ScopeId(index as u32);
            if scope == root && class_root {
                continue;
            }
            for (name, storage) in self.scopes.uses(scope) {
                // A nested class-local read can miss its namespace and
                // require the global captured through each enclosing class.
                let storage = match storage {
                    Storage::ClassNamespace if class_root => Storage::Global,
                    other => other,
                };
                let outside = match storage {
                    Storage::Global | Storage::TypeParameterCell(_) | Storage::UnresolvedOwner => {
                        true
                    }
                    Storage::Cell(owner) => !subtree.contains(&owner.index()),
                    Storage::Fast | Storage::ClassNamespace => false,
                };
                if outside {
                    let var = Var {
                        name: self.project_name(name),
                        storage,
                        isolate: None,
                    };
                    if !vars.contains(&var) {
                        vars.push(var);
                    }
                }
            }
        }
        vars
    }

    fn try_statement(
        &mut self,
        statement: NodeId,
        body: &[NodeId],
        handlers: &[NodeId],
        orelse: &[NodeId],
        finalbody: &[NodeId],
    ) {
        let after = self.new_block();
        let outer_handler = self.handler;
        // The finally frame, if any, wraps body, handlers and else.
        let finally_entry = if finalbody.is_empty() {
            None
        } else {
            let entry = self.new_block();
            Some(entry)
        };
        // Where an exception that no handler catches goes.
        let unhandled = match finally_entry {
            Some(entry) => {
                let reraise = self.new_block();
                self.blocks[reraise.index()].terminator = match outer_handler {
                    Some(handler) => Terminator::Goto(handler),
                    None => Terminator::Raise,
                };
                self.cleanups.push(CleanupFrame {
                    cleanup: Cleanup::Finally {
                        entry,
                        continuations: vec![reraise],
                    },
                    loop_depth: self.loops.len(),
                });
                entry
            }
            None => {
                let reraise = self.new_block();
                match outer_handler {
                    Some(handler) => {
                        self.blocks[reraise.index()].terminator = Terminator::Goto(handler)
                    }
                    None => {
                        let saved = self.current;
                        self.start(reraise);
                        self.jump(Terminator::Raise, None);
                        self.start(saved);
                    }
                }
                reraise
            }
        };
        let dispatch = if handlers.is_empty() {
            unhandled
        } else {
            self.new_block()
        };
        if self.scope == ScopeId::MODULE
            && !handlers.is_empty()
            && finalbody.is_empty()
            && body.iter().all(|&n| {
                matches!(
                    self.tree.node(n),
                    Node::ImportFrom {
                        level: 0,
                        is_lazy: false,
                        ..
                    } | Node::Import { is_lazy: false, .. }
                )
            })
        {
            self.import_suites.push(ImportSuite {
                statement,
                dispatch,
                unhandled,
            });
        }
        // The body.
        let body_start = self.new_block();
        self.goto(body_start);
        self.start(body_start);
        self.handler = Some(dispatch);
        self.statements(body);
        // The handlers observe the body's state after its last event too
        // (`_record_state` after every transfer): the fall-through block
        // starts there.
        if self.block().terminator == Terminator::Open && self.block().events.is_empty() {
            self.block().exception = Some(dispatch);
        }
        // A handler or else body raises to the finally (or outward).
        self.handler = if finally_entry.is_some() {
            Some(unhandled)
        } else {
            outer_handler
        };
        let else_start = self.new_block();
        self.goto(else_start);
        self.start(else_start);
        self.statements(orelse);
        let normal_exit = finally_entry.unwrap_or(after);
        // The finally body falls through to `after` only if a normal
        // completion reaches it; its dispatch merges every entry, so an
        // unconditional edge would let a `return` fall through.
        let mut completes = self.falls_through();
        self.goto(normal_exit);
        // Handlers: tested in order; the last miss is unhandled.
        if !handlers.is_empty() {
            self.start(dispatch);
            for &handler in handlers {
                let Node::ExceptHandler { type_, name, body } = self.tree.node(handler) else {
                    continue;
                };
                let type_ = *type_;
                let matched = self.new_block();
                let next = self.new_block();
                match type_ {
                    Some(type_) => {
                        self.expression(type_);
                        // Matching has two possible outcomes until the transfer proves a match.
                        self.terminate(Terminator::Dispatch(vec![matched, next]));
                    }
                    None => self.goto(matched),
                }
                self.start(matched);
                if let Some(name) = name {
                    self.write(name, handler, WriteSource::Exception(handler));
                    self.handler_body(handler, body);
                } else {
                    self.statements(body);
                }
                completes |= self.falls_through();
                self.goto(normal_exit);
                self.start(next);
            }
            self.goto(unhandled);
        }
        self.handler = outer_handler;
        // The finally body: built once, dispatching to every continuation.
        if let Some(entry) = finally_entry {
            let mut continuations = self.finished();
            if completes {
                continuations.push(after);
            }
            self.start(entry);
            self.statements(finalbody);
            continuations.dedup();
            self.terminate(Terminator::Dispatch(continuations));
        }
        self.start(after);
    }

    /// The continuations of the innermost cleanup, a `finally` or a `with`.
    fn finished(&mut self) -> Vec<BlockId> {
        match self.cleanups.pop().map(|frame| frame.cleanup) {
            Some(Cleanup::Finally { continuations, .. }) => continuations,
            _ => unreachable!("each statement removes the frame that it made"),
        }
    }

    /// The body of an `except ... as` handler, and the delete of its name on
    /// each path out: the end, an exception and a jump.
    fn handler_body(&mut self, handler: NodeId, body: &[NodeId]) {
        let outer = self.handler;
        let raised = self.new_block();
        self.cleanups.push(CleanupFrame {
            cleanup: Cleanup::Unbind { handler, outer },
            loop_depth: self.loops.len(),
        });
        self.handler = Some(raised);
        self.statements(body);
        self.cleanups.pop();
        self.handler = outer;
        let end = self.current;
        self.start(raised);
        self.unbind(handler);
        self.raise();
        self.start(end);
        if self.block().terminator == Terminator::Open {
            self.unbind(handler);
        }
    }

    fn with_items(&mut self, items: &[NodeId], body: &[NodeId]) {
        let Some((&first, rest)) = items.split_first() else {
            self.statements(body);
            return;
        };
        let Node::WithItem {
            context_expr,
            optional_vars,
        } = self.tree.node(first)
        else {
            return;
        };
        let (context_expr, optional_vars) = (*context_expr, *optional_vars);
        self.expression(context_expr);
        self.effect(first, EffectKind::Context);
        if let Some(target) = optional_vars {
            self.target(target, Some(WriteSource::ContextEnter(first)));
        }
        // The exit runs on every path out of the body; on an exception it may
        // swallow it (continue after the statement) or re-raise.
        let exit = self.new_block();
        let after = self.new_block();
        let outer_handler = self.handler;
        let reraise = self.new_block();
        self.blocks[reraise.index()].terminator = match outer_handler {
            Some(handler) => Terminator::Goto(handler),
            None => Terminator::Raise,
        };
        self.cleanups.push(CleanupFrame {
            cleanup: Cleanup::Finally {
                entry: exit,
                continuations: vec![after, reraise],
            },
            loop_depth: self.loops.len(),
        });
        let body_start = self.new_block();
        self.goto(body_start);
        self.start(body_start);
        self.handler = Some(exit);
        if rest.is_empty() {
            self.statements(body);
        } else {
            self.with_items(rest, body);
        }
        self.handler = outer_handler;
        self.goto(exit);
        let mut continuations = self.finished();
        self.start(exit);
        self.effect(first, EffectKind::Context);
        continuations.dedup();
        self.terminate(Terminator::Dispatch(continuations));
        self.start(after);
    }

    /// A conditional: evaluate `test` with short-circuit edges.
    fn condition(&mut self, test: NodeId, then: BlockId, orelse: BlockId) {
        match self.tree.node(test) {
            Node::BoolOp { op, values } => {
                let op = *op;
                let last = values.len() - 1;
                for (index, &value) in values.iter().enumerate() {
                    if index == last {
                        self.condition(value, then, orelse);
                    } else {
                        let next = self.new_block();
                        match op {
                            ruff_python_ast::BoolOp::And => self.condition(value, next, orelse),
                            ruff_python_ast::BoolOp::Or => self.condition(value, then, next),
                        }
                        self.start(next);
                    }
                }
            }
            Node::UnaryOp {
                op: ruff_python_ast::UnaryOp::Not,
                operand,
            } => {
                let operand = *operand;
                self.condition(operand, orelse, then);
            }
            _ => {
                self.expression(test);
                self.effect(test, EffectKind::TruthConversion);
                self.terminate(Terminator::Branch { test, then, orelse });
            }
        }
    }

    fn augmented(&mut self, target: NodeId, value: NodeId) {
        let tree = self.tree;
        match tree.node(target) {
            Node::Name { id, .. } => {
                self.read(id, target);
                self.expression(value);
                self.effect(target, EffectKind::Operation);
                self.write(id, target, WriteSource::Augmented(value));
            }
            Node::Attribute { value: object, .. } => {
                let object = *object;
                self.expression(object);
                self.effect(target, EffectKind::Operation);
                self.expression(value);
                self.effect(target, EffectKind::Operation);
                self.effect(target, EffectKind::Operation);
            }
            Node::Subscript {
                value: object,
                slice,
                ..
            } => {
                let (object, slice) = (*object, *slice);
                self.expression(object);
                self.expression(slice);
                self.effect(target, EffectKind::Operation);
                self.expression(value);
                self.effect(target, EffectKind::Operation);
                self.effect(target, EffectKind::Operation);
            }
            _ => self.expression(value),
        }
    }

    /// The operands of a complex assignment target, evaluated before the
    /// store (`obj` and `key` in `obj[key] = v`).
    fn target_operands(&mut self, target: NodeId) {
        match self.tree.node(target) {
            Node::Attribute { value, .. } => {
                let value = *value;
                self.expression(value);
            }
            Node::Subscript { value, slice, .. } => {
                let (value, slice) = (*value, *slice);
                self.expression(value);
                self.expression(slice);
            }
            _ => {}
        }
    }

    /// An assignment or `del` target.
    /// An assignment target (`source` is what it receives) or a `del`
    /// target (`source` is `None`).
    fn target(&mut self, target: NodeId, source: Option<WriteSource>) {
        let tree = self.tree;
        match tree.node(target) {
            Node::Name { id, .. } => match source {
                None => self.delete(id, target),
                Some(source) => self.write(id, target, source),
            },
            Node::Attribute { .. } | Node::Subscript { .. } => {
                self.target_operands(target);
                self.effect(target, EffectKind::Operation);
            }
            Node::Tuple { elts, .. } | Node::List { elts, .. } => {
                if let Some(source) = source {
                    // Unpacking iterates the value.
                    self.effect(target, EffectKind::Operation);
                    self.target_sources.insert(target, source);
                }
                for &element in elts {
                    self.target(element, source.map(|_| WriteSource::Element(target)));
                }
            }
            Node::Starred { value, .. } => {
                let value = *value;
                if let Some(source) = source {
                    self.target_sources.insert(target, source);
                }
                self.target(value, source.map(|_| WriteSource::Element(target)));
            }
            _ => self.expression(target),
        }
    }

    fn pattern(&mut self, pattern: NodeId, subject: NodeId) {
        let tree = self.tree;
        match tree.node(pattern) {
            Node::MatchValue { value } => {
                let value = *value;
                self.expression(value);
                self.effect(pattern, EffectKind::Operation);
            }
            Node::MatchSingleton { .. } => {}
            Node::MatchSequence { patterns } | Node::MatchOr { patterns } => {
                self.effect(pattern, EffectKind::Operation);
                for &child in patterns {
                    self.pattern(child, subject);
                }
            }
            Node::MatchMapping {
                keys,
                patterns,
                rest,
            } => {
                for &key in keys {
                    self.expression(key);
                }
                self.effect(pattern, EffectKind::Operation);
                for &child in patterns {
                    self.pattern(child, subject);
                }
                if let Some(rest) = rest {
                    self.write(rest, pattern, WriteSource::Pattern(subject));
                }
            }
            Node::MatchClass {
                cls,
                patterns,
                kwd_patterns,
                ..
            } => {
                self.expression(*cls);
                self.effect(pattern, EffectKind::Operation);
                for &child in patterns.iter().chain(kwd_patterns) {
                    self.pattern(child, subject);
                }
            }
            Node::MatchStar { name: Some(name) } => {
                self.write(name, pattern, WriteSource::Pattern(subject));
            }
            Node::MatchAs {
                pattern: inner,
                name,
            } => {
                if let Some(inner) = *inner {
                    self.pattern(inner, subject);
                }
                if let Some(name) = name {
                    self.write(name, pattern, WriteSource::Pattern(subject));
                }
            }
            _ => {}
        }
    }

    /// A comprehension's generators and element(s). `nested`: the
    /// comprehension is its own scope (its first iterator was evaluated by
    /// the parent); otherwise it is built inline with isolated targets.
    fn comprehension_body(&mut self, node: NodeId, nested: bool) {
        let tree = self.tree;
        let Some((generators, tail)) = tree.node(node).comprehension_parts() else {
            return;
        };
        if !nested {
            // The first iterable runs in the enclosing scope, before the
            // targets exist (PEP 709 keeps CPython's scoping): it reads the
            // enclosing bindings of names the targets shadow.
            if let Some(Node::Comprehension { iter, .. }) =
                generators.first().map(|&generator| tree.node(generator))
            {
                self.expression(*iter);
            }
        }
        let after = self.new_block();
        let mut heads = Vec::new();
        for (index, &generator) in generators.iter().enumerate() {
            let Node::Comprehension {
                target, iter, ifs, ..
            } = tree.node(generator)
            else {
                continue;
            };
            let (target, iter) = (*target, *iter);
            if index > 0 {
                self.expression(iter);
            }
            self.effect(iter, EffectKind::Operation);
            let head = self.new_block();
            self.goto(head);
            self.start(head);
            let step = self.new_block();
            let done = if index == 0 {
                after
            } else {
                *heads.last().expect("an outer head")
            };
            self.terminate(Terminator::Iterate {
                iter,
                next: step,
                done,
            });
            self.start(step);
            self.effect(iter, EffectKind::Operation);
            self.target(target, Some(WriteSource::Iteration(iter)));
            for &test in ifs {
                let pass = self.new_block();
                self.condition(test, pass, head);
                self.start(pass);
            }
            heads.push(head);
        }
        for expression in tail {
            self.expression(expression);
        }
        self.effect(node, EffectKind::Operation);
        if let Some(&innermost) = heads.last() {
            self.goto(innermost);
        }
        self.start(after);
    }

    fn expression(&mut self, node: NodeId) {
        let tree = self.tree;
        if let Some(scope) = self.scopes.scope_of(node)
            && scope != self.scope
        {
            match tree.node(node) {
                Node::ListComp { .. } | Node::SetComp { .. } | Node::DictComp { .. } => {
                    // PEP 709: built inline in the parent's graph.
                    self.comprehension_body(node, false);
                }
                _ => {
                    self.definition(node);
                    if matches!(tree.node(node), Node::GeneratorExp { .. }) {
                        self.effect(node, EffectKind::Operation);
                    }
                }
            }
            return;
        }
        match tree.node(node) {
            Node::Name { id, ctx } => match ctx {
                Ctx::Load => self.read(id, node),
                Ctx::Store => self.write(id, node, WriteSource::Value(node)),
                Ctx::Del => self.delete(id, node),
            },
            Node::NamedExpr { target, value } => {
                let (target, value) = (*target, *value);
                self.expression(value);
                self.target(target, Some(WriteSource::Value(value)));
            }
            Node::BoolOp { op, values } => {
                // Each non-final operand can determine the result. Evaluate
                // the final operand for its value without testing its truth.
                let after = self.new_block();
                let (&last, prefix) = values
                    .split_last()
                    .expect("a boolean operation has operands");
                for &value in prefix {
                    let next = self.new_block();
                    match op {
                        ruff_python_ast::BoolOp::And => self.condition(value, next, after),
                        ruff_python_ast::BoolOp::Or => self.condition(value, after, next),
                    }
                    self.start(next);
                }
                self.expression(last);
                self.goto(after);
                self.start(after);
            }
            Node::IfExp { test, body, orelse } => {
                let (test, body, orelse) = (*test, *body, *orelse);
                let then = self.new_block();
                let otherwise = self.new_block();
                let after = self.new_block();
                self.condition(test, then, otherwise);
                self.start(then);
                self.expression(body);
                self.goto(after);
                self.start(otherwise);
                self.expression(orelse);
                self.goto(after);
                self.start(after);
            }
            Node::Constant { .. } => {}
            Node::Await { value } | Node::YieldFrom { value } => {
                let value = *value;
                self.expression(value);
                self.effect(node, EffectKind::Suspend);
            }
            Node::Yield { value } => {
                if let Some(value) = *value {
                    self.expression(value);
                }
                self.effect(node, EffectKind::Suspend);
            }
            Node::UnaryOp {
                op: ruff_python_ast::UnaryOp::Not,
                operand,
            } => {
                let operand = *operand;
                self.expression(operand);
                self.effect(operand, EffectKind::TruthConversion);
            }
            Node::Call { .. }
            | Node::BinOp { .. }
            | Node::UnaryOp { .. }
            | Node::Compare { .. }
            | Node::Attribute { .. }
            | Node::Subscript { .. }
            | Node::FormattedValue { .. }
            | Node::TemplateStr { .. }
            | Node::Interpolation { .. }
            | Node::Starred { .. } => {
                tree.node(node)
                    .for_each_child(|child| self.expression(child));
                if let Some((key, method)) = globals_keyed_call(tree, node) {
                    // The call selects (and may store or delete) one global:
                    // read it here; a store happens only if the transfer
                    // proves the receiver is the module's own dictionary.
                    let var = Var {
                        name: self.names.intern_str(key),
                        storage: Storage::Global,
                        isolate: None,
                    };
                    self.event(Event::Read { var, node });
                    self.effect(node, EffectKind::Operation);
                    if matches!(method, "pop" | "setdefault") {
                        self.event(Event::Write {
                            var,
                            node,
                            source: WriteSource::NamespaceItem(node),
                        });
                    }
                    return;
                }
                if let Some((site, parameter)) = self.receiver_call_parameter(node) {
                    // A zero-argument `super()` reads the frame's first
                    // argument when it runs: read it here, so the solve can
                    // bind it if the callee is the builtin.
                    let var = self.occurrence(&parameter, site);
                    self.event(Event::Read { var, node });
                }
                self.effect(node, EffectKind::Operation);
                if let Some((receiver, name)) = self.receiver_name(node) {
                    let var = self.occurrence(&name, receiver);
                    self.event(Event::Write {
                        var,
                        node,
                        source: WriteSource::Receiver(node),
                    });
                }
            }
            Node::Lambda { .. } => self.definition(node),
            _ => tree
                .node(node)
                .for_each_child(|child| self.expression(child)),
        }
    }
}

/// A keyed method call on a `globals()` call with a literal string key:
/// `(key, method)` for `get`, `__getitem__`, `pop` and `setdefault`.
pub fn globals_keyed_call(tree: &Tree, call: NodeId) -> Option<(&str, &str)> {
    let Node::Call {
        func,
        args,
        keywords,
    } = tree.node(call)
    else {
        return None;
    };
    let Node::Attribute { value, attr, .. } = tree.node(*func) else {
        return None;
    };
    if !matches!(&**attr, "get" | "__getitem__" | "pop" | "setdefault") || !keywords.is_empty() {
        return None;
    }
    let Node::Call {
        func: reader,
        args: reader_args,
        keywords: reader_keywords,
    } = tree.node(*value)
    else {
        return None;
    };
    if !reader_args.is_empty()
        || !reader_keywords.is_empty()
        || !matches!(tree.node(*reader), Node::Name { id, .. } if &**id == "globals")
    {
        return None;
    }
    let key = match args.first().map(|&key| tree.node(key)) {
        Some(Node::Constant {
            value: crate::tree::Constant::Str(key),
        }) => key.as_utf8()?,
        _ => return None,
    };
    Some((key, &**attr))
}
