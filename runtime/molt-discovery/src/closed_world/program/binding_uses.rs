//! Reverse edges of the lexical SSA graph, shared by all activations of
//! one source revision. AST parent traversal belongs to the consumer.
use super::{ProgramSource, ScopeId};
use crate::closed_world::{
    cfg::{Cfg, Event, Var, WriteSource},
    ssa::{EventRef, ValueDef, ValueId},
};
use crate::tree::NodeId;
use std::collections::HashMap;

/// A source event, reaching value, or closure capture in this revision.
#[derive(Clone, Copy, Hash, PartialEq, Eq)]
pub enum BindingFact {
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
            | WriteSource::Receiver(node)
            | WriteSource::NamespaceItem(node) => return Some(node),
            WriteSource::Parameter(_) | WriteSource::Exception(_) => {
                return None;
            }
        }
    }
}

// A write names the new value, never the displaced value. An import,
// parameter, handler, capture or ordinary rebinding therefore kills the
// prior origin. Phi operands already include loop and exception edges.
pub(super) fn uses(source: &ProgramSource) -> HashMap<BindingFact, Vec<BindingFact>> {
    let table = source.table();
    let tree = source.tree();
    let mut uses = HashMap::<BindingFact, Vec<BindingFact>>::default();
    let mut edge = |from, to| uses.entry(from).or_default().push(to);
    for graph in &table.graphs {
        let cfg = graph.cfg();
        let scope = cfg.scope;
        let owner = table.scopes.scope(scope).node;
        let ssa = graph.ssa();
        let val = |id| BindingFact::Value(scope, id);
        for &(at, id) in &ssa.reads {
            let Event::Read { var, node } = *event(cfg, at) else {
                unreachable!("SSA read event")
            };
            if crate::lexical::is_definition(tree, node) {
                edge(val(id), BindingFact::Capture(node, var));
            } else {
                edge(val(id), BindingFact::Site(node));
            }
        }
        for &id in &ssa.order {
            let to = val(id);
            match *ssa.value(id) {
                ValueDef::Entry(var) => edge(BindingFact::Capture(owner, *ssa.var(var)), to),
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
                        edge(BindingFact::Site(input), to);
                    }
                    if source.binds() {
                        edge(BindingFact::Site(node), to);
                        if let Some(parent) = tree.parent(node)
                            && tree.node(parent).is_expr()
                        {
                            edge(BindingFact::Site(parent), to);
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
