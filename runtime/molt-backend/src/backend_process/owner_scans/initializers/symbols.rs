//! Reserve one compiled symbol per callable or inline class code owner.

use molt_discovery::{Node, NodeId, SourceKey, Tree};
use std::collections::{BTreeMap, BTreeSet};

/// Use the existing compiled-module prefix supplied by the program. A symbol
/// base must be unique without a spelling approximation. Source constructs
/// outside the initializer emitter's domain are refused during lowering.
pub(super) fn reserve(tree: &Tree, module_prefix: &str) -> Option<BTreeMap<SourceKey, String>> {
    let Node::Module { body } = tree.node(Tree::ROOT) else {
        return None;
    };
    let mut occupied = BTreeSet::new();
    let mut symbols = BTreeMap::new();
    let mut add = |site: NodeId, base: String| -> Option<()> {
        if base.is_empty() || base.contains('.') || !occupied.insert(base.clone()) {
            return None;
        }
        symbols.insert(tree.source_key(site), format!("{module_prefix}{base}"));
        Some(())
    };
    for &owner in body {
        match tree.node(owner) {
            Node::FunctionDef { name, .. } => add(owner, name.to_string())?,
            Node::ClassDef { name, body, .. } => {
                add(owner, format!("{name}__class_body"))?;
                for &site in body {
                    if matches!(tree.node(site), Node::FunctionDef { .. }) {
                        let method = tree.definition_name(site)?;
                        add(site, format!("{name}_{method}"))?;
                    }
                }
            }
            _ => (),
        }
    }
    Some(symbols)
}

#[cfg(test)]
mod tests {
    use super::*;
    use molt_discovery::TargetMinor;
    use molt_discovery::closed_world::program::ProgramSource;

    #[test]
    fn code_symbols_reserve_source_owners_before_emitting_module_effects() {
        let module = ProgramSource::parse(
            "def read():\n    return 7\nclass Owner:\n    def __private(self):\n        return 8\n",
            TargetMinor::Py315,
        )
        .unwrap();
        let tree = module.tree();
        let Node::Module { body } = tree.node(Tree::ROOT) else {
            unreachable!();
        };
        let Node::ClassDef { body: children, .. } = tree.node(body[1]) else {
            unreachable!();
        };
        let symbols = reserve(tree, "py.provider.").unwrap();
        assert_eq!(symbols[&tree.source_key(body[0])], "py.provider.read");
        assert_eq!(
            symbols[&tree.source_key(body[1])],
            "py.provider.Owner__class_body"
        );
        assert_eq!(
            symbols[&tree.source_key(children[0])],
            "py.provider.Owner___private"
        );
        let clash = ProgramSource::parse(
            "def Owner_method():\n    pass\nclass Owner:\n    def method(self):\n        pass\n",
            TargetMinor::Py315,
        )
        .unwrap();
        assert!(reserve(clash.tree(), "py.provider.").is_none());
    }
}
