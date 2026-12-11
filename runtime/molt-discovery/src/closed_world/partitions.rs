//! Activation partitions (`python_parameter_classes.ParameterLiteralPlan`):
//! the argument classes of a function's positional parameters that its body
//! observes only by literal tests.
//!
//! A positional parameter is collapsible when the body observes its value
//! only through a single-operator test against string literals, any load in
//! the true branch of a positive literal test, any load after a terminal
//! chain of positive literal tests, or a direct `{p}` field of an f-string
//! message raised by a builtin exception class. It must never be rebound in
//! its scope, no nested scope may name it, and no call in the body may read
//! the caller's frame; every call needs an analysis fact. Every argument
//! outside its literal set then takes the same branches, so discovery
//! analyzes all of them once. Anything the classifier cannot prove keeps
//! exact activations (`None`).
//!
//! The syntax half is a pure function of the definition; the call evidence
//! (each call's callee identities, and whether a source callable may
//! receive its arguments) comes from the unit's transfer.

use std::collections::{BTreeSet, HashSet};

use crate::catalog_generated::{
    BUILTIN_CALLER_FRAME_IDENTITIES, BUILTIN_EXCEPTION_CLASS_IDENTITIES, UNKNOWN_IDENTITY,
};
use crate::tree::{Constant, Node, NodeId, Tree};
use molt_python_identity::IdentityMask;

/// Not a Python identifier, so no attribute name, keyword or module name
/// equals it (`UNMATCHED_ARGUMENT`); a body that compares with it is not
/// collapsible.
pub const UNMATCHED_ARGUMENT: &str = "\u{0}molt:unmatched-argument";

/// The literals one parameter's body tests it against, or `None` when the
/// body may observe it otherwise (`ParameterLiteralClass`).
pub type ParameterClass = Option<BTreeSet<Box<str>>>;

/// One analyzed call (`CallEvidence`).
#[derive(Clone, Copy, Debug)]
pub struct CallEvidence {
    pub callees: IdentityMask,
    /// A function or class defined in source may receive its arguments.
    pub reaches_source: bool,
}

/// A parameter's syntactic class: its literals and the raised message calls
/// whose f-string takes it (`_LiteralCandidate`).
struct Candidate {
    literals: BTreeSet<Box<str>>,
    message_calls: HashSet<NodeId>,
}

/// The argument classes of `definition`'s positional parameters
/// (`ParameterLiteralPlan.resolve`).
///
/// Requires: `definition` is a `def` or `lambda`. Ensures: one class per
/// positional parameter, in order; every class is `None` when a call of the
/// body has no evidence or may read the caller's frame.
pub fn activation_partition(
    tree: &Tree,
    definition: NodeId,
    mut evidence: impl FnMut(NodeId) -> Option<CallEvidence>,
) -> Vec<ParameterClass> {
    let (args, body): (NodeId, Vec<NodeId>) = match tree.node(definition) {
        Node::FunctionDef { args, body, .. } => (*args, body.clone()),
        Node::Lambda { args, body } => (*args, vec![*body]),
        _ => return Vec::new(),
    };
    let parameters: Vec<Box<str>> = match tree.node(args) {
        Node::Arguments {
            posonlyargs, args, ..
        } => posonlyargs
            .iter()
            .chain(args)
            .filter_map(|&arg| match tree.node(arg) {
                Node::Arg { arg, .. } => Some(arg.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    if parameters.is_empty() {
        return Vec::new();
    }
    let unknown = vec![None; parameters.len()];
    let mut unsafe_messages = HashSet::new();
    for &root in &body {
        for node in tree.walk(root) {
            if !matches!(tree.node(node), Node::Call { .. }) {
                continue;
            }
            let Some(call) = evidence(node) else {
                return unknown;
            };
            if call.callees.intersects(BUILTIN_CALLER_FRAME_IDENTITIES) {
                return unknown;
            }
            let message_callees = UNKNOWN_IDENTITY | BUILTIN_EXCEPTION_CLASS_IDENTITIES;
            if call.reaches_source || !(call.callees & !message_callees).is_empty() {
                unsafe_messages.insert(node);
            }
        }
    }
    // Eager annotations make the rebinding scan conservative across targets
    // that defer their execution.
    let no_parameters: [Box<str>; 0] = [];
    let declared = crate::lexical::scope_declarations(
        tree,
        &body,
        &no_parameters,
        crate::lexical::AnnotationExecution::Eager,
    );
    let lambda = matches!(tree.node(definition), Node::Lambda { .. });
    parameters
        .iter()
        .map(|name| {
            if declared.bound.contains(name)
                || declared.globals.contains(name)
                || declared.nonlocals.contains(name)
            {
                return None;
            }
            let mut classifier = Classifier {
                tree,
                name,
                message_calls: HashSet::new(),
                literals: BTreeSet::new(),
                collapsible: true,
            };
            let candidate = classifier.classify(&body, lambda)?;
            candidate
                .message_calls
                .is_disjoint(&unsafe_messages)
                .then_some(candidate.literals)
        })
        .collect()
}

/// `_Classifier`: whether the body observes one parameter only by literal
/// tests.
struct Classifier<'t> {
    tree: &'t Tree,
    name: &'t str,
    message_calls: HashSet<NodeId>,
    literals: BTreeSet<Box<str>>,
    collapsible: bool,
}

impl Classifier<'_> {
    fn classify(&mut self, body: &[NodeId], lambda: bool) -> Option<Candidate> {
        if lambda {
            for &expression in body {
                self.expression(expression);
            }
        } else {
            self.block(body);
        }
        if !self.collapsible || self.literals.contains(UNMATCHED_ARGUMENT) {
            return None;
        }
        Some(Candidate {
            literals: std::mem::take(&mut self.literals),
            message_calls: std::mem::take(&mut self.message_calls),
        })
    }

    fn nested_scope(&self, node: NodeId) -> bool {
        matches!(
            self.tree.node(node),
            Node::FunctionDef { .. }
                | Node::ClassDef { .. }
                | Node::Lambda { .. }
                | Node::GeneratorExp { .. }
                | Node::ListComp { .. }
                | Node::SetComp { .. }
                | Node::DictComp { .. }
        )
    }

    /// A syntactic superset of a nested scope's captures of the parameter.
    fn names_parameter(&self, root: NodeId) -> bool {
        self.tree
            .walk(root)
            .into_iter()
            .any(|node| match self.tree.node(node) {
                Node::Name { id, .. } => &**id == self.name,
                Node::Arg { arg, .. } => &**arg == self.name,
                _ => false,
            })
    }

    fn block(&mut self, statements: &[NodeId]) {
        for &statement in statements {
            self.statement(statement);
            if self.terminal_chain(statement) {
                // Control reaches what follows only through a literal branch.
                return;
            }
        }
    }

    fn statement(&mut self, statement: NodeId) {
        let tree = self.tree;
        if self.nested_scope(statement) {
            if self.names_parameter(statement) {
                self.collapsible = false;
            }
            return;
        }
        match tree.node(statement) {
            Node::If { test, body, orelse } => {
                match self.positive_literal_test(*test) {
                    // The true branch sees the parameter equal to a literal.
                    Some(literals) => self.literals.extend(literals),
                    None => {
                        self.expression(*test);
                        self.block(body);
                    }
                }
                self.block(orelse);
            }
            Node::Raise { .. } if self.builtin_message(statement) => {}
            Node::For {
                target,
                iter,
                body,
                orelse,
                ..
            } => {
                self.child(*target);
                self.child(*iter);
                self.block(body);
                self.block(orelse);
            }
            Node::While { test, body, orelse } => {
                self.child(*test);
                self.block(body);
                self.block(orelse);
            }
            Node::With { items, body, .. } => {
                for &item in items {
                    self.child(item);
                }
                self.block(body);
            }
            Node::Try {
                body,
                handlers,
                orelse,
                finalbody,
                ..
            } => {
                self.block(body);
                for &handler in handlers {
                    self.child(handler);
                }
                self.block(orelse);
                self.block(finalbody);
            }
            _ => tree
                .node(statement)
                .for_each_child(|child| self.child(child)),
        }
    }

    fn child(&mut self, node: NodeId) {
        let tree = self.tree;
        match tree.node(node) {
            _ if tree.node(node).is_stmt() => self.statement(node),
            _ if tree.node(node).is_expr() => self.expression(node),
            Node::ExceptHandler { type_, body, .. } => {
                if let Some(type_) = type_ {
                    self.expression(*type_);
                }
                self.block(body);
            }
            Node::MatchCase {
                pattern,
                guard,
                body,
            } => {
                // A pattern or guard that names the parameter is not a
                // literal test.
                if self.names_parameter(*pattern)
                    || guard.is_some_and(|guard| self.names_parameter(guard))
                {
                    self.collapsible = false;
                }
                if let Some(guard) = guard {
                    self.expression(*guard);
                }
                self.block(body);
            }
            _ => tree.node(node).for_each_child(|child| self.child(child)),
        }
    }

    /// An `if`/`elif` chain of positive literal tests whose final `else`
    /// ends in `raise` or `return`.
    fn terminal_chain(&self, mut statement: NodeId) -> bool {
        let tree = self.tree;
        while let Node::If { test, orelse, .. } = tree.node(statement) {
            if self.positive_literal_test(*test).is_none() {
                return false;
            }
            if let [only] = orelse.as_slice()
                && matches!(tree.node(*only), Node::If { .. })
            {
                statement = *only;
                continue;
            }
            return orelse.last().is_some_and(|last| {
                matches!(tree.node(*last), Node::Raise { .. } | Node::Return { .. })
            });
        }
        false
    }

    /// `raise E(f"...{p}...")`: the parameter's direct, unformatted field
    /// of a message argument is the call's, and no other observation.
    fn builtin_message(&mut self, statement: NodeId) -> bool {
        let tree = self.tree;
        let Node::Raise {
            exc: Some(call),
            cause: None,
        } = tree.node(statement)
        else {
            return false;
        };
        let Node::Call {
            func,
            args,
            keywords,
        } = tree.node(*call)
        else {
            return false;
        };
        if !keywords.is_empty() {
            return false;
        }
        for &argument in args {
            let Node::JoinedStr { values } = tree.node(argument) else {
                self.expression(argument);
                continue;
            };
            for &part in values {
                match tree.node(part) {
                    Node::FormattedValue {
                        value,
                        format_spec: None,
                        ..
                    } if matches!(tree.node(*value), Node::Name { id, .. } if &**id == self.name) =>
                    {
                        self.message_calls.insert(*call);
                    }
                    _ => self.expression(part),
                }
            }
        }
        self.expression(*func);
        true
    }

    /// One test of the parameter against string literals (`_literal_test`).
    fn literal_test(&self, node: NodeId) -> Option<BTreeSet<Box<str>>> {
        use ruff_python_ast::CmpOp;
        let tree = self.tree;
        let Node::Compare {
            left,
            ops,
            comparators,
        } = tree.node(node)
        else {
            return None;
        };
        let ([operator], [right]) = (ops.as_slice(), comparators.as_slice()) else {
            return None;
        };
        let names =
            |node: NodeId| matches!(tree.node(node), Node::Name { id, .. } if &**id == self.name);
        let string = |node: NodeId| match tree.node(node) {
            Node::Constant {
                value: Constant::Str(text),
            } => text.as_utf8().map(Box::from),
            _ => None,
        };
        match operator {
            CmpOp::Eq | CmpOp::NotEq => {
                [(*left, *right), (*right, *left)]
                    .into_iter()
                    .find_map(|(subject, literal)| {
                        names(subject)
                            .then(|| string(literal))
                            .flatten()
                            .map(|text| BTreeSet::from([text]))
                    })
            }
            CmpOp::In | CmpOp::NotIn if names(*left) => match tree.node(*right) {
                Node::Tuple { elts, .. } | Node::List { elts, .. } | Node::Set { elts } => {
                    elts.iter().map(|&element| string(element)).collect()
                }
                _ => None,
            },
            _ => None,
        }
    }

    fn positive_literal_test(&self, node: NodeId) -> Option<BTreeSet<Box<str>>> {
        use ruff_python_ast::CmpOp;
        match self.tree.node(node) {
            Node::Compare { ops, .. } if matches!(ops.first(), Some(CmpOp::Eq | CmpOp::In)) => {
                self.literal_test(node)
            }
            _ => None,
        }
    }

    fn expression(&mut self, node: NodeId) {
        let tree = self.tree;
        if self.nested_scope(node) {
            if self.names_parameter(node) {
                self.collapsible = false;
            }
            return;
        }
        if tree.node(node).is_expr() {
            if let Some(literals) = self.literal_test(node) {
                self.literals.extend(literals);
                return;
            }
            if matches!(tree.node(node), Node::Name { id, .. } if &**id == self.name) {
                self.collapsible = false;
                return;
            }
        }
        tree.node(node)
            .for_each_child(|child| self.expression(child));
    }
}
