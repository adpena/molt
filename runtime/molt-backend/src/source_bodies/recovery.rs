//! Refusals share the source program's lexical regions and reaching definitions.
//! Only a refused activation needs a dependency graph. No diagnostic temporary
//! can be published or passed to the verifier.
use super::{
    Backing, BodyRefusal, Emitter, Lowered, NodeId, Operand, ProgramSource, RefusalSite,
    StatementExit, Tree,
};
use molt_discovery::closed_world::program::BindingFact;
use molt_discovery::closed_world::scope::FinallyExit;
use molt_ir::deterministic_hash::HashSet;
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefusalOrigin {
    Root,
    Derived(NodeId),
    NotExamined(NodeId, u32),
}

impl RefusalOrigin {
    pub fn unopened_nodes(self) -> Option<u32> {
        if let Self::NotExamined(_, count) = self {
            Some(count)
        } else {
            None
        }
    }
    pub fn source(self) -> Option<NodeId> {
        match self {
            Self::Root => None,
            Self::Derived(id) | Self::NotExamined(id, _) => Some(id),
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
    pub(super) fn clear(&mut self, collect: Option<&mut Self>) {
        if let Some(all) = collect {
            all.words.resize(all.words.len().max(self.words.len()), 0);
            for &index in &self.touched {
                all.words[index] |= self.words[index];
            }
        }
        for index in self.touched.drain(..) {
            self.words[index] = 0;
        }
    }
}

impl Emitter<'_> {
    // A rejected body is never published. Its following siblings still need
    // the enclosing lexical homes and exception destination during diagnosis.
    pub(super) fn scoped<T>(&mut self, emit: impl FnOnce(&mut Self) -> Lowered<T>) -> Lowered<T> {
        let slots = self.inline_slots.len();
        let protected = self.protected_homes.len();
        let regions = self.regions.len();
        let depth = self.loop_depth;
        let outer = self.exception_label;
        let homes = self.homes.clone();
        let result = emit(self);
        if result.is_err() {
            while self.inline_slots.len() > slots {
                self.pop_inline_home();
            }
            self.protected_homes.truncate(protected);
            self.regions.truncate(regions);
            self.loop_depth = depth;
            self.exception_label = outer;
            self.homes = homes;
        }
        result
    }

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
            if let super::Node::Try { finalbody, .. } = self.tree.node(id)
                && finalbody.contains(&child)
            {
                // Any copy can diagnose the suite. Only a copy has its plan.
                let _ = self.finally_copy(id, Some(FinallyExit::Normal), |emitter| {
                    emitter.examine(child);
                    Ok(())
                });
            } else {
                self.examine(child);
            }
        }
    }

    /// Lower one child of a refused site to find its independent causes.
    fn examine(&mut self, child: NodeId) {
        if self
            .namespace
            .as_ref()
            .expect("source activation")
            .declarations
            .entered
            .contains(child)
        {
            return;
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

pub(super) fn resolve(
    source: &ProgramSource,
    entered: &Entered,
    roots: Vec<RefusalSite>,
) -> Vec<RefusalSite> {
    let tree = source.tree();
    let mut sites = Vec::new();
    let mut reached = HashSet::default();
    let mut reported = std::collections::BTreeSet::new();
    let mut work = VecDeque::new();
    for root in roots {
        if !reported.insert((root.node, root.cause)) {
            continue;
        }
        let fact = BindingFact::Site(root.node);
        if reached.insert(fact) {
            work.push_back((fact, root));
        }
        sites.push(root);
    }
    while let Some((fact, root)) = work.pop_front() {
        let mut mark = |next: BindingFact| {
            if reached.insert(next) {
                if let BindingFact::Site(node) = next
                    && entered.contains(node)
                {
                    sites.push(RefusalSite {
                        node,
                        cause: root.cause,
                        origin: RefusalOrigin::Derived(root.node),
                    });
                }
                work.push_back((next, root));
            }
        };
        if !entered.words.is_empty() {
            for &consumer in source.binding_uses(fact) {
                mark(consumer);
            }
        }
        if let BindingFact::Site(node) = fact {
            // Binding nodes (e.g. WithItem) and read-modify-write targets
            // need not be lowering entry points. Only reporting uses that bit.
            if let Some(parent) = tree.parent(node)
                && (!molt_discovery::lexical::is_definition(tree, parent)
                    || molt_discovery::lexical::regions(
                        tree,
                        parent,
                        source.lexical_scopes().annotation_execution,
                    )
                    .enclosing
                    .contains(&node))
            {
                mark(BindingFact::Site(parent));
            }
        }
    }
    // An unopened lexical region supplied no observation of its statements.
    // Preserve that distinction even for nested definitions.
    // A separately refused nested owner owns its own unopened suite.
    // Seed all boundaries before traversal so order cannot change the counts.
    let mut counted: HashSet<_> = reported.into_iter().map(|(node, _)| node).collect();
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
        let mut count = 0;
        while let Some(node) = pending.pop() {
            if entered.contains(node) || !counted.insert(node) {
                continue;
            }
            if tree.node(node).is_stmt() || tree.node(node).is_expr() {
                count += 1;
            }
            pending.extend(tree.children(node));
        }
        if count > 0 {
            sites.push(RefusalSite {
                node: failed.node,
                cause: failed.cause,
                origin: RefusalOrigin::NotExamined(failed.node, count),
            });
        }
    }
    sites
}

#[cfg(test)]
mod tests {
    use super::*;
    use molt_discovery::closed_world::cfg::{Event, WriteSource};
    use molt_discovery::{Ctx, Node, TargetMinor};

    // Select only the final read for publication. Every intermediate site,
    // including the binding itself, is deliberately outside the entered set.
    macro_rules! fixture {
        (Value) => {
            "x = seed\ny = x"
        };
        (Element) => {
            "x, z = seed\ny = x"
        };
        (Iteration) => {
            "for x in seed:\n    y = x"
        };
        (ContextEnter) => {
            "with f(seed) as x:\n    y = x"
        };
        (Parameter) => {
            "def f(x):\n    return x"
        };
        (Definition) => {
            "def x(): pass\ny = x"
        };
        (Import) => {
            "import leaf as x\ny = x"
        };
        (Exception) => {
            "try: f()\nexcept Exception as x:\n    y = x"
        };
        (Augmented) => {
            "x += seed\ny = x"
        };
        (Pattern) => {
            "match seed:\n    case [x]: y = x"
        };
        (TypeAlias) => {
            "type x = int\ny = x"
        };
        (NamespaceItem) => {
            "globals().setdefault('x', seed)\ny = x"
        };
        (Receiver) => {
            "x = []\nx.append(seed)\ny = x"
        };
    }

    macro_rules! cases {
        ($( $(#[$attr:meta])* $name:ident($ty:ty), )+) => {$(
            #[test]
            #[allow(non_snake_case)]
            fn $name() {
                let text = fixture!($name);
                let source = ProgramSource::parse(text, TargetMinor::from_minor(15).unwrap()).unwrap();
                let tree = source.tree();
                let binding = source.table().graphs.iter().flat_map(|graph| &graph.cfg().blocks)
                    .flat_map(|block| &block.events).find_map(|event| {
                        if let Event::Write{node,source:WriteSource::$name(_),..} = event {Some(*node)} else {None}
                    }).expect("fixture must exercise its binding kind");
                let load = |name: &str| (0..tree.len() as u32).map(NodeId)
                    .filter(|&id| matches!(tree.node(id), Node::Name{id, ctx:Ctx::Load} if id.as_ref()==name))
                    .max_by_key(|&id|tree.line(id));
                let root = load("seed").unwrap_or(binding);
                let read = load("x").unwrap();
                let mut entered = Entered::default();
                entered.enter(read,tree.len());
                let sites = resolve(&source,&entered,vec![RefusalSite{cause:BodyRefusal::Closure, node:root,origin:RefusalOrigin::Root}]);
                assert!(sites.iter().any(|site|site.node==read && site.origin==RefusalOrigin::Derived(root)),"{text} {sites:?}");
            }
        )+};
    }
    molt_discovery::write_sources!(cases);
}
