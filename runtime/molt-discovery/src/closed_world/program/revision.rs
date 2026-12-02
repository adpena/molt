//! Correspondence of source coordinates in intact module statements.
//! Caller-authenticated bytes determine the two line boundaries. Every
//! retained node must match its kind, nesting, order and translated span.
use crate::{Node, NodeId, SourceKey, Tree};
use std::collections::BTreeSet;

pub struct SourceCorrespondence {
    pub retained_lines: Vec<u32>,
    pub added_call_statements: Vec<SourceKey>,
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
        lower::lower_module(parsed.parsed.syntax(), text)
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
}
