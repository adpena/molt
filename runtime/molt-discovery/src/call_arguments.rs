//! The call instruction and operand order are properties of the source site.
//! Discovery observes the same interleaved effects that emission executes.

use crate::symtable::ModuleImports;
use crate::{Node, NodeId, Tree};

pub const STACK_USE_GUIDELINE: usize = 30;

pub enum Step<'a> {
    Evaluate(NodeId),
    Positional(usize),
    Star {
        index: usize,
        materialize_tuple: bool,
    },
    Named(usize, &'a str),
    KeywordStar(usize),
}

/// CPython codegen.c, maybe_optimize_method_call and codegen_call_helper.
/// A method call can stay on the stack beyond the ordinary keyword bound.
pub fn expanded(
    tree: &Tree,
    func: NodeId,
    args: &[NodeId],
    keywords: &[NodeId],
    imports: &ModuleImports,
) -> bool {
    if args
        .iter()
        .any(|&id| matches!(tree.node(id), Node::Starred { .. }))
        || keywords
            .iter()
            .any(|&id| matches!(tree.node(id), Node::Keyword { arg: None, .. }))
    {
        return true;
    }
    if args.len() + 2 * keywords.len() <= STACK_USE_GUIDELINE {
        return false;
    }
    if let Node::Attribute { value, .. } = tree.node(func)
        && args.len() + keywords.len() + usize::from(!keywords.is_empty()) < STACK_USE_GUIDELINE
    {
        return matches!(tree.node(*value), Node::Name {id, ..} if imports.defined_at_module_level(id));
    }
    true
}

/// Each index addresses the evaluated operands, positionals before keywords.
/// A sole star remains below the keyword mapping until CALL_FUNCTION_EX.
/// Evaluate each run of explicit keywords before its merge can raise.
pub fn steps<'a>(
    tree: &'a Tree,
    args: &'a [NodeId],
    keywords: &'a [NodeId],
) -> impl Iterator<Item = Step<'a>> {
    let deferred = matches!(args, [id] if matches!(tree.node(*id), Node::Starred { .. }));
    let positional = args.iter().enumerate().flat_map(move |(index, &id)| {
        let (value, push) = match tree.node(id) {
            Node::Starred { value, .. } => (
                *value,
                (!deferred).then_some(Step::Star {
                    index,
                    materialize_tuple: false,
                }),
            ),
            _ => (id, Some(Step::Positional(index))),
        };
        std::iter::once(Step::Evaluate(value)).chain(push)
    });
    let keyword = move |index: usize| {
        let Node::Keyword { arg, value } = tree.node(keywords[index]) else {
            unreachable!("call keyword")
        };
        (arg.as_deref(), *value)
    };
    let (mut evaluated, mut merged) = (0, 0);
    let named = std::iter::from_fn(move || {
        if evaluated < keywords.len() {
            let (name, value) = keyword(evaluated);
            if evaluated == merged || name.is_some() && keyword(merged).0.is_some() {
                evaluated += 1;
                return Some(Step::Evaluate(value));
            }
        }
        if merged == evaluated {
            return None;
        }
        let index = args.len() + merged;
        let (name, _) = keyword(merged);
        merged += 1;
        Some(match name {
            Some(key) => Step::Named(index, key),
            None => Step::KeywordStar(index),
        })
    });
    positional
        .chain(named)
        .chain(deferred.then_some(Step::Star {
            index: 0,
            materialize_tuple: true,
        }))
}
