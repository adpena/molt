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
//! `finally` entry). An exceptional edge carries the values at the start of
//! its source block: an event that raises has not completed, so its own
//! write has not happened. Outside every `try`, an exception leaves the scope
//! (the raise exit), and no value flows along it.
//!
//! `finally` bodies are built once. Every path that enters one (fallthrough,
//! exception, `return`, `break`, `continue`) records its continuation, and the
//! body's end dispatches to all of them. That merge is sound and loses only
//! the correlation between entry path and continuation.

use crate::closed_world::scope::{ScopeId, ScopeKind, ScopeTree, Storage};
use crate::facts::intern::{Id, Interner};
use crate::tree::{Ctx, Node, NodeId, Tree};

/// A name, interned once per module table (I4: the solve compares ids).
pub type NameId = Id<Box<str>>;

/// The names of one module table.
pub type Names = Interner<Box<str>>;

/// A dense index of a block in one [`Cfg`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BlockId(pub u32);

impl BlockId {
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

/// One variable of a scope: a name and where it lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Var {
    pub name: NameId,
    pub storage: Storage,
    /// The comprehension whose iteration target this is, for a comprehension
    /// built inline in its parent's graph; `None` otherwise.
    pub isolate: Option<NodeId>,
}

impl Var {
    /// Whether a callback may change this variable between two of the
    /// scope's own events (a memory location, `rsolve.core.design.md` 5.4).
    pub fn is_memory(&self) -> bool {
        matches!(self.storage, Storage::Global | Storage::Cell(_))
    }
}

/// What an effect point is, for the solve's transfer functions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffectKind {
    /// A call, operator dispatch, attribute or subscript access, iteration
    /// step or other operation that may run Python code.
    Operation,
    /// An `import` or `from ... import`.
    Import,
    /// `await`, `yield` or `yield from`: other code runs while suspended.
    Suspend,
    /// A context manager's `__enter__` or `__exit__`.
    Context,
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

/// The graph of one scope.
#[derive(Clone, Debug)]
pub struct Cfg {
    pub scope: ScopeId,
    pub blocks: Vec<Block>,
    pub entry: BlockId,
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

/// An enclosing `finally` (or `with` exit) that a jump must pass through.
struct FinallyFrame {
    entry: BlockId,
    continuations: Vec<BlockId>,
    /// Loop depth when the frame was entered: a `break` or `continue` to a
    /// loop outside it passes through the frame.
    loop_depth: usize,
}

struct Builder<'t> {
    tree: &'t Tree,
    names: &'t mut Names,
    scopes: &'t ScopeTree,
    scope: ScopeId,
    blocks: Vec<Block>,
    current: BlockId,
    /// Innermost handler for raised exceptions, if inside a `try` body.
    handler: Option<BlockId>,
    loops: Vec<LoopTargets>,
    finals: Vec<FinallyFrame>,
    /// Comprehensions built inline: their targets are isolated variables.
    isolates: Vec<(NodeId, Vec<Box<str>>)>,
}

/// Build the graph of one scope.
///
/// Requires: `scope` is a scope of `scopes`, built from `tree`. Ensures:
/// every event of the scope's own code appears once, in evaluation order;
/// nested scopes contribute only their enclosing expressions and a
/// [`Event::Define`]; list, set and dict comprehensions are built inline
/// (PEP 709 semantics: targets isolated, walrus targets bound outside),
/// generator expressions are nested scopes.
pub fn build(tree: &Tree, scopes: &ScopeTree, scope: ScopeId, names: &mut Names) -> Cfg {
    let mut builder = Builder {
        tree,
        names,
        scopes,
        scope,
        blocks: Vec::new(),
        current: BlockId(0),
        handler: None,
        loops: Vec::new(),
        finals: Vec::new(),
        isolates: Vec::new(),
    };
    let entry = builder.new_block();
    builder.current = entry;
    let info = scopes.scope(scope);
    match info.kind {
        ScopeKind::Module => {
            if let Node::Module { body } = tree.node(info.node) {
                let body = body.clone();
                builder.statements(&body);
            }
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
            let body = regions.body.clone();
            match tree.node(info.node) {
                Node::Lambda { .. } => {
                    for expression in body {
                        builder.expression(expression);
                    }
                }
                _ => builder.statements(&body),
            }
            builder.terminate(Terminator::Return);
        }
        ScopeKind::Comprehension => {
            builder.comprehension_body(info.node, true);
            builder.terminate(Terminator::Return);
        }
    }
    Cfg {
        scope,
        blocks: builder.blocks,
        entry,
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
            self.block().terminator = terminator;
        }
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
        match self.handler {
            None => self.block().events.push(event),
            Some(handler) => {
                if !self.block().events.is_empty() {
                    let next = self.new_block();
                    self.goto(next);
                    self.start(next);
                }
                self.block().events.push(event);
                self.block().exception = Some(handler);
                let next = self.new_block();
                self.goto(next);
                self.start(next);
            }
        }
    }

    fn effect(&mut self, node: NodeId, kind: EffectKind) {
        self.event(Event::Effect { node, kind });
    }

    fn var(&mut self, name: &str) -> Var {
        let id = self.names.intern(name.into());
        for (comprehension, targets) in self.isolates.iter().rev() {
            if targets.iter().any(|target| &**target == name) {
                return Var {
                    name: id,
                    storage: Storage::Fast,
                    isolate: Some(*comprehension),
                };
            }
        }
        Var {
            name: id,
            storage: self.scopes.storage(self.scope, name),
            isolate: None,
        }
    }

    fn read(&mut self, name: &str, node: NodeId) {
        let var = self.var(name);
        self.event(Event::Read { var, node });
    }

    fn write(&mut self, name: &str, node: NodeId) {
        let var = self.var(name);
        self.event(Event::Write { var, node });
    }

    fn delete(&mut self, name: &str, node: NodeId) {
        let var = self.var(name);
        self.event(Event::Delete { var, node });
    }

    fn parameters(&mut self) {
        let node = self.scopes.scope(self.scope).node;
        let args = match self.tree.node(node) {
            Node::FunctionDef { args, .. } | Node::Lambda { args, .. } => *args,
            _ => return,
        };
        for parameter in crate::lexical::parameter_nodes(self.tree, args) {
            if let Node::Arg { arg, .. } = self.tree.node(parameter) {
                let arg = arg.clone();
                self.write(&arg, parameter);
            }
        }
    }

    fn statements(&mut self, body: &[NodeId]) {
        for &statement in body {
            self.statement(statement);
        }
    }

    /// Route a jump through every `finally` between here and its target.
    /// `loop_depth` is the depth of the loop a `break` or `continue` targets;
    /// `None` (return, raise) passes every enclosing frame.
    fn jump(&mut self, target: Terminator, loop_depth: Option<usize>) {
        let passes: Vec<usize> = self
            .finals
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
            self.finals[index].continuations.push(continuation);
            continuation = self.finals[index].entry;
        }
        self.goto(continuation);
    }

    fn statement(&mut self, statement: NodeId) {
        let tree = self.tree;
        match tree.node(statement) {
            Node::FunctionDef { name, .. } | Node::ClassDef { name, .. } => {
                let name = name.clone();
                self.definition(statement);
                self.write(&name, statement);
            }
            Node::Return { value } => {
                if let Some(value) = *value {
                    self.expression(value);
                }
                self.jump(Terminator::Return, None);
            }
            Node::Delete { targets } => {
                for target in targets.clone() {
                    self.target(target, true);
                }
            }
            Node::Assign { targets, value, .. } => {
                let (targets, value) = (targets.clone(), *value);
                self.expression(value);
                for target in targets {
                    self.target(target, false);
                }
            }
            Node::TypeAlias { name, .. } => {
                // The value runs lazily; only the binding happens here.
                let name = *name;
                self.effect(statement, EffectKind::Operation);
                self.target(name, false);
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
                let eager = self.scopes.eager_annotations && !self.scopes.future_annotations;
                match value {
                    Some(value) => {
                        self.expression(value);
                        self.target(target, false);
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
            }
            Node::For {
                target,
                iter,
                body,
                orelse,
                ..
            } => {
                let (target, iter, body, orelse) = (*target, *iter, body.clone(), orelse.clone());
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
                self.target(target, false);
                self.loops.push(LoopTargets { head, after });
                self.statements(&body);
                self.loops.pop();
                self.goto(head);
                self.start(done);
                self.statements(&orelse);
                self.goto(after);
                self.start(after);
            }
            Node::While { test, body, orelse } => {
                let (test, body, orelse) = (*test, body.clone(), orelse.clone());
                let head = self.new_block();
                self.goto(head);
                self.start(head);
                let then = self.new_block();
                let done = self.new_block();
                let after = self.new_block();
                self.condition(test, then, done);
                self.start(then);
                self.loops.push(LoopTargets { head, after });
                self.statements(&body);
                self.loops.pop();
                self.goto(head);
                self.start(done);
                self.statements(&orelse);
                self.goto(after);
                self.start(after);
            }
            Node::If { test, body, orelse } => {
                let (test, body, orelse) = (*test, body.clone(), orelse.clone());
                let then = self.new_block();
                let otherwise = self.new_block();
                let after = self.new_block();
                self.condition(test, then, otherwise);
                self.start(then);
                self.statements(&body);
                self.goto(after);
                self.start(otherwise);
                self.statements(&orelse);
                self.goto(after);
                self.start(after);
            }
            Node::With { items, body, .. } => {
                let (items, body) = (items.clone(), body.clone());
                self.with_items(&items, &body);
            }
            Node::Match { subject, cases } => {
                let (subject, cases) = (*subject, cases.clone());
                self.expression(subject);
                let after = self.new_block();
                for case in cases {
                    let Node::MatchCase {
                        pattern,
                        guard,
                        body,
                    } = tree.node(case)
                    else {
                        continue;
                    };
                    let (pattern, guard, body) = (*pattern, *guard, body.clone());
                    let matched = self.new_block();
                    let next = self.new_block();
                    self.pattern(pattern);
                    self.terminate(Terminator::Branch {
                        test: pattern,
                        then: matched,
                        orelse: next,
                    });
                    self.start(matched);
                    if let Some(guard) = guard {
                        let body_block = self.new_block();
                        self.condition(guard, body_block, next);
                        self.start(body_block);
                    }
                    self.statements(&body);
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
                let (body, handlers, orelse, finalbody) = (
                    body.clone(),
                    handlers.clone(),
                    orelse.clone(),
                    finalbody.clone(),
                );
                self.try_statement(&body, &handlers, &orelse, &finalbody);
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
                for alias in names.clone() {
                    self.effect(alias, EffectKind::Import);
                    let bound = tree.import_binding(alias).to_owned();
                    self.write(&bound, alias);
                }
            }
            Node::ImportFrom { names, .. } => {
                let names = names.clone();
                self.effect(statement, EffectKind::Import);
                for alias in names {
                    let Node::Alias { name, asname } = tree.node(alias) else {
                        continue;
                    };
                    if &**name == "*" {
                        // A star import writes names the solve computes.
                        self.effect(alias, EffectKind::Import);
                        continue;
                    }
                    let bound = asname.clone().unwrap_or_else(|| name.clone());
                    self.write(&bound, alias);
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

    /// A raise goes to the innermost handler, else through any `finally`,
    /// else out of the scope.
    fn raise(&mut self) {
        match self.handler {
            Some(handler) => self.goto(handler),
            None => self.jump(Terminator::Raise, None),
        }
    }

    fn definition(&mut self, node: NodeId) {
        if let Some(scope) = self.scopes.scope_of(node)
            && let Some(regions) = &self.scopes.scope(scope).regions
        {
            for expression in regions.enclosing.clone() {
                self.expression(expression);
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

    fn try_statement(
        &mut self,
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
            self.finals.push(FinallyFrame {
                entry,
                continuations: Vec::new(),
                loop_depth: self.loops.len(),
            });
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
                if let Some(frame) = self.finals.last_mut() {
                    frame.continuations.push(reraise);
                }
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
        // The body.
        let body_start = self.new_block();
        self.goto(body_start);
        self.start(body_start);
        self.handler = Some(dispatch);
        self.statements(body);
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
        let normal_exit = match finally_entry {
            Some(entry) => {
                if let Some(frame) = self.finals.last_mut() {
                    frame.continuations.push(after);
                }
                entry
            }
            None => after,
        };
        self.goto(normal_exit);
        // Handlers: tested in order; the last miss is unhandled.
        if !handlers.is_empty() {
            self.start(dispatch);
            for &handler in handlers {
                let Node::ExceptHandler { type_, name, body } = self.tree.node(handler) else {
                    continue;
                };
                let (type_, name, handler_body) = (*type_, name.clone(), body.clone());
                let matched = self.new_block();
                let next = self.new_block();
                match type_ {
                    Some(type_) => {
                        self.expression(type_);
                        self.terminate(Terminator::Branch {
                            test: type_,
                            then: matched,
                            orelse: next,
                        });
                    }
                    None => self.goto(matched),
                }
                self.start(matched);
                if let Some(name) = &name {
                    self.write(name, handler);
                }
                self.statements(&handler_body);
                if let Some(name) = &name {
                    // `except E as e:` deletes `e` at the handler's end.
                    self.delete(name, handler);
                }
                self.goto(normal_exit);
                self.start(next);
            }
            self.goto(unhandled);
        }
        self.handler = outer_handler;
        // The finally body: built once, dispatching to every continuation.
        if let Some(entry) = finally_entry {
            let frame = self.finals.pop().expect("the finally frame");
            self.start(entry);
            self.statements(finalbody);
            let mut continuations = frame.continuations;
            continuations.dedup();
            self.terminate(Terminator::Dispatch(continuations));
        }
        self.start(after);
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
            self.target(target, false);
        }
        // The exit runs on every path out of the body; on an exception it may
        // swallow it (continue after the statement) or re-raise.
        let exit = self.new_block();
        let after = self.new_block();
        let outer_handler = self.handler;
        self.finals.push(FinallyFrame {
            entry: exit,
            continuations: vec![after],
            loop_depth: self.loops.len(),
        });
        let reraise = self.new_block();
        self.blocks[reraise.index()].terminator = match outer_handler {
            Some(handler) => Terminator::Goto(handler),
            None => Terminator::Raise,
        };
        if let Some(frame) = self.finals.last_mut() {
            frame.continuations.push(reraise);
        }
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
        let frame = self.finals.pop().expect("the with frame");
        self.start(exit);
        self.effect(first, EffectKind::Context);
        let mut continuations = frame.continuations;
        continuations.dedup();
        self.terminate(Terminator::Dispatch(continuations));
        self.start(after);
    }

    /// A conditional: evaluate `test` with short-circuit edges.
    fn condition(&mut self, test: NodeId, then: BlockId, orelse: BlockId) {
        match self.tree.node(test) {
            Node::BoolOp { op, values } => {
                let (op, values) = (*op, values.clone());
                let last = values.len() - 1;
                for (index, value) in values.into_iter().enumerate() {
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
                self.terminate(Terminator::Branch { test, then, orelse });
            }
        }
    }

    fn augmented(&mut self, target: NodeId, value: NodeId) {
        let tree = self.tree;
        match tree.node(target) {
            Node::Name { id, .. } => {
                let id = id.clone();
                self.read(&id, target);
                self.expression(value);
                self.effect(target, EffectKind::Operation);
                self.write(&id, target);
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
    fn target(&mut self, target: NodeId, delete: bool) {
        let tree = self.tree;
        match tree.node(target) {
            Node::Name { id, .. } => {
                let id = id.clone();
                if delete {
                    self.delete(&id, target);
                } else {
                    self.write(&id, target);
                }
            }
            Node::Attribute { .. } | Node::Subscript { .. } => {
                self.target_operands(target);
                self.effect(target, EffectKind::Operation);
            }
            Node::Tuple { elts, .. } | Node::List { elts, .. } => {
                let elts = elts.clone();
                if !delete {
                    // Unpacking iterates the value.
                    self.effect(target, EffectKind::Operation);
                }
                for element in elts {
                    self.target(element, delete);
                }
            }
            Node::Starred { value, .. } => {
                let value = *value;
                self.target(value, delete);
            }
            _ => self.expression(target),
        }
    }

    fn pattern(&mut self, pattern: NodeId) {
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
                for child in patterns.clone() {
                    self.pattern(child);
                }
            }
            Node::MatchMapping {
                keys,
                patterns,
                rest,
            } => {
                let (keys, patterns, rest) = (keys.clone(), patterns.clone(), rest.clone());
                for key in keys {
                    self.expression(key);
                }
                self.effect(pattern, EffectKind::Operation);
                for child in patterns {
                    self.pattern(child);
                }
                if let Some(rest) = rest {
                    self.write(&rest, pattern);
                }
            }
            Node::MatchClass {
                cls,
                patterns,
                kwd_patterns,
                ..
            } => {
                let (cls, patterns, kwd_patterns) = (*cls, patterns.clone(), kwd_patterns.clone());
                self.expression(cls);
                self.effect(pattern, EffectKind::Operation);
                for child in patterns.into_iter().chain(kwd_patterns) {
                    self.pattern(child);
                }
            }
            Node::MatchStar { name } => {
                if let Some(name) = name.clone() {
                    self.write(&name, pattern);
                }
            }
            Node::MatchAs {
                pattern: inner,
                name,
            } => {
                let (inner, name) = (*inner, name.clone());
                if let Some(inner) = inner {
                    self.pattern(inner);
                }
                if let Some(name) = name {
                    self.write(&name, pattern);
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
        let (tail, generators): (Vec<NodeId>, Vec<NodeId>) = match tree.node(node) {
            Node::ListComp { elt, generators }
            | Node::SetComp { elt, generators }
            | Node::GeneratorExp { elt, generators } => (vec![*elt], generators.clone()),
            Node::DictComp {
                key,
                value,
                generators,
            } => (
                std::iter::once(*key).chain(*value).collect(),
                generators.clone(),
            ),
            _ => return,
        };
        let mut targets = Vec::new();
        for &generator in &generators {
            if let Node::Comprehension { target, .. } = tree.node(generator) {
                for child in tree.walk(*target) {
                    if let Node::Name {
                        id,
                        ctx: Ctx::Store,
                    } = tree.node(child)
                    {
                        targets.push(id.clone());
                    }
                }
            }
        }
        if !nested {
            self.isolates.push((node, targets));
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
            let (target, iter, ifs) = (*target, *iter, ifs.clone());
            if index > 0 || !nested {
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
            self.target(target, false);
            for test in ifs {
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
        if !nested {
            self.isolates.pop();
        }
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
            Node::Name { id, ctx } => {
                let id = id.clone();
                match ctx {
                    Ctx::Load => self.read(&id, node),
                    Ctx::Store => self.write(&id, node),
                    Ctx::Del => self.delete(&id, node),
                }
            }
            Node::NamedExpr { target, value } => {
                let (target, value) = (*target, *value);
                self.expression(value);
                self.target(target, false);
            }
            Node::BoolOp { .. } => {
                // Value-producing short circuit: each operand may end it.
                let after = self.new_block();
                if let Node::BoolOp { values, .. } = tree.node(node) {
                    let values = values.clone();
                    let last = values.len() - 1;
                    for (index, value) in values.into_iter().enumerate() {
                        self.expression(value);
                        if index < last {
                            let next = self.new_block();
                            self.terminate(Terminator::Branch {
                                test: value,
                                then: next,
                                orelse: after,
                            });
                            self.start(next);
                        }
                    }
                }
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
            Node::Call { .. }
            | Node::BinOp { .. }
            | Node::UnaryOp { .. }
            | Node::Compare { .. }
            | Node::Attribute { .. }
            | Node::Subscript { .. }
            | Node::FormattedValue { .. }
            | Node::Interpolation { .. }
            | Node::Starred { .. } => {
                tree.node(node)
                    .for_each_child(|child| self.expression(child));
                let pure_not = matches!(
                    tree.node(node),
                    Node::UnaryOp {
                        op: ruff_python_ast::UnaryOp::Not,
                        ..
                    }
                );
                if !pure_not {
                    self.effect(node, EffectKind::Operation);
                }
            }
            Node::Lambda { .. } => self.definition(node),
            _ => tree
                .node(node)
                .for_each_child(|child| self.expression(child)),
        }
    }
}
