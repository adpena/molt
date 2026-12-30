//! Execution regions (`python_lexical_scope.python_execution_regions`): the
//! nodes one scan unit's execution evaluates, in evaluation order, with the
//! context-manager protocol phases between them.
//!
//! The traversal is syntactic: a definition contributes only its immediate
//! regions (decorators, defaults, bases, a class body, an inline
//! comprehension, a generator expression's first iterable); static truth
//! prunes an `if`, a conditional expression, a `while` and a boolean
//! operator; an assignment evaluates its value before its targets; a `with`
//! enters its items in order and exits them in reverse.

use crate::closed_world::transfer::ModuleEvaluation;
use crate::facts::result::DemandPhase;
use crate::lexical::AnnotationExecution;
use crate::tree::{Node, NodeId, Tree};

/// What a region does with its node (`PythonExecutionRegion.phase`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionPhase {
    Evaluate,
    /// A context-manager protocol step of a `with` item's context value.
    Context(DemandPhase),
}

/// Whether a scope evaluates annotations itself (`module`, `class`) or not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RegionScope {
    Namespace,
    Function,
}

/// The execution regions of `roots`, the body of the unit being scanned
/// (`_source_body`), in evaluation order.
///
/// Requires: `roots` belong to `evaluation`'s tree. Ensures: deferred
/// definition bodies never appear; each node appears once per phase.
pub fn execution_regions(
    tree: &Tree,
    evaluation: &mut ModuleEvaluation<'_>,
    roots: &[NodeId],
    module_unit: bool,
    annotation_execution: AnnotationExecution,
) -> Vec<(NodeId, RegionPhase)> {
    execution_regions_with_truth(tree, roots, module_unit, annotation_execution, |node| {
        evaluation.truth(node)
    })
}

pub(super) fn execution_regions_with_truth(
    tree: &Tree,
    roots: &[NodeId],
    module_unit: bool,
    annotation_execution: AnnotationExecution,
    truth: impl FnMut(NodeId) -> Option<bool>,
) -> Vec<(NodeId, RegionPhase)> {
    let mut regions = Vec::new();
    visit_regions(
        tree,
        roots,
        module_unit,
        annotation_execution,
        RegionExtent::ExecutedUnit,
        truth,
        |node, phase| regions.push((node, phase)),
    );
    regions
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum RegionExtent {
    ExecutedUnit,
    LoweringInventory,
}

/// Lowering needs the definitions it may publish, including dormant bodies.
/// This projection reads their lexical regions without claiming activation.
pub(super) fn visit_import_regions(
    tree: &Tree,
    evaluation: &mut ModuleEvaluation<'_>,
    roots: &[NodeId],
    annotation_execution: AnnotationExecution,
    extent: RegionExtent,
    mut visit: impl FnMut(NodeId),
) {
    visit_regions(
        tree,
        roots,
        true,
        annotation_execution,
        extent,
        |node| evaluation.truth(node),
        |node, phase| {
            if phase == RegionPhase::Evaluate {
                visit(node);
            }
        },
    );
}

fn visit_regions(
    tree: &Tree,
    roots: &[NodeId],
    module_unit: bool,
    annotation_execution: AnnotationExecution,
    extent: RegionExtent,
    mut truth: impl FnMut(NodeId) -> Option<bool>,
    mut visit: impl FnMut(NodeId, RegionPhase),
) {
    let scope = if module_unit {
        RegionScope::Namespace
    } else {
        RegionScope::Function
    };
    let mut pending: Vec<(NodeId, RegionScope, RegionPhase)> = roots
        .iter()
        .rev()
        .map(|&node| (node, scope, RegionPhase::Evaluate))
        .collect();
    while let Some((node, scope, phase)) = pending.pop() {
        visit(node, phase);
        if phase != RegionPhase::Evaluate {
            continue;
        }
        let children: Vec<NodeId> = match tree.node(node) {
            Node::FunctionDef { .. }
            | Node::Lambda { .. }
            | Node::ClassDef { .. }
            | Node::TypeAlias { .. }
            | Node::ListComp { .. }
            | Node::SetComp { .. }
            | Node::DictComp { .. }
            | Node::GeneratorExp { .. } => {
                let (immediate, deferred) =
                    crate::lexical::evaluation_regions(tree, node, annotation_execution);
                if extent == RegionExtent::LoweringInventory {
                    pending.extend(
                        deferred
                            .into_iter()
                            .rev()
                            .map(|child| (child, RegionScope::Function, RegionPhase::Evaluate)),
                    );
                }
                let body: std::collections::HashSet<NodeId> =
                    if matches!(tree.node(node), Node::ClassDef { .. }) {
                        crate::lexical::regions(tree, node, annotation_execution)
                            .body
                            .into_iter()
                            .collect()
                    } else {
                        Default::default()
                    };
                for &child in immediate.iter().rev() {
                    let scope = if body.contains(&child) {
                        RegionScope::Namespace
                    } else {
                        scope
                    };
                    pending.push((child, scope, RegionPhase::Evaluate));
                }
                continue;
            }
            Node::If { test, body, orelse } => {
                let mut children = vec![*test];
                match truth(*test) {
                    Some(true) => children.extend(body),
                    Some(false) => children.extend(orelse),
                    None => children.extend(body.iter().chain(orelse)),
                }
                children
            }
            Node::IfExp { test, body, orelse } => match truth(*test) {
                Some(true) => vec![*test, *body],
                Some(false) => vec![*test, *orelse],
                None => vec![*test, *body, *orelse],
            },
            Node::While { test, body, orelse } => {
                let mut children = vec![*test];
                if truth(*test) != Some(false) {
                    children.extend(body);
                }
                children.extend(orelse);
                children
            }
            Node::BoolOp { op, values } => {
                // A value whose truth ends the chain leaves the rest unrun.
                let stop = match op {
                    ruff_python_ast::BoolOp::And => false,
                    ruff_python_ast::BoolOp::Or => true,
                };
                let mut children = Vec::new();
                for (index, &value) in values.iter().enumerate() {
                    children.push(value);
                    match truth(value) {
                        Some(truth) if truth == stop => break,
                        Some(_) => {}
                        None => {
                            children.extend(&values[index + 1..]);
                            break;
                        }
                    }
                }
                children
            }
            Node::AnnAssign {
                target,
                annotation,
                value,
                ..
            } => {
                let mut children = match value {
                    Some(value) => vec![*value, *target],
                    None => vec![*target],
                };
                if scope == RegionScope::Namespace && annotation_execution.is_eager() {
                    children.push(*annotation);
                }
                children
            }
            Node::Assign { targets, value, .. } => std::iter::once(*value)
                .chain(targets.iter().copied())
                .collect(),
            Node::NamedExpr { target, value } => vec![*value, *target],
            Node::With {
                is_async,
                items,
                body,
            } => {
                let (enter, exit, unpack) = if *is_async {
                    (
                        DemandPhase::AsyncContextEnter,
                        DemandPhase::AsyncContextExit,
                        DemandPhase::AsyncContextUnpack,
                    )
                } else {
                    (
                        DemandPhase::ContextEnter,
                        DemandPhase::ContextExit,
                        DemandPhase::ContextUnpack,
                    )
                };
                let mut scheduled = Vec::new();
                let mut contexts = Vec::new();
                for &item in items {
                    let Node::WithItem {
                        context_expr,
                        optional_vars,
                    } = tree.node(item)
                    else {
                        continue;
                    };
                    contexts.push(*context_expr);
                    scheduled.push((*context_expr, RegionPhase::Evaluate));
                    scheduled.push((*context_expr, RegionPhase::Context(enter)));
                    if let Some(target) = optional_vars {
                        if matches!(tree.node(*target), Node::Tuple { .. } | Node::List { .. }) {
                            scheduled.push((*context_expr, RegionPhase::Context(unpack)));
                        }
                        scheduled.push((*target, RegionPhase::Evaluate));
                    }
                }
                scheduled.extend(body.iter().map(|&child| (child, RegionPhase::Evaluate)));
                for &context in contexts.iter().rev() {
                    scheduled.push((context, RegionPhase::Context(exit)));
                }
                for &(child, phase) in scheduled.iter().rev() {
                    pending.push((child, scope, phase));
                }
                continue;
            }
            ast => {
                let start = pending.len();
                ast.for_each_child(|child| pending.push((child, scope, RegionPhase::Evaluate)));
                pending[start..].reverse();
                continue;
            }
        };
        pending.extend(
            children
                .into_iter()
                .rev()
                .map(|child| (child, scope, RegionPhase::Evaluate)),
        );
    }
}
