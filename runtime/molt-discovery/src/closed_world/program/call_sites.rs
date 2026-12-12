//! Resolve the coordinates retained in native IR to one call in this source.
//! Multiline calls can have identical starts and end columns but different ends.
use super::ProgramSource;
use crate::closed_world::table::ModuleTable;
use crate::tree::{Node, SourceKey, Tree};
use std::collections::HashMap;

pub(super) struct CallSites(HashMap<(SourceKey, u32), Vec<SourceKey>>);
impl CallSites {
    pub(super) fn new(tree: &Tree, table: &ModuleTable) -> Self {
        let mut lines = HashMap::<_, Vec<_>>::new();
        for node in tree.walk(Tree::ROOT) {
            if matches!(tree.node(node), Node::Call { .. }) {
                let owner = tree.source_key(table.scopes.scope(table.owner(node)).node);
                let source = tree.source_key(node);
                lines.entry((owner, source.line)).or_default().push(source);
            }
        }
        Self(lines)
    }
}

impl ProgramSource {
    /// The lexical owner is this generation's executing scope. Retain every
    /// supplied coordinate and require exactly one matching Call node.
    pub fn resolve_call_site(
        &self,
        owner: SourceKey,
        line: u32,
        col: Option<u32>,
        end_col: Option<u32>,
    ) -> Option<SourceKey> {
        let sites = self
            .call_sites
            .get_or_init(|| CallSites::new(self.tree(), self.table()));
        let mut matches = sites.0.get(&(owner, line))?.iter().filter(|site| {
            col.is_none_or(|column| site.col == column)
                && end_col.is_none_or(|column| site.end_col == column)
        });
        let source = *matches.next()?;
        matches.next().is_none().then_some(source)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TargetMinor;

    #[test]
    fn source_site_requires_one_call_in_the_executing_scope_and_generation() {
        let source = ProgramSource::parse(
            "value = f(\n    x\n)(\n    y\n)\ndef use():\n    return target(\n        x,\n    )\n",
            TargetMinor::Py312,
        )
        .unwrap();
        let tree = source.tree();
        let module = tree.source_key(Tree::ROOT);
        let function = tree
            .walk(Tree::ROOT)
            .into_iter()
            .find(|&node| matches!(tree.node(node), Node::FunctionDef { .. }))
            .map(|id| tree.source_key(id))
            .unwrap();
        assert!(
            source
                .resolve_call_site(module, 1, Some(8), Some(1))
                .is_none()
        );
        assert!(
            source
                .resolve_call_site(module, 7, Some(11), Some(5))
                .is_none()
        );
        let expected = SourceKey {
            line: 7,
            col: 11,
            end_line: 9,
            end_col: 5,
            kind: crate::SourceKind::Call,
        };
        assert_eq!(
            source.resolve_call_site(function, 7, Some(11), Some(5)),
            Some(expected)
        );
        assert!(
            source
                .resolve_call_site(function, 7, Some(11), Some(7))
                .is_none()
        );
    }
}
