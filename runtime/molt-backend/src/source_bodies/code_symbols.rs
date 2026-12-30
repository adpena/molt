//! Reserve one compiled symbol per code object a module source declares:
//! callables, inline class bodies, type parameter scopes and the evaluators
//! CPython compiles for annotations and type values.

use molt_discovery::closed_world::program::ProgramSource;
use molt_discovery::closed_world::scan::FunctionKind;
use molt_discovery::closed_world::scope::{ScopeId, ScopeKind};
use molt_discovery::{Node, NodeId, SourceKey, Tree};
use std::collections::{BTreeMap, BTreeSet};

/// A code object a module's source declares, as the symbol reservation
/// keys it. The module body itself keeps the initializer symbol.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum CodeSite {
    /// A `def`, `lambda`, generator expression or class body.
    Definition(SourceKey),
    /// The annotation or type-value function CPython compiles for this
    /// owner (PEP 649 `__annotate__`, PEP 695 evaluators). Its code object
    /// is a constant of the owner's enclosing code, the module included.
    Evaluator(SourceKey),
    /// The scope that CPython compiles around a generic class, function or
    /// alias (PEP 695 `<generic parameters of X>`).
    TypeParameters(SourceKey),
}

/// Reserve a slot for each source occurrence, including multiple definitions
/// of the same class attribute. The compiled name is independent of the
/// visible Python binding. Stateful entries reserve their poll symbol too.
pub fn reserve_code_symbols(
    source: &ProgramSource,
    module_prefix: &str,
) -> Option<BTreeMap<CodeSite, String>> {
    let tree = source.tree();
    let Node::Module { body } = tree.node(Tree::ROOT) else {
        return None;
    };
    let definition = |site: NodeId| CodeSite::Definition(tree.source_key(site));
    let mut occupied = BTreeSet::new();
    let mut symbols = BTreeMap::new();
    let mut add = |site: CodeSite, base: String, stateful: bool| -> Option<()> {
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
        symbols
            .insert(site, format!("{module_prefix}{candidate}"))
            .is_none()
            .then_some(())
    };
    // Module function reservations are visible before initializer effects.
    for &site in body {
        if let Node::FunctionDef { name, .. } = tree.node(site) {
            let kind = source.callable_kind(site)?;
            add(
                definition(site),
                name.to_string(),
                kind != FunctionKind::Sync,
            )?;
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
                    add(definition(site), base.clone(), kind != FunctionKind::Sync)?;
                }
                suites.push((Some(base), body.iter()));
            }
            Node::ClassDef { name, body, .. } => {
                let base = if let Some(prefix) = prefix.as_ref() {
                    format!("{prefix}_{name}")
                } else {
                    name.to_string()
                };
                add(definition(site), format!("{base}__class_body"), false)?;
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
            Node::Module { .. }
            | Node::Return { .. }
            | Node::Delete { .. }
            | Node::Assign { .. }
            | Node::TypeAlias { .. }
            | Node::AugAssign { .. }
            | Node::AnnAssign { .. }
            | Node::Raise { .. }
            | Node::Assert { .. }
            | Node::Import { .. }
            | Node::ImportFrom { .. }
            | Node::Global { .. }
            | Node::Nonlocal { .. }
            | Node::Expr { .. }
            | Node::Pass
            | Node::Break
            | Node::Continue
            | expressions!()
            | Node::Comprehension { .. }
            | Node::Arguments { .. }
            | Node::Arg { .. }
            | Node::Keyword { .. }
            | Node::Alias { .. }
            | Node::WithItem { .. }
            | patterns!()
            | type_parameters!() => (),
        }
    }
    for scope in source.lexical_scopes().nested_scopes(ScopeId::MODULE) {
        // A deferred evaluator and the expression it evaluates can share
        // an anchor. Only the callable scope owns the definition slot.
        let site = scope.node;
        if matches!(
            (scope.kind, tree.node(site)),
            (ScopeKind::Function, Node::Lambda { .. })
                | (ScopeKind::Comprehension, Node::GeneratorExp { .. })
        ) {
            let kind = source.callable_kind(site)?;
            add(
                definition(site),
                format!("$v{}", site.index()),
                kind != FunctionKind::Sync,
            )?;
        }
    }
    // An evaluator is its own code object: a constant of its owner's
    // enclosing code (the module's, for module annotations). No identifier
    // can spell `$`, so these names never meet a source definition.
    for owner in source.type_evaluator_owners() {
        add(
            CodeSite::Evaluator(tree.source_key(owner)),
            format!("$e{}", owner.index()),
            false,
        )?;
    }
    for owner in source.type_parameter_owners() {
        add(
            CodeSite::TypeParameters(tree.source_key(owner)),
            format!("$t{}", owner.index()),
            false,
        )?;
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
        let symbols = reserve_code_symbols(&module, "py.provider.").unwrap();
        assert_eq!(
            symbols[&CodeSite::Definition(tree.source_key(body[0]))],
            "py.provider.read"
        );
        assert_eq!(
            symbols[&CodeSite::Definition(tree.source_key(body[1]))],
            "py.provider.Owner__class_body"
        );
        assert_eq!(
            symbols[&CodeSite::Definition(tree.source_key(children[0]))],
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
        let symbols = reserve_code_symbols(&rebinding, "py.provider.").unwrap();
        assert_eq!(
            symbols[&CodeSite::Definition(tree.source_key(methods[0]))],
            "py.provider.Owner_method_2"
        );
        assert_eq!(
            symbols[&CodeSite::Definition(tree.source_key(methods[1]))],
            "py.provider.Owner_method_1"
        );
        assert_eq!(
            symbols[&CodeSite::Definition(tree.source_key(methods[2]))],
            "py.provider.Owner_method_poll"
        );
        assert_eq!(
            symbols[&CodeSite::Definition(tree.source_key(body[1]))],
            "py.provider.Owner_method"
        );
        assert_eq!(
            symbols[&CodeSite::Definition(tree.source_key(body[2]))],
            "py.provider.Owner_method_1_poll"
        );
    }
}
