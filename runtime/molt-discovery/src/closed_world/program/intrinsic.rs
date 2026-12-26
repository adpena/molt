//! Source-local evidence for the stdlib policy. Import resolution, external
//! readers and registered public objects belong to the inventory consumer.
use super::{ProgramSource, SourceAllExports};
use crate::tree::{Ctx, Node, NodeId, SourceKey, Tree};
use std::collections::{BTreeSet, HashSet};

#[derive(Debug, Default, PartialEq, Eq)]
pub struct IntrinsicEvidence {
    pub used: Vec<String>,
    /// Binding, intrinsic, call line and byte column. Chained targets share
    /// one call even when another requirement occurs on the same line.
    pub unread: Vec<(String, String, u32, u32)>,
    pub discarded: Vec<(String, u32)>,
    pub policy_gate: bool,
    pub generated_stub: bool,
    pub facade: Option<Vec<SourceKey>>,
}

fn name(tree: &Tree, node: NodeId) -> Option<&str> {
    match tree.node(node) {
        Node::Name { id, .. } => Some(id),
        _ => None,
    }
}

fn callee(tree: &Tree, node: NodeId) -> Option<&str> {
    match tree.node(node) {
        Node::Attribute { attr, .. } => Some(attr),
        _ => name(tree, node),
    }
}

fn literal(tree: &Tree, node: NodeId) -> Option<&str> {
    match tree.node(node) {
        Node::Constant { value } => value.as_str(),
        _ => None,
    }
}

fn future(tree: &Tree, statement: NodeId) -> bool {
    matches!(tree.node(statement), Node::ImportFrom { module, .. }
        if module.as_deref() == Some("__future__"))
}

fn policy_gate(tree: &Tree, body: &[NodeId]) -> bool {
    let Some((&last, prefix)) = body.split_last() else {
        return false;
    };
    let Node::Raise { exc: Some(exc), .. } = tree.node(last) else {
        return false;
    };
    let raised = match tree.node(*exc) {
        Node::Call { func, .. } => *func,
        _ => *exc,
    };
    callee(tree, raised) == Some("ImportError") && prefix.iter().all(|&id| future(tree, id))
}

fn facade(tree: &Tree, body: &[NodeId]) -> Option<Vec<SourceKey>> {
    let (&last, prefix) = body.split_last()?;
    // A forwarding module may leave exports to its providers. When it
    // declares them itself, each must correspond to exactly one binding.
    let (imports, exports) = match tree.node(last) {
        Node::Assign { targets, value, .. } if matches!(targets.as_slice(), [target] if name(tree, *target) == Some("__all__")) => {
            (prefix, Some(SourceAllExports::literal_names(tree, *value)?))
        }
        Node::ImportFrom { .. } => (body, None),
        _ => return None,
    };
    let mut remaining = exports
        .as_ref()
        .map(|names| names.iter().map(AsRef::as_ref).collect::<HashSet<&str>>());
    if let (Some(remaining), Some(exports)) = (&remaining, &exports)
        && (remaining.is_empty() || remaining.len() != exports.len())
    {
        return None;
    }
    let mut future_names = HashSet::new();
    let mut sites = Vec::new();
    for &statement in imports {
        let Node::ImportFrom { names, level, .. } = tree.node(statement) else {
            return None;
        };
        if *level == 0
            && matches!(tree.node(statement), Node::ImportFrom { module: Some(name), .. }
            if crate::closed_world::scan::is_compiler_intrinsics_module(name))
        {
            // Compiler imports have no forwarding site in the source inventory.
            return None;
        }
        if future(tree, statement) && *level == 0 {
            if !sites.is_empty() {
                return None;
            }
            for &alias in names {
                let Node::Alias { name, asname: None } = tree.node(alias) else {
                    return None;
                };
                if name.as_ref() == "*" {
                    return None;
                }
                future_names.insert(name.as_ref());
            }
            continue;
        }
        for &alias in names {
            let binding = tree.import_binding(alias);
            if future_names.contains(binding)
                || (binding.starts_with("__")
                    && binding.ends_with("__")
                    && (remaining.is_some() || binding != "__all__"))
                || remaining
                    .as_mut()
                    .is_some_and(|names| binding == "*" || !names.remove(binding))
            {
                return None;
            }
        }
        sites.push(tree.source_key(statement));
    }
    (!sites.is_empty() && remaining.is_none_or(|names| names.is_empty())).then_some(sites)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Module,
    Nested,
    ModuleGetattr,
}

#[derive(Default)]
struct Reads<'a> {
    private: HashSet<&'a str>,
    used: BTreeSet<&'a str>,
    pending: Vec<(&'a [NodeId], &'a str, NodeId)>,
    evidence: IntrinsicEvidence,
}

struct Scan<'a> {
    tree: &'a Tree,
    loaders: &'a [String],
    marker: &'a str,
}

impl<'a> Scan<'a> {
    fn requirement(&self, func: NodeId, args: &[NodeId], keywords: &[NodeId]) -> Option<&'a str> {
        let tree = self.tree;
        let loader = callee(tree, func)?;
        if !self.loaders.iter().any(|candidate| candidate == loader) {
            return None;
        }
        let first = args.first().copied().or_else(|| {
            keywords
                .iter()
                .find_map(|&keyword| match tree.node(keyword) {
                    Node::Keyword { arg, value } if arg.as_deref() == Some("name") => Some(*value),
                    _ => None,
                })
        })?;
        literal(tree, first).filter(|s| s.starts_with("molt_"))
    }

    fn record(&self, reads: &mut Reads<'a>, call: NodeId, intrinsic: &'a str, scope: Scope) {
        let tree = self.tree;
        let targets = match tree.parent(call).map(|parent| tree.node(parent)) {
            Some(Node::Expr { .. }) => {
                reads
                    .evidence
                    .discarded
                    .push((intrinsic.into(), tree.line(call)));
                return;
            }
            Some(Node::Assign { targets, value, .. }) if *value == call => targets.as_slice(),
            Some(Node::AnnAssign {
                target,
                value: Some(value),
                ..
            }) if *value == call => std::slice::from_ref(target),
            _ => &[],
        };
        if scope == Scope::Module
            && !targets.is_empty()
            && targets
                .iter()
                .all(|&id| name(tree, id).is_some_and(|s| s.starts_with('_')))
        {
            reads.pending.push((targets, intrinsic, call));
        } else {
            reads.used.insert(intrinsic);
        }
    }

    fn visit(&self, reads: &mut Reads<'a>, id: NodeId, mut scope: Scope, exported: bool) {
        let tree = self.tree;
        let node = tree.node(id);
        let is_all = |id| name(tree, id) == Some("__all__");
        // Only assignment values and positional arguments of __all__ methods
        // contribute strings. Propagate that context through nested expressions.
        let mut export_value = None;
        match node {
            Node::Name { id, ctx: Ctx::Load } if id.starts_with('_') => {
                reads.private.insert(id);
            }
            Node::Constant { value } if exported => {
                if let Some(s) = value.as_str().filter(|s| s.starts_with('_')) {
                    reads.private.insert(s);
                }
            }
            Node::Assign { targets, value, .. } if targets.iter().copied().any(is_all) => {
                export_value = Some(*value);
            }
            Node::AnnAssign { target, value, .. } if is_all(*target) => export_value = *value,
            Node::AugAssign { target, value, .. } if is_all(*target) => export_value = Some(*value),
            Node::Call {
                func,
                args,
                keywords,
            } => {
                if let Some(intrinsic) = self.requirement(*func, args, keywords) {
                    self.record(reads, id, intrinsic, scope);
                }
                let export_args =
                    matches!(tree.node(*func), Node::Attribute { value, .. } if is_all(*value));
                if export_args {
                    self.visit(reads, *func, scope, exported);
                    for &arg in args {
                        self.visit(reads, arg, scope, true);
                    }
                    for &keyword in keywords {
                        self.visit(reads, keyword, scope, exported);
                    }
                    return;
                }
            }
            Node::FunctionDef {
                is_async: false,
                name,
                ..
            } if name.as_ref() == "__getattr__" && tree.parent(id) == Some(Tree::ROOT) => {
                scope = Scope::ModuleGetattr;
            }
            Node::FunctionDef { .. } | Node::Lambda { .. } | Node::ClassDef { .. }
                if scope == Scope::Module =>
            {
                scope = Scope::Nested
            }
            Node::Raise { exc: Some(exc), .. } if scope == Scope::ModuleGetattr => {
                if let Node::Call { func, args, .. } = tree.node(*exc)
                    && callee(tree, *func) == Some("RuntimeError")
                    && args
                        .iter()
                        .any(|&arg| literal(tree, arg).is_some_and(|s| s.contains(self.marker)))
                {
                    reads.evidence.generated_stub = true;
                }
            }
            _ => {}
        }
        node.for_each_child(|child| {
            self.visit(reads, child, scope, exported || export_value == Some(child))
        });
    }
}

impl ProgramSource {
    pub fn intrinsic_evidence(&self, loaders: &[String], stub_marker: &str) -> IntrinsicEvidence {
        let tree = self.tree();
        let Node::Module { body } = tree.node(Tree::ROOT) else {
            unreachable!("program module")
        };
        let scan = Scan {
            tree,
            loaders,
            marker: stub_marker,
        };
        let mut reads = Reads::default();
        scan.visit(&mut reads, Tree::ROOT, Scope::Module, false);
        let mut result = reads.evidence;
        for (targets, intrinsic, call) in reads.pending {
            let bindings = targets
                .iter()
                .map(|&id| name(tree, id).expect("private binding"));
            if bindings.clone().any(|s| reads.private.contains(s)) {
                reads.used.insert(intrinsic);
            } else {
                let at = tree.position(call).expect("loader position");
                result
                    .unread
                    .extend(bindings.map(|s| (s.into(), intrinsic.into(), at.line, at.col)));
            }
        }
        result.used = reads.used.into_iter().map(String::from).collect();
        result.unread.sort_by(|a, b| (a.2, &a.0).cmp(&(b.2, &b.0)));
        result
            .discarded
            .sort_by(|a, b| (a.1, &a.0).cmp(&(b.1, &b.0)));
        let body = match body.as_slice() {
            [first, rest @ ..] if tree.statement_docstring(*first).is_some() => rest,
            body => body,
        };
        result.policy_gate = policy_gate(tree, body);
        result.facade = facade(tree, body);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TargetMinor;

    fn evidence(text: &str) -> IntrinsicEvidence {
        ProgramSource::parse(text, TargetMinor::Py312)
            .unwrap()
            .intrinsic_evidence(&["load".into()], "gap marker")
    }

    #[test]
    fn reads_resolve_chained_targets_and_keep_discarded_calls_separate() {
        let facts = evidence(concat!(
            "_z = _a = load('molt_same'); _b = load('molt_same')\n",
            "if enabled:\n    _c: object = api.load(name='molt_export')\n",
            "_d = _e = load('molt_later')\n",
            "__all__.extend(['_c'], ignored='_b')\n",
            "def f():\n    _local = load('molt_local')\n",
            "    load('molt_z'); load('molt_a')\n    return _e\n",
            "load(dynamic, name='molt_ignored'); load('unrelated')\n",
        ));
        assert_eq!(facts.used, ["molt_export", "molt_later", "molt_local"]);
        assert_eq!(
            facts.discarded,
            [("molt_a".into(), 8), ("molt_z".into(), 8)]
        );
        assert_eq!(
            facts.unread,
            [
                ("_a".into(), "molt_same".into(), 1, 10),
                ("_b".into(), "molt_same".into(), 1, 34),
                ("_z".into(), "molt_same".into(), 1, 10),
            ]
        );
    }

    #[test]
    fn reads_follow_canonical_private_names_and_exclude_local_annotation_hints() {
        let facts = evidence(concat!(
            "__key = load('molt_unread')\n_C__key = load('molt_class')\n",
            "class C:\n    key = __key\n",
            "def f():\n    local: load('molt_hint') = 1\n",
        ));
        assert_eq!(facts.used, ["molt_class"]);
        assert_eq!(facts.unread, [("__key".into(), "molt_unread".into(), 1, 8)]);
    }

    #[test]
    fn facade_retains_only_exact_forwarding_sites() {
        let facts = evidence(concat!(
            "'doc'\nfrom __future__ import annotations\n",
            "from .owner import (\n    Value as V,\n)\n__all__ = ('V',)\n",
        ));
        let sites = facts.facade.unwrap();
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].coordinates(), (3, 0, 5, 1, "ImportFrom"));
        for source in [
            "from __future__ import annotations as V\nfrom owner import V\n__all__ = ['V']",
            "from __future__ import annotations\nfrom owner import annotations\n__all__ = ['annotations']",
            "from owner import V\n__all__ = ['V', 'V']",
            "from owner import V, W as V\n__all__ = ['V']",
        ] {
            assert!(evidence(source).facade.is_none(), "{source}");
        }
    }

    #[test]
    fn gates_and_stubs_require_their_own_module_structure() {
        assert!(
            evidence("'doc'\nfrom __future__ import annotations\nraise api.ImportError()")
                .policy_gate
        );
        assert!(!evidence("run()\nraise ImportError").policy_gate);
        assert!(
            evidence("def __getattr__(name):\n    if name: raise api.RuntimeError('a gap marker')")
                .generated_stub
        );
        assert!(
            !evidence(
                "class C:\n    def __getattr__(self, name): raise RuntimeError('gap marker')"
            )
            .generated_stub
        );
    }
}
