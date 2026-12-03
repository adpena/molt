//! Correspondence of source coordinates in intact statements and expressions.
//! Caller-authenticated bytes determine the two line boundaries. Every
//! retained node must match its kind, nesting, order and translated span.
use crate::tree::Ctx;
use crate::{Node, NodeId, SourceKey, Tree};
use std::collections::{BTreeMap, BTreeSet};

pub struct SourceCorrespondence {
    pub retained_lines: Vec<u32>,
    pub added_call_statements: Vec<SourceKey>,
}

pub struct FunctionBodyCorrespondence {
    pub owner: (SourceKey, SourceKey),
    pub subexpressions: Vec<(SourceKey, SourceKey)>,
}

/// A body-only edit can move its owner's end and the untouched suffix.
/// Inside the edit, only independently matched expressions have a coordinate.
pub fn match_function_body_edit(
    prior: (&Tree, &str),
    revised: (&Tree, &str),
    start: u32,
    old_suffix: u32,
    new_suffix: u32,
) -> Option<FunctionBodyCorrespondence> {
    let (old, old_text) = prior;
    let (current, new_text) = revised;
    let (Node::Module { body: old_body }, Node::Module { body: new_body }) =
        (old.node(Tree::ROOT), current.node(Tree::ROOT))
    else {
        return None;
    };
    if start == 0 || old_suffix < start || new_suffix < start || old_body.len() != new_body.len() {
        return None;
    }
    let edited = |tree: &Tree, text: &str, node: NodeId, suffix: u32| {
        let key = tree.source_key(node);
        let Node::FunctionDef { body, .. } = tree.node(node) else {
            return false;
        };
        // The physical header must be intact. A changed last statement
        // can move the owner's end without preserving any of that line.
        key.line < start
            && suffix <= key.end_line.saturating_add(1)
            && body.first().is_some_and(|stmt| {
                let first = tree.source_key(*stmt);
                key.line < first.line
                    && (first.line < start
                        || first.line == start
                            && text.lines().nth((start - 1) as usize).is_some_and(|line| {
                                line.as_bytes()
                                    .get(..first.col as usize)
                                    .is_some_and(|prefix| {
                                        prefix
                                            .iter()
                                            .all(|&byte| matches!(byte, b' ' | b'\t' | b'\x0c'))
                                    })
                            }))
            })
    };
    let mut edited_owner = None;
    for (&prior, &next) in old_body.iter().zip(new_body) {
        let inside =
            edited(old, old_text, prior, old_suffix) && edited(current, new_text, next, new_suffix);
        if inside {
            let before = old.source_key(prior);
            let after = current.source_key(next);
            if (before.line, before.col, before.kind) != (after.line, after.col, after.kind)
                || edited_owner.replace((prior, next, before, after)).is_some()
            {
                return None;
            }
        }
        let retained = |key: &SourceKey, suffix| {
            let outside = |line| line < start || line >= suffix;
            outside(key.line) && outside(key.end_line)
        };
        let translate = |line| {
            if line >= old_suffix {
                new_suffix.checked_add(line - old_suffix)
            } else {
                Some(line)
            }
        };
        let before = positions(old, prior)
            .into_iter()
            .filter(|(depth, key)| !inside || *depth != 0 && retained(key, old_suffix));
        let after = positions(current, next)
            .into_iter()
            .filter(|(depth, key)| !inside || *depth != 0 && retained(key, new_suffix));
        let expected = before.map(|(depth, mut key)| {
            if !retained(&key, old_suffix) {
                return None;
            }
            key.line = translate(key.line)?;
            key.end_line = translate(key.end_line)?;
            Some((depth, key))
        });
        if !expected.eq(after.map(Some)) {
            return None;
        }
    }
    let (old_owner, new_owner, before, after) = edited_owner?;
    let previous = subscripts(old, old_text, old_owner, start, old_suffix);
    let current = subscripts(current, new_text, new_owner, start, new_suffix);
    let mut subexpressions = BTreeSet::new();
    for (text, previous) in previous {
        if let (Some(old), Some(Some(new))) = (previous, current.get(text))
            && old.as_slice() == new.as_slice()
        {
            subexpressions.extend(old.into_iter().map(|(_, key)| (key, key)));
        }
    }
    Some(FunctionBodyCorrespondence {
        owner: (before, after),
        subexpressions: subexpressions.into_iter().collect(),
    })
}

/// Align a unique, byte-identical load of a subscription and its operands at
/// the same source coordinates. The surrounding statement supplies no proof.
/// Complete current import answers are still compared by the caller.
fn subscripts<'text>(
    tree: &Tree,
    text: &'text str,
    owner: NodeId,
    start: u32,
    suffix: u32,
) -> BTreeMap<&'text str, Option<Vec<(u32, SourceKey)>>> {
    let lines: Vec<_> = text
        .split_inclusive('\n')
        .skip((start - 1) as usize)
        .take((suffix - start) as usize)
        .collect();
    let Node::FunctionDef { body, .. } = tree.node(owner) else {
        return BTreeMap::new();
    };
    let mut pending = body.clone();
    let mut found = BTreeMap::new();
    while let Some(node) = pending.pop() {
        let key = tree.source_key(node);
        if (key.end_line != 0 && key.end_line < start) || key.line >= suffix {
            continue;
        }
        match tree.node(node) {
            Node::FunctionDef { .. }
            | Node::ClassDef { .. }
            | Node::Lambda { .. }
            | Node::ListComp { .. }
            | Node::SetComp { .. }
            | Node::DictComp { .. }
            | Node::GeneratorExp { .. } => continue,
            Node::Subscript {
                value,
                slice,
                ctx: Ctx::Load,
            } if start <= key.line
                && key.line == key.end_line
                && [*value, *slice]
                    .into_iter()
                    .all(|node| matches!(tree.node(node), Node::Name { ctx: Ctx::Load, .. })) =>
            {
                if let Some(source) = lines
                    .get((key.line - start) as usize)
                    .and_then(|line| line.get(key.col as usize..key.end_col as usize))
                {
                    found
                        .entry(source)
                        .and_modify(|previous| *previous = None)
                        .or_insert_with(|| Some(positions(tree, node)));
                }
            }
            _ => {}
        }
        pending.extend(tree.children(node));
    }
    found
}

fn positions(tree: &Tree, node: NodeId) -> Vec<(u32, SourceKey)> {
    let mut found = Vec::new();
    let mut stack = vec![(0, node)];
    while let Some((depth, node)) = stack.pop() {
        found.push((depth, tree.source_key(node)));
        let children = tree.children(node);
        stack.extend(children.into_iter().rev().map(|n| (depth + 1, n)));
    }
    found
}

pub fn match_module_statements(
    old: &Tree,
    current: &Tree,
    before: u32,
    after: u32,
) -> Option<SourceCorrespondence> {
    if before == 0 || after <= before {
        return None;
    }
    let delta = after - before;
    let revised = |line: u32| if line >= before { line + delta } else { line };
    let Node::Module { body } = current.node(Tree::ROOT) else {
        return None;
    };
    let mut retained = Vec::new();
    let mut releases = Vec::new();
    for &stmt in body {
        let pos = current.source_key(stmt);
        if pos.line >= before && pos.end_line < after {
            if let Node::Expr { value } = current.node(stmt)
                && matches!(current.node(*value), Node::Call { .. })
            {
                releases.push(current.source_key(*value));
            }
        } else if pos.end_line < before || pos.line >= after {
            retained.push(stmt);
        } else {
            return None;
        }
    }
    let Node::Module { body } = old.node(Tree::ROOT) else {
        return None;
    };
    if body.len() != retained.len() {
        return None;
    }
    let mut occupied = BTreeSet::new();
    for (&previous, &new) in body.iter().zip(&retained) {
        let expected = positions(old, previous);
        let observed = positions(current, new);
        if expected.len() != observed.len() {
            return None;
        }
        for ((depth, mut key), fresh) in expected.into_iter().zip(observed) {
            occupied.extend([key.line, key.end_line]);
            key.line = revised(key.line);
            key.end_line = revised(key.end_line);
            if (depth, key) != fresh {
                return None;
            }
        }
    }
    let mapping = occupied.into_iter().map(revised).collect::<Vec<_>>();

    Some(SourceCorrespondence {
        retained_lines: mapping,
        added_call_statements: releases,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{TargetMinor, lower, parse_module};

    fn parse(text: &str) -> Tree {
        let parsed = parse_module(text, TargetMinor::Py315).unwrap();
        lower::lower_module(parsed.parsed.syntax(), text, parsed.target)
    }

    #[test]
    fn inserted_statement_preserves_retained_spans_and_identifies_only_expression_results() {
        let old = parse("from src import work\nif enabled:\n    work()\n");
        let current = parse(
            "from src import work\nobserve(1)\nimport new_dependency\nif enabled:\n    work()\n",
        );
        let matched = match_module_statements(&old, &current, 2, 4).unwrap();
        assert_eq!(matched.added_call_statements.len(), 1);
        assert_eq!(matched.added_call_statements[0].line, 2);
        assert_eq!(matched.retained_lines, vec![1, 4, 5]);
    }
    #[test]
    fn new_decorator_or_statements_inside_an_old_suite_refuse_the_module_correspondence() {
        let old = parse("def run():\n    pass\n");
        assert!(
            match_module_statements(&old, &parse("@mark\ndef run():\n    pass\n"), 1, 2).is_none()
        );
        assert!(
            match_module_statements(&old, &parse("def run():\n    observe()\n    pass\n"), 2, 3)
                .is_none()
        );
    }

    #[test]
    fn function_body_correspondence_checks_the_subscription_and_its_operands() {
        let prior = "def read(data, index):\n    try:\n        return data[index]\n    except IndexError:\n        return None\nafter = read\n";
        let revised = prior.replace(
            "return data[index]",
            "item = data[index]\n        return item",
        );
        let old = parse(prior);
        let current = parse(&revised);
        let result =
            match_function_body_edit((&old, prior), (&current, &revised), 3, 4, 5).unwrap();
        assert_eq!(result.subexpressions.len(), 3);
        let mut kinds = result
            .subexpressions
            .iter()
            .map(|(before, after)| {
                assert_eq!(before, after);
                assert_eq!(before.line, 3);
                before.kind
            })
            .collect::<Vec<_>>();
        kinds.sort_unstable();
        assert_eq!(kinds, ["Name", "Name", "Subscript"]);
        let restored =
            match_function_body_edit((&current, &revised), (&old, prior), 3, 5, 4).unwrap();
        assert_eq!(restored.subexpressions, result.subexpressions);
        assert!(match_function_body_edit((&old, prior), (&current, &revised), 1, 4, 5).is_none());

        for replacement in [
            "raise LookupError('edited')",
            "return data[other]",
            "value = data[index]",
        ] {
            let changed = prior.replace("return data[index]", replacement);
            let result =
                match_function_body_edit((&old, prior), (&parse(&changed), &changed), 3, 4, 4)
                    .unwrap();
            assert!(result.subexpressions.is_empty());
        }
        let ambiguous = prior.replace(
            "return data[index]",
            "item = data[index]\n        other = data[index]\n        return item",
        );
        let result =
            match_function_body_edit((&old, prior), (&parse(&ambiguous), &ambiguous), 3, 4, 6)
                .unwrap();
        assert!(result.subexpressions.is_empty());
        let moved = revised.replace("\nafter = read", "\n    after = read");
        assert!(
            match_function_body_edit((&old, prior), (&parse(&moved), &moved), 3, 4, 5).is_none()
        );
    }

    #[test]
    fn inline_body_cannot_admit_an_edit_on_a_multiline_header() {
        let old = "def f(\n    x=1): return x\n";
        let new = old.replace("x=1", "x=2");
        assert!(
            match_function_body_edit((&parse(old), old), (&parse(&new), &new), 2, 3, 3).is_none()
        );
    }

    #[test]
    fn function_body_edit_uses_the_current_owner_end_without_mapping_new_statements() {
        let prior = "def compute(value):\n    return value\n";
        let revised = "def compute(value):\n    changed = value + 1\n    return changed\n";
        let old = parse(prior);
        let result =
            match_function_body_edit((&old, prior), (&parse(revised), revised), 2, 3, 4).unwrap();
        let (before, after) = result.owner;
        assert_eq!((before.line, before.end_line, before.end_col), (1, 2, 16));
        assert_eq!((after.line, after.end_line, after.end_col), (1, 3, 18));
        assert!(result.subexpressions.is_empty());
        let moved = "def compute(value):\n    changed = value + 1\nafter = changed\n";
        assert!(match_function_body_edit((&old, prior), (&parse(moved), moved), 2, 3, 4).is_none());
    }
}
