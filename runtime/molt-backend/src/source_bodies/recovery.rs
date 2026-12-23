//! Refusals share the source program's lexical regions and reaching definitions.
//! Only a refused activation needs a dependency graph. No diagnostic temporary
//! can be published or passed to the verifier.
use super::{
    Backing, BodyRefusal, Emitter, Lowered, NodeId, Operand, ProgramSource, RefusalSite, ScopeId,
    StatementExit, Tree,
};
use molt_discovery::closed_world::{
    cfg::{Cfg, Event, Var, WriteSource},
    ssa::{EventRef, ValueDef, ValueId},
};
use molt_ir::deterministic_hash::{HashMap, HashSet};
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefusalOrigin {
    Root,
    Derived(NodeId),
    NotExamined(NodeId),
}

impl RefusalOrigin {
    pub fn source(self) -> Option<NodeId> {
        match self {
            Self::Root => None,
            Self::Derived(id) | Self::NotExamined(id) => Some(id),
        }
    }
}

// One allocation per admitted tree, reused across callable owners. Only reset
// words touched by the preceding activation, never clear the whole tree per body.
#[derive(Default)]
pub(super) struct Entered {
    words: Vec<u64>,
    touched: Vec<usize>,
}

impl Entered {
    fn enter(&mut self, id: NodeId, size: usize) {
        if self.words.is_empty() {
            self.words.resize(size.div_ceil(64), 0);
        }
        let index = id.index() / 64;
        if self.words[index] == 0 {
            self.touched.push(index);
        }
        self.words[index] |= 1 << (id.index() % 64);
    }
    fn contains(&self, id: NodeId) -> bool {
        self.words
            .get(id.index() / 64)
            .is_some_and(|word| word & (1 << (id.index() % 64)) != 0)
    }
    pub(super) fn clear(&mut self) {
        for index in self.touched.drain(..) {
            self.words[index] = 0;
        }
    }
}

impl Emitter<'_> {
    pub(super) fn enter_site(&mut self, id: NodeId) -> usize {
        let ns = self.namespace.as_mut().expect("source activation");
        ns.declarations.entered.enter(id, self.tree.len());
        ns.declarations.refusals.len()
    }

    pub(super) fn refusal_count(&self) -> usize {
        self.namespace
            .as_ref()
            .expect("source activation")
            .declarations
            .refusals
            .len()
    }

    pub(super) fn failure_since(&self, checkpoint: usize) -> Option<RefusalSite> {
        self.namespace
            .as_ref()?
            .declarations
            .refusals
            .get(checkpoint)
            .copied()
    }

    pub(super) fn take_refusals(&mut self) -> Option<Vec<RefusalSite>> {
        let ns = self.namespace.as_mut()?;
        if ns.declarations.refusals.is_empty() {
            return None;
        }
        Some(resolve(
            self.source,
            &ns.declarations.entered,
            std::mem::take(&mut ns.declarations.refusals),
        ))
    }

    pub(super) fn record_failure(&mut self, id: NodeId, cause: BodyRefusal) {
        // An already rejected child explicitly unwinds its publication.
        // All other errors are new causes, even if an operand also failed.
        if cause != BodyRefusal::ActivationDependency {
            let node = cause.site(id);
            self.namespace
                .as_mut()
                .expect("source activation")
                .declarations
                .refusals
                .push(RefusalSite {
                    node,
                    cause,
                    origin: RefusalOrigin::Root,
                });
        }
    }

    fn remaining(&mut self, id: NodeId) {
        let children = if molt_discovery::lexical::is_definition(self.tree, id) {
            molt_discovery::lexical::regions(
                self.tree,
                id,
                self.source.lexical_scopes().annotation_execution,
            )
            .enclosing
        } else {
            self.tree.children(id)
        };
        for child in children {
            if self
                .namespace
                .as_ref()
                .expect("source activation")
                .declarations
                .entered
                .contains(child)
            {
                continue;
            }
            let node = self.tree.node(child);
            if node.is_stmt() {
                let _ = self.statement(child);
            } else if node.is_expr()
                && !matches!(
                    node,
                    super::Node::Name {
                        ctx: super::Ctx::Store | super::Ctx::Del,
                        ..
                    } | super::Node::Attribute {
                        ctx: super::Ctx::Store | super::Ctx::Del,
                        ..
                    } | super::Node::Subscript {
                        ctx: super::Ctx::Store | super::Ctx::Del,
                        ..
                    } | super::Node::Tuple {
                        ctx: super::Ctx::Store | super::Ctx::Del,
                        ..
                    } | super::Node::List {
                        ctx: super::Ctx::Store | super::Ctx::Del,
                        ..
                    } | super::Node::Starred { .. }
                        | super::Node::FormattedValue { .. }
                )
            {
                let _ = self.expression(child);
            } else {
                self.remaining(child);
            }
        }
    }

    pub(super) fn finish_expression(
        &mut self,
        id: NodeId,
        before: usize,
        value: Lowered<Operand>,
    ) -> Lowered<Operand> {
        match value {
            Ok(mut operand) => {
                if let Some(site) = self.failure_since(before) {
                    operand.backing = Backing::Refused(site.node);
                }
                Ok(operand)
            }
            Err(cause) => {
                self.record_failure(id, cause);
                self.remaining(id);
                let root = self
                    .failure_since(before)
                    .expect("refused expression has a source");
                Ok(Operand {
                    backing: Backing::Refused(root.node),
                    ..Operand::owned(self.temp())
                })
            }
        }
    }

    pub(super) fn finish_statement(
        &mut self,
        id: NodeId,
        value: Lowered<StatementExit>,
    ) -> Lowered<StatementExit> {
        match value {
            Ok(exit) => Ok(exit),
            Err(cause) => {
                self.record_failure(id, cause);
                self.remaining(id);
                Ok(StatementExit::Normal)
            }
        }
    }
}

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
enum Fact {
    Site(NodeId),
    Value(ScopeId, ValueId),
    Capture(NodeId, Var),
}

fn event(cfg: &Cfg, at: EventRef) -> &Event {
    &cfg.blocks[at.block.index()].events[at.index as usize]
}

fn write_input(cfg: &Cfg, mut source: WriteSource) -> Option<NodeId> {
    loop {
        match source {
            WriteSource::Element(target) => source = *cfg.target_sources.get(&target)?,
            WriteSource::Value(node)
            | WriteSource::Iteration(node)
            | WriteSource::ContextEnter(node)
            | WriteSource::Definition(node)
            | WriteSource::Import(node)
            | WriteSource::Augmented(node)
            | WriteSource::Pattern(node)
            | WriteSource::TypeAlias(node)
            | WriteSource::NamespaceItem(node) => return Some(node),
            WriteSource::Parameter(_) | WriteSource::Exception(_) | WriteSource::Receiver(_) => {
                return None;
            }
        }
    }
}

// A write names the new value, never the displaced value. An import,
// parameter, handler, capture or ordinary rebinding therefore kills the
// prior origin. Phi operands already include loop and exception edges.
fn uses(source: &ProgramSource, entered: &Entered) -> HashMap<Fact, Vec<Fact>> {
    if entered.touched.is_empty() {
        return HashMap::default();
    }
    let table = source.table();
    let tree = source.tree();
    let mut uses = HashMap::<Fact, Vec<Fact>>::default();
    let mut edge = |from, to| uses.entry(from).or_default().push(to);
    for graph in &table.graphs {
        let cfg = graph.cfg();
        let scope = cfg.scope;
        let owner = table.scopes.scope(scope).node;
        if scope != ScopeId::MODULE
            && !entered.contains(owner)
            && !cfg.blocks.iter().any(|block| {
                block
                    .events
                    .iter()
                    .any(|event| matches!(event,Event::Read{node,..} if entered.contains(*node)))
            })
        {
            continue;
        }
        let ssa = graph.ssa();
        let val = |id| Fact::Value(scope, id);
        for &(at, id) in &ssa.reads {
            let Event::Read { var, node } = *event(cfg, at) else {
                unreachable!("SSA read event")
            };
            if !entered.contains(node) {
                continue;
            }
            if molt_discovery::lexical::is_definition(tree, node) {
                edge(val(id), Fact::Capture(node, var));
            } else {
                edge(val(id), Fact::Site(node));
            }
        }
        for &id in &ssa.order {
            let to = val(id);
            match *ssa.value(id) {
                ValueDef::Entry(var) => edge(Fact::Capture(owner, *ssa.var(var)), to),
                ValueDef::Phi { operands, .. } => {
                    for &input in ssa.phi_operands(operands) {
                        edge(val(input), to);
                    }
                }
                ValueDef::Clobber { prev, .. } => edge(val(prev), to),
                ValueDef::Write(at) => {
                    let Event::Write { node, source, .. } = *event(cfg, at) else {
                        unreachable!("SSA write event")
                    };
                    if let Some(input) = write_input(cfg, source) {
                        edge(Fact::Site(input), to);
                    }
                    if source.binds() {
                        edge(Fact::Site(node), to);
                        if let Some(parent) = tree.parent(node)
                            && tree.node(parent).is_expr()
                        {
                            edge(Fact::Site(parent), to);
                        }
                    } else if let Some(prev) = ssa.displaced(at) {
                        edge(val(prev), to);
                    }
                }
                ValueDef::Delete(_) | ValueDef::Unreachable => {}
            }
        }
    }
    uses
}

pub(super) fn resolve(
    source: &ProgramSource,
    entered: &Entered,
    roots: Vec<RefusalSite>,
) -> Vec<RefusalSite> {
    let tree = source.tree();
    let mut sites = Vec::new();
    let mut reached = HashSet::default();
    let mut work = VecDeque::new();
    for root in roots {
        let fact = Fact::Site(root.node);
        if reached.insert(fact) {
            work.push_back((fact, root));
        } else if sites.contains(&root) {
            continue;
        }
        sites.push(root);
    }
    let uses = uses(source, entered);
    while let Some((fact, root)) = work.pop_front() {
        let mut mark = |next: Fact| {
            if reached.insert(next) {
                if let Fact::Site(node) = next {
                    sites.push(RefusalSite {
                        node,
                        cause: root.cause,
                        origin: RefusalOrigin::Derived(root.node),
                    });
                }
                work.push_back((next, root));
            }
        };
        if let Some(consumers) = uses.get(&fact) {
            for &consumer in consumers {
                mark(consumer);
            }
        }
        if let Fact::Site(node) = fact {
            let mut cursor = node;
            while let Some(parent) = tree.parent(cursor) {
                if entered.contains(parent) {
                    mark(Fact::Site(parent));
                    break;
                }
                cursor = parent;
            }
        }
    }
    // An unopened lexical region supplied no observation of its statements.
    // Preserve that distinction even for nested definitions.
    for site in 0..sites.len() {
        let failed = sites[site];
        if failed.origin != RefusalOrigin::Root {
            continue;
        }
        let mut pending = if failed.node == Tree::ROOT {
            tree.children(failed.node)
        } else if molt_discovery::lexical::is_definition(tree, failed.node) {
            let regions = molt_discovery::lexical::regions(
                tree,
                failed.node,
                source.lexical_scopes().annotation_execution,
            );
            regions
                .body
                .into_iter()
                .chain(regions.annotations)
                .collect()
        } else {
            continue;
        };
        while let Some(node) = pending.pop() {
            if entered.contains(node) {
                continue;
            }
            if (tree.node(node).is_stmt() || tree.node(node).is_expr())
                && reached.insert(Fact::Site(node))
            {
                sites.push(RefusalSite {
                    node,
                    cause: failed.cause,
                    origin: RefusalOrigin::NotExamined(failed.node),
                });
            }
            pending.extend(tree.children(node));
        }
    }
    sites
}
