//! Finite string sets for computed names (HF-1306).
//!
//! [`StringSet`] is the one form of "the finite set of strings an expression
//! can evaluate to". Two producers fill it. [`string_set`] reads the syntax,
//! for readers that run before any value is solved: `string_spelling_with_facts`
//! gives it to namespace-write keys and computed member stores. The closed
//! world reads the solved value instead (`Results::closed_strings`), for the
//! names of `getattr`, `setattr` and mapping keys. Rules and their soundness:
//! `docs/design/verified_namespace_premises.md`, "Finite string sets for
//! computed names".
//!
//! The lattice is a finite set of exact strings; join is union; `None` is top.
//! A set can rest on two graph facts the source cannot decide: no frame-locals
//! writer may rebind a local it reads, and no write may reach a builtin it
//! calls. [`SetPremises`] names them; the graph join resolves them.

use std::collections::BTreeSet;

use ruff_python_ast::{CmpOp, Operator};

use crate::tree::{Constant, Ctx, Node, NodeId, Tree};

/// Deepest chain of names and operators one read follows.
const DEPTH: u8 = 16;

/// Builtins whose call of one container argument keeps its members. Each
/// has a canonical member the graph watches for writes (`builtins.set` is
/// `PythonMember::BUILTINS_SET`); a builtin without one cannot be a premise.
const CONSTRUCTORS: [&str; 4] = ["set", "frozenset", "tuple", "list"];

/// Builtins whose result is an exact set, so set algebra on it is exact.
const EXACT_SETS: [&str; 2] = ["set", "frozenset"];

/// The graph facts a set rests on.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SetPremises {
    /// The set reads a local binding: a frame-locals writer could rebind it.
    pub local: bool,
    /// Builtins the set calls: a write to one of them voids the set.
    pub builtins: BTreeSet<&'static str>,
}

/// A finite set of strings and the premises it rests on.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StringSet {
    pub names: BTreeSet<Box<str>>,
    pub premises: SetPremises,
}

impl StringSet {
    /// One literal string: it rests on no graph fact.
    pub fn exact(name: Box<str>) -> Self {
        Self {
            names: BTreeSet::from([name]),
            premises: SetPremises::default(),
        }
    }

    /// The set of a read that takes either value: the members of both, under
    /// the premises of both.
    pub(crate) fn join(&mut self, other: &Self) {
        self.names.extend(other.names.iter().cloned());
        self.premises.local |= other.premises.local;
        self.premises.builtins.extend(&other.premises.builtins);
    }

    /// The one name of a literal set; `None` for a set of several names or
    /// one resting on a graph fact.
    pub fn exact_name(&self) -> Option<&str> {
        match (self.names.len(), self.premises.is_unconditional()) {
            (1, true) => self.names.first().map(|name| &**name),
            _ => None,
        }
    }
}

impl SetPremises {
    /// Whether the set rests on no graph fact (a literal).
    pub fn is_unconditional(&self) -> bool {
        *self == Self::default()
    }
}

/// The finite set `node` evaluates to, or `None`.
pub(crate) fn string_set(tree: &Tree, node: NodeId) -> Option<StringSet> {
    let mut premises = SetPremises::default();
    let names = Sets {
        tree,
        premises: &mut premises,
    }
    .value(node, 0)?;
    Some(StringSet { names, premises })
}

/// A container's members and whether the container is an exact set.
///
/// `names` is `None` for an exact set whose members are unknown (`set(xs)`
/// of an unbounded `xs`): intersection with a finite exact set still
/// bounds the result, because both operands hash and compare as `str`.
struct Members {
    names: Option<BTreeSet<Box<str>>>,
    exact_set: bool,
}

/// How a name is bound once in its function.
enum Binding {
    /// `name = value` (or an annotated assignment with a value).
    Value(NodeId),
    /// `for name in iterable` or a comprehension over `iterable`.
    Member(NodeId),
}

struct Sets<'t, 'p> {
    tree: &'t Tree,
    premises: &'p mut SetPremises,
}

impl Sets<'_, '_> {
    /// Rule 1, 5, 6: a string value.
    fn value(&mut self, node: NodeId, depth: u8) -> Option<BTreeSet<Box<str>>> {
        if depth > DEPTH {
            return None;
        }
        match self.tree.node(node) {
            Node::Constant {
                value: Constant::Str(text),
            } => Some(BTreeSet::from([Box::from(text.as_utf8()?)])),
            Node::IfExp { body, orelse, .. } => {
                let mut names = self.value(*body, depth + 1)?;
                names.extend(self.value(*orelse, depth + 1)?);
                Some(names)
            }
            Node::Name { id, ctx: Ctx::Load } => match self.binding(node, id, false)? {
                Binding::Value(value) => self.value(value, depth + 1),
                Binding::Member(iterable) => self.members(iterable, depth + 1)?.names,
            },
            _ => None,
        }
    }

    /// Rules 2 to 4: a container's members.
    fn members(&mut self, node: NodeId, depth: u8) -> Option<Members> {
        if depth > DEPTH {
            return None;
        }
        let tree = self.tree;
        match tree.node(node) {
            Node::Set { elts } | Node::List { elts, .. } | Node::Tuple { elts, .. } => {
                let mut names = BTreeSet::new();
                for &element in elts {
                    if matches!(tree.node(element), Node::Starred { .. }) {
                        return None;
                    }
                    names.extend(self.value(element, depth + 1)?);
                }
                let exact_set = matches!(tree.node(node), Node::Set { .. });
                Some(Members {
                    names: Some(names),
                    exact_set,
                })
            }
            Node::Call {
                func,
                args,
                keywords,
            } if keywords.is_empty() && args.len() == 1 => {
                let constructor = self.builtin(*func, &CONSTRUCTORS)?;
                if matches!(tree.node(args[0]), Node::Starred { .. }) {
                    return None;
                }
                let exact_set = EXACT_SETS.contains(&constructor);
                // `set(xs)` of an unknown `xs` is still an exact set.
                let names = self
                    .members(args[0], depth + 1)
                    .and_then(|inner| inner.names);
                if names.is_none() && !exact_set {
                    return None;
                }
                Some(Members { names, exact_set })
            }
            Node::BinOp { left, op, right } => {
                let left = self.members(*left, depth + 1)?;
                let right = self.members(*right, depth + 1)?;
                // Set algebra only on exact sets: otherwise `__rand__` and
                // its siblings decide the result.
                if !(left.exact_set && right.exact_set) {
                    return None;
                }
                let names = match (op, left.names, right.names) {
                    (Operator::BitAnd, Some(left), Some(right)) => {
                        left.intersection(&right).cloned().collect()
                    }
                    (Operator::BitAnd, Some(known), None)
                    | (Operator::BitAnd, None, Some(known)) => known,
                    (Operator::Sub, Some(left), _) => left,
                    (Operator::BitOr, Some(left), Some(right)) => {
                        left.union(&right).cloned().collect()
                    }
                    _ => return None,
                };
                let names = Some(names);
                Some(Members {
                    names,
                    exact_set: true,
                })
            }
            Node::Name { id, ctx: Ctx::Load } => match self.binding(node, id, true)? {
                Binding::Value(value) => self.members(value, depth + 1),
                Binding::Member(_) => None,
            },
            _ => None,
        }
    }

    /// The builtin `func` calls, if it is one of `names` and nothing in the
    /// module binds that name. A write from another module to the builtin
    /// is a graph fact, so the name joins the premises.
    fn builtin(&mut self, func: NodeId, names: &[&'static str]) -> Option<&'static str> {
        let Node::Name { id, ctx: Ctx::Load } = self.tree.node(func) else {
            return None;
        };
        let name = *names.iter().find(|name| **name == &**id)?;
        if module_binds(self.tree, name) {
            return None;
        }
        self.premises.builtins.insert(name);
        Some(name)
    }

    /// The one binding of `id` that `read` sees, or `None`.
    ///
    /// Top when the name is a parameter, is declared `global` or
    /// `nonlocal`, is bound more than once or by any form other than a
    /// plain assignment or a loop target, lives at module or class scope, or
    /// is seen by a nested scope. A container (`container`) is also top when
    /// any of its uses could mutate it or let it escape.
    fn binding(&mut self, read: NodeId, id: &str, container: bool) -> Option<Binding> {
        let tree = self.tree;
        // A comprehension that binds `id` scopes it.
        let mut node = read;
        while let Some(parent) = tree.parent(node) {
            if let Some(generators) = comprehension_generators(tree, parent) {
                let bound: Vec<NodeId> = generators
                    .iter()
                    .copied()
                    .filter(|&generator| binds_target(tree, generator, id))
                    .collect();
                if !bound.is_empty() {
                    let [generator] = bound[..] else {
                        return None;
                    };
                    let Node::Comprehension { target, iter, .. } = tree.node(generator) else {
                        return None;
                    };
                    if !is_name(tree, *target, id) || container {
                        return None;
                    }
                    self.premises.local = true;
                    return Some(Binding::Member(*iter));
                }
            }
            if is_function_scope(tree, parent) {
                return self.function_binding(parent, id, container);
            }
            if matches!(tree.node(parent), Node::ClassDef { .. }) {
                return None;
            }
            node = parent;
        }
        None
    }

    fn function_binding(&mut self, function: NodeId, id: &str, container: bool) -> Option<Binding> {
        let tree = self.tree;
        let (args, body): (NodeId, &[NodeId]) = match tree.node(function) {
            Node::FunctionDef { args, body, .. } => (*args, body),
            Node::Lambda { args, body } => (*args, std::slice::from_ref(body)),
            _ => return None,
        };
        if crate::lexical::parameter_names(tree, args)
            .iter()
            .any(|name| &**name == id)
        {
            return None;
        }
        let mut store = None;
        for node in body.iter().flat_map(|&statement| tree.walk(statement)) {
            if binds_without_name_node(tree, node, id) {
                return None;
            }
            let Node::Name { id: name, ctx } = tree.node(node) else {
                continue;
            };
            if &**name != id {
                continue;
            }
            if nearest_scope(tree, node) != Some(function) {
                // A nested scope sees the name: it may capture it.
                if !comprehension_bound_here(tree, node, id) {
                    return None;
                }
                continue;
            }
            match ctx {
                Ctx::Load => {
                    if container && !container_use_is_inert(tree, node) {
                        return None;
                    }
                }
                Ctx::Store => {
                    if store.replace(node).is_some() {
                        return None;
                    }
                }
                Ctx::Del => return None,
            }
        }
        let store = store?;
        let parent = tree.parent(store)?;
        let binding = match tree.node(parent) {
            Node::Assign { targets, value, .. } if targets[..] == [store] => Binding::Value(*value),
            Node::AnnAssign {
                target,
                value: Some(value),
                ..
            } if *target == store => Binding::Value(*value),
            Node::For { target, iter, .. } if *target == store && !container => {
                Binding::Member(*iter)
            }
            _ => return None,
        };
        self.premises.local = true;
        Some(binding)
    }
}

/// Whether a container read cannot change or leak the container: it is
/// iterated, it is an operand of set algebra or `in`, or one of the
/// constructors copies it. Everything else (a call argument, an attribute
/// store, `yield`, `return`, a method call) is top.
fn container_use_is_inert(tree: &Tree, read: NodeId) -> bool {
    let Some(parent) = tree.parent(read) else {
        return false;
    };
    match tree.node(parent) {
        Node::For { iter, .. } | Node::Comprehension { iter, .. } => *iter == read,
        // Set algebra builds a new set; the result must be inert too.
        Node::BinOp { op, .. } => {
            matches!(op, Operator::BitAnd | Operator::Sub | Operator::BitOr)
                && container_use_is_inert(tree, parent)
        }
        Node::Compare {
            ops, comparators, ..
        } => comparators
            .iter()
            .zip(ops)
            .any(|(&operand, op)| operand == read && matches!(op, CmpOp::In | CmpOp::NotIn)),
        Node::Call {
            func,
            args,
            keywords,
        } => {
            keywords.is_empty()
                && args[..] == [read]
                && matches!(tree.node(*func), Node::Name { id, .. }
                    if CONSTRUCTORS.contains(&&**id))
        }
        _ => false,
    }
}

/// A binding of `id` that has no `Name` node: an import, a definition, an
/// `except ... as`, a match capture, or a `global`/`nonlocal` declaration.
fn binds_without_name_node(tree: &Tree, node: NodeId, id: &str) -> bool {
    match tree.node(node) {
        Node::Alias { .. } => tree.import_binding(node) == id,
        Node::FunctionDef { name, .. } | Node::ClassDef { name, .. } => &**name == id,
        Node::ExceptHandler { name, .. } => name.as_deref() == Some(id),
        Node::Global { names } | Node::Nonlocal { names } => names.iter().any(|name| &**name == id),
        Node::MatchCase { pattern, .. } => {
            let mut names = Vec::new();
            crate::lexical::pattern_capture_names(tree, *pattern, &mut names);
            names.iter().any(|name| &**name == id)
        }
        _ => false,
    }
}

fn module_binds(tree: &Tree, name: &str) -> bool {
    tree.walk(Tree::ROOT).into_iter().any(|node| {
        binds_without_name_node(tree, node, name)
            || matches!(tree.node(node), Node::Name { id, ctx: Ctx::Store | Ctx::Del } if &**id == name)
    })
}

fn is_function_scope(tree: &Tree, node: NodeId) -> bool {
    matches!(
        tree.node(node),
        Node::FunctionDef { .. } | Node::Lambda { .. }
    )
}

/// The nearest function, lambda, class or comprehension scope of `node`.
/// A comprehension's first iterable runs in the enclosing scope.
fn nearest_scope(tree: &Tree, node: NodeId) -> Option<NodeId> {
    let mut current = node;
    let mut first_iterable_of = None;
    while let Some(parent) = tree.parent(current) {
        if matches!(tree.node(parent), Node::Comprehension { iter, .. } if *iter == current)
            && let Some(comprehension) = tree.parent(parent)
            && comprehension_generators(tree, comprehension).and_then(<[_]>::first) == Some(&parent)
        {
            first_iterable_of = Some(comprehension);
        }
        if first_iterable_of != Some(parent)
            && (is_function_scope(tree, parent)
                || matches!(tree.node(parent), Node::ClassDef { .. })
                || comprehension_generators(tree, parent).is_some())
        {
            return Some(parent);
        }
        current = parent;
    }
    None
}

fn comprehension_generators(tree: &Tree, node: NodeId) -> Option<&[NodeId]> {
    match tree.node(node) {
        Node::ListComp { generators, .. }
        | Node::SetComp { generators, .. }
        | Node::DictComp { generators, .. }
        | Node::GeneratorExp { generators, .. } => Some(generators),
        _ => None,
    }
}

fn binds_target(tree: &Tree, generator: NodeId, id: &str) -> bool {
    let Node::Comprehension { target, .. } = tree.node(generator) else {
        return false;
    };
    tree.walk(*target)
        .into_iter()
        .any(|node| is_name(tree, node, id))
}

/// A use of `id` inside a comprehension that binds `id` itself.
fn comprehension_bound_here(tree: &Tree, node: NodeId, id: &str) -> bool {
    let mut current = node;
    while let Some(parent) = tree.parent(current) {
        if let Some(generators) = comprehension_generators(tree, parent) {
            return generators
                .iter()
                .any(|&generator| binds_target(tree, generator, id));
        }
        if is_function_scope(tree, parent) || matches!(tree.node(parent), Node::ClassDef { .. }) {
            return false;
        }
        current = parent;
    }
    false
}

fn is_name(tree: &Tree, node: NodeId, id: &str) -> bool {
    matches!(tree.node(node), Node::Name { id: name, .. } if &**name == id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{TargetMinor, canonical, lower, parse_module};

    /// The set of the first `probe(...)` argument in `source`.
    fn probe(source: &str) -> Option<StringSet> {
        let target = TargetMinor::Py315;
        let parsed = parse_module(source, target).expect("valid source");
        let mut tree = lower::lower_module(parsed.parsed.syntax(), source, parsed.target);
        canonical::canonicalize(&mut tree);
        let argument = tree
            .walk(Tree::ROOT)
            .into_iter()
            .find_map(|node| match tree.node(node) {
                Node::Call { func, args, .. }
                    if matches!(tree.node(*func), Node::Name { id, .. } if &**id == "probe") =>
                {
                    Some(args[0])
                }
                _ => None,
            })
            .expect("a probe call");
        string_set(&tree, argument)
    }

    fn names(source: &str) -> Vec<String> {
        let set = probe(source).unwrap_or_else(|| panic!("a finite set for {source:?}"));
        set.names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn gettext_install_names_are_the_allowed_set_under_two_premises() {
        let set = probe(
            "def install(self, names):\n    allowed = {'gettext', 'ngettext'}\n    \
             for name in allowed & set(names):\n        probe(name)\n",
        )
        .expect("a finite set");
        let names: Vec<&str> = set.names.iter().map(|name| &**name).collect();
        assert_eq!(names, ["gettext", "ngettext"]);
        assert!(set.premises.local);
        assert_eq!(
            set.premises.builtins.iter().copied().collect::<Vec<_>>(),
            ["set"]
        );
    }

    #[test]
    fn each_rule_gives_its_set() {
        assert_eq!(names("def f():\n    probe('a')\n"), ["a"]);
        assert_eq!(
            names("def f():\n    for n in ('a', 'b'):\n        probe(n)\n"),
            ["a", "b"]
        );
        assert_eq!(
            names("def f():\n    [probe(n) for n in ['a', 'b']]\n"),
            ["a", "b"]
        );
        assert_eq!(
            names("def f(c):\n    probe('a' if c else 'b')\n"),
            ["a", "b"]
        );
        assert_eq!(
            names("def f(x):\n    for n in {'a', 'b'} - set(x):\n        probe(n)\n"),
            ["a", "b"]
        );
        assert_eq!(
            names("def f():\n    for n in frozenset(('a',)) | {'b'}:\n        probe(n)\n"),
            ["a", "b"]
        );
        assert_eq!(names("def f():\n    n = 'a'\n    probe(n)\n"), ["a"]);
        // A comprehension's first iterable reads the enclosing scope.
        assert_eq!(
            names("def f():\n    ns = ('a', 'b')\n    [probe(n) for n in ns]\n"),
            ["a", "b"]
        );
    }

    /// One case per rule and per top-when condition: the same shape with the
    /// spoiling operation gives top.
    #[test]
    fn each_spoiling_operation_gives_top() {
        let loop_over = |setup: &str, use_: &str| {
            format!(
                "def f(self, names):\n    allowed = {{'a', 'b'}}\n{setup}    \
                 for name in allowed & set(names):\n        probe(name)\n{use_}"
            )
        };
        let cases = [
            // Rule 1: a bytes literal is not a string.
            "def f():\n    probe(b'a')\n".to_string(),
            // Rule 2: a starred element.
            "def f(rest):\n    for n in ('a', *rest):\n        probe(n)\n".to_string(),
            // Rule 2: the module rebinds the constructor.
            format!("set = frozenset\n{}", loop_over("", "")),
            // Rule 3: an operand that is not an exact set (`__rand__`).
            "def f(x):\n    for n in ('a', 'b') & x:\n        probe(n)\n".to_string(),
            "def f(names):\n    for n in {'a'} & names:\n        probe(n)\n".to_string(),
            // Rule 3: a union with unknown members.
            "def f(x):\n    for n in {'a'} | set(x):\n        probe(n)\n".to_string(),
            // Rule 4: a destructuring loop target.
            "def f():\n    for n, m in (('a', 'b'),):\n        probe(n)\n".to_string(),
            // Rule 5: bound twice.
            "def f():\n    n = 'a'\n    n = 'b'\n    probe(n)\n".to_string(),
            // Rule 5: an augmented assignment, a walrus, an except name, an import.
            "def f():\n    n = 'a'\n    n += 'b'\n    probe(n)\n".to_string(),
            "def f():\n    n = 'a'\n    (n := 'b')\n    probe(n)\n".to_string(),
            "def f():\n    n = 'a'\n    try:\n        pass\n    except E as n:\n        pass\n    \
             probe(n)\n"
                .to_string(),
            "def f():\n    n = 'a'\n    import n\n    probe(n)\n".to_string(),
            // Rule 5: a parameter, a global declaration, a module global.
            "def f(n):\n    probe(n)\n".to_string(),
            "def f():\n    global n\n    n = 'a'\n    probe(n)\n".to_string(),
            "n = 'a'\nprobe(n)\n".to_string(),
            // Rule 6: a branch with no set.
            "def f(c, x):\n    probe('a' if c else x)\n".to_string(),
            // The container is mutated, passed to a call, stored in an
            // attribute, yielded, returned or captured before the read.
            loop_over("    allowed.add(names)\n", ""),
            loop_over("    g(allowed)\n", ""),
            loop_over("    self.kept = allowed\n", ""),
            loop_over("    yield allowed\n", ""),
            loop_over("", "    return allowed\n"),
            loop_over("    h = lambda: allowed\n", ""),
            loop_over("    allowed['a'] = 1\n", ""),
        ];
        for source in cases {
            assert!(probe(&source).is_none(), "top expected for {source:?}");
        }
    }
}
