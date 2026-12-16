//! Reserve one compiled symbol per callable or inline class code owner.

use molt_discovery::closed_world::program::ProgramSource;
use molt_discovery::closed_world::scan::FunctionKind;
use molt_discovery::{Node, NodeId, SourceKey, Tree};
use std::collections::{BTreeMap, BTreeSet};

/// Reserve a slot for each source occurrence, including multiple definitions
/// of the same class attribute. The compiled name is independent of the
/// visible Python binding. Stateful entries reserve their poll symbol too.
pub(in crate::backend_process::owner_scans) fn reserve(
    source: &ProgramSource,
    module_prefix: &str,
) -> Option<BTreeMap<SourceKey, String>> {
    let tree = source.tree();
    let Node::Module { body } = tree.node(Tree::ROOT) else {
        return None;
    };
    let mut occupied = BTreeSet::new();
    let mut symbols = BTreeMap::new();
    let mut add = |site: NodeId, base: String, stateful: bool| -> Option<()> {
        if base.is_empty() || base.contains('.') {
            return None;
        }
        let mut candidate = base.clone();
        for suffix in 1_usize.. {
            if !occupied.contains(&candidate)
                && (!stateful || !occupied.contains(&format!("{candidate}_poll")))
            {
                break;
            }
            candidate = format!("{base}_{suffix}");
        }
        if stateful {
            occupied.insert(format!("{candidate}_poll"));
        }
        occupied.insert(candidate.clone());
        symbols.insert(tree.source_key(site), format!("{module_prefix}{candidate}"));
        Some(())
    };
    // Module function reservations are visible before initializer effects.
    for &site in body {
        if let Node::FunctionDef { name, .. } = tree.node(site) {
            let kind = source.callable_kind(site)?;
            add(site, name.to_string(), kind != FunctionKind::Sync)?;
        }
    }
    let mut suites = vec![(None, body.iter())];
    while let Some((prefix, statements)) = suites.last_mut() {
        let Some(&site) = statements.next() else {
            suites.pop();
            continue;
        };
        match tree.node(site) {
            Node::FunctionDef { name, body, .. } => {
                let base = match prefix.as_ref() {
                    Some(prefix) => format!("{prefix}_{}", tree.definition_name(site)?),
                    None => name.to_string(),
                };
                if tree.parent(site) != Some(Tree::ROOT) {
                    let kind = source.callable_kind(site)?;
                    add(site, base.clone(), kind != FunctionKind::Sync)?;
                }
                suites.push((Some(base), body.iter()));
            }
            Node::ClassDef { name, body, .. } => {
                let base = if let Some(prefix) = prefix.as_ref() {
                    format!("{prefix}_{name}")
                } else {
                    name.to_string()
                };
                add(site, format!("{base}__class_body"), false)?;
                suites.push((Some(base), body.iter()));
            }
            Node::With { body, .. }
            | Node::ExceptHandler { body, .. }
            | Node::MatchCase { body, .. }
            | Node::Match { cases: body, .. } => {
                let prefix = prefix.clone();
                suites.push((prefix, body.iter()));
            }
            Node::Try {
                body,
                handlers,
                orelse,
                finalbody,
                ..
            } => {
                let prefix = prefix.clone();
                for suite in [finalbody, orelse, handlers, body] {
                    suites.push((prefix.clone(), suite.iter()));
                }
            }
            Node::If { body, orelse, .. }
            | Node::For { body, orelse, .. }
            | Node::While { body, orelse, .. } => {
                let prefix = prefix.clone();
                suites.push((prefix.clone(), orelse.iter()));
                suites.push((prefix, body.iter()));
            }
            _ => (),
        }
    }
    for scope in source
        .lexical_scopes()
        .nested_scopes(molt_discovery::closed_world::scope::ScopeId::MODULE)
    {
        let site = scope.node;
        if matches!(
            tree.node(site),
            Node::Lambda { .. } | Node::GeneratorExp { .. }
        ) {
            let kind = source.callable_kind(site)?;
            add(
                site,
                format!("$v{}", site.index()),
                kind != FunctionKind::Sync,
            )?;
        }
    }
    Some(symbols)
}

#[cfg(test)]
mod tests {
    use super::*;
    use molt_discovery::TargetMinor;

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
        let symbols = reserve(&module, "py.provider.").unwrap();
        assert_eq!(symbols[&tree.source_key(body[0])], "py.provider.read");
        assert_eq!(
            symbols[&tree.source_key(body[1])],
            "py.provider.Owner__class_body"
        );
        assert_eq!(
            symbols[&tree.source_key(children[0])],
            "py.provider.Owner___private"
        );
        let rebinding = ProgramSource::parse(
            concat!(
                "class Owner:\n",
                "    def method(self): yield 7\n",
                "    @wrap\n",
                "    def method(self): return 8\n",
                "    def method_poll(self): return 9\n",
                "def Owner_method(): pass\n",
                "def Owner_method_1_poll(): pass\n",
            ),
            TargetMinor::Py315,
        )
        .unwrap();
        let tree = rebinding.tree();
        let Node::Module { body } = tree.node(Tree::ROOT) else {
            unreachable!();
        };
        let Node::ClassDef { body: methods, .. } = tree.node(body[0]) else {
            unreachable!();
        };
        let symbols = reserve(&rebinding, "py.provider.").unwrap();
        assert_eq!(
            symbols[&tree.source_key(methods[0])],
            "py.provider.Owner_method_2"
        );
        assert_eq!(
            symbols[&tree.source_key(methods[1])],
            "py.provider.Owner_method_1"
        );
        assert_eq!(
            symbols[&tree.source_key(methods[2])],
            "py.provider.Owner_method_poll"
        );
        assert_eq!(
            symbols[&tree.source_key(body[1])],
            "py.provider.Owner_method"
        );
        assert_eq!(
            symbols[&tree.source_key(body[2])],
            "py.provider.Owner_method_1_poll"
        );
    }
}
