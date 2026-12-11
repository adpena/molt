//! Lexical definition regions and scope declarations
//! (`molt.compiler_analysis.python_lexical_scope`), over the canonical tree.
//!
//! A definition's regions partition its syntax without descending into a
//! child definition: what runs in the enclosing scope, its annotations, and
//! its body. Declarations are one scope's bound, `global` and `nonlocal`
//! names, as one symbol-table pass over that scope sees them.

use std::collections::BTreeSet;

use crate::TargetMinor;
use crate::tree::{Ctx, Node, NodeId, Tree};

/// The compiler refuses writes to the canonical debug constant for every target.
pub fn reserved_name_write(name: &str, context: Ctx) -> Option<&'static str> {
    if name != "__debug__" {
        return None;
    }
    match context {
        Ctx::Store => Some("cannot assign to __debug__"),
        Ctx::Del => Some("cannot delete __debug__"),
        Ctx::Load => None,
    }
}

/// `DefinitionLexicalRegions.kind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionKind {
    Function,
    Class,
    Annotation,
    Comprehension,
}

/// The module's evaluation policy for ordinary annotations. Type parameter
/// expressions and type alias values have their own lexical rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnnotationExecution {
    Eager,
    Deferred,
    Stringized,
}

impl AnnotationExecution {
    pub fn is_eager(self) -> bool {
        self == Self::Eager
    }
}

/// `DefinitionLexicalRegions`.
#[derive(Clone, Debug)]
pub struct Regions {
    pub enclosing: Vec<NodeId>,
    pub annotations: Vec<NodeId>,
    pub body: Vec<NodeId>,
    pub kind: RegionKind,
    pub parameters: Vec<Box<str>>,
    pub type_parameters: BTreeSet<Box<str>>,
}

/// `PythonScopeDeclarations`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Declarations {
    pub bound: BTreeSet<Box<str>>,
    pub globals: BTreeSet<Box<str>>,
    pub nonlocals: BTreeSet<Box<str>>,
    /// Explicit deletions and implicit deletion of an exception target.
    /// Keep source identities so clients can resolve their own slot layout.
    pub clears: Vec<NodeId>,
    /// This activation can push exception handlers, excluding nested bodies.
    pub has_handlers: bool,
}

/// Whether a node is a `LexicalDefinitionNode`.
pub fn is_definition(tree: &Tree, node: NodeId) -> bool {
    matches!(
        tree.node(node),
        Node::FunctionDef { .. }
            | Node::Lambda { .. }
            | Node::ClassDef { .. }
            | Node::TypeAlias { .. }
            | Node::ListComp { .. }
            | Node::SetComp { .. }
            | Node::DictComp { .. }
            | Node::GeneratorExp { .. }
    )
}

/// `function_parameter_nodes`: posonly, args, kwonly, vararg, kwarg.
pub fn parameter_nodes(tree: &Tree, arguments: NodeId) -> Vec<NodeId> {
    let Node::Arguments {
        posonlyargs,
        args,
        vararg,
        kwonlyargs,
        kwarg,
        ..
    } = tree.node(arguments)
    else {
        return Vec::new();
    };
    posonlyargs
        .iter()
        .chain(args)
        .chain(kwonlyargs)
        .chain(vararg.iter())
        .chain(kwarg.iter())
        .copied()
        .collect()
}

/// `function_parameter_names`.
pub fn parameter_names(tree: &Tree, arguments: NodeId) -> Vec<Box<str>> {
    parameter_nodes(tree, arguments)
        .into_iter()
        .filter_map(|arg| match tree.node(arg) {
            Node::Arg { arg, .. } => Some(arg.clone()),
            _ => None,
        })
        .collect()
}

/// `function_annotation_expressions`: parameter annotations (posonly, args,
/// vararg, kwonly, kwarg) then the return annotation.
pub fn function_annotations(tree: &Tree, function: NodeId) -> Vec<NodeId> {
    let Node::FunctionDef { args, returns, .. } = tree.node(function) else {
        return Vec::new();
    };
    let Node::Arguments {
        posonlyargs,
        args,
        vararg,
        kwonlyargs,
        kwarg,
        ..
    } = tree.node(*args)
    else {
        return Vec::new();
    };
    let mut out: Vec<NodeId> = posonlyargs
        .iter()
        .chain(args)
        .chain(vararg.iter())
        .chain(kwonlyargs)
        .chain(kwarg.iter())
        .filter_map(|&arg| match tree.node(arg) {
            Node::Arg {
                annotation: Some(annotation),
                ..
            } => Some(*annotation),
            _ => None,
        })
        .collect();
    out.extend(*returns);
    out
}

/// `type_parameter_expressions`: each parameter's bound, then its default.
pub fn type_parameter_expressions(tree: &Tree, parameters: &[NodeId]) -> Vec<NodeId> {
    let mut out = Vec::new();
    for &parameter in parameters {
        match tree.node(parameter) {
            Node::TypeVar {
                bound,
                default_value,
                ..
            } => {
                out.extend(*bound);
                out.extend(*default_value);
            }
            Node::ParamSpec { default_value, .. } | Node::TypeVarTuple { default_value, .. } => {
                out.extend(*default_value);
            }
            _ => {}
        }
    }
    out
}

fn type_parameter_names(tree: &Tree, parameters: &[NodeId]) -> BTreeSet<Box<str>> {
    parameters
        .iter()
        .filter_map(|&parameter| match tree.node(parameter) {
            Node::TypeVar { name, .. }
            | Node::ParamSpec { name, .. }
            | Node::TypeVarTuple { name, .. } => Some(name.clone()),
            _ => None,
        })
        .collect()
}

pub(crate) fn defaults(tree: &Tree, arguments: NodeId) -> Vec<NodeId> {
    let Node::Arguments {
        defaults,
        kw_defaults,
        ..
    } = tree.node(arguments)
    else {
        return Vec::new();
    };
    defaults
        .iter()
        .copied()
        .chain(kw_defaults.iter().flatten().copied())
        .collect()
}

/// `definition_lexical_regions`.
///
/// Requires: `node` is a definition ([`is_definition`]).
pub fn regions(tree: &Tree, node: NodeId, annotation_execution: AnnotationExecution) -> Regions {
    let comprehension = match tree.node(node) {
        Node::ListComp { elt, generators }
        | Node::SetComp { elt, generators }
        | Node::GeneratorExp { elt, generators } => Some((vec![*elt], generators.clone())),
        Node::DictComp {
            key,
            value,
            generators,
        } => Some((
            std::iter::once(*key).chain(*value).collect(),
            generators.clone(),
        )),
        _ => None,
    };
    if let Some((tail, generators)) = comprehension {
        let mut expressions = Vec::new();
        let mut parameters = BTreeSet::new();
        let mut first_iter = None;
        for (index, &generator) in generators.iter().enumerate() {
            let Node::Comprehension {
                target, iter, ifs, ..
            } = tree.node(generator)
            else {
                continue;
            };
            if index == 0 {
                first_iter = Some(*iter);
            } else {
                expressions.push(*iter);
            }
            expressions.push(*target);
            expressions.extend(ifs.iter().copied());
            for child in tree.walk(*target) {
                if let Node::Name {
                    id,
                    ctx: crate::tree::Ctx::Store,
                } = tree.node(child)
                {
                    parameters.insert(id.clone());
                }
            }
        }
        expressions.extend(tail);
        return Regions {
            enclosing: first_iter.into_iter().collect(),
            annotations: Vec::new(),
            body: expressions,
            kind: RegionKind::Comprehension,
            parameters: parameters.into_iter().collect(),
            type_parameters: BTreeSet::new(),
        };
    }
    let type_params: Vec<NodeId> = match tree.node(node) {
        Node::FunctionDef { type_params, .. }
        | Node::ClassDef { type_params, .. }
        | Node::TypeAlias { type_params, .. } => type_params.clone(),
        _ => Vec::new(),
    };
    let type_parameters = type_parameter_names(tree, &type_params);
    let mut annotations = type_parameter_expressions(tree, &type_params);
    let mut enclosing = Vec::new();
    match tree.node(node) {
        Node::FunctionDef {
            args,
            body,
            decorator_list,
            ..
        } => {
            enclosing.extend(decorator_list.iter().copied());
            enclosing.extend(defaults(tree, *args));
            match annotation_execution {
                AnnotationExecution::Eager if type_params.is_empty() => {
                    enclosing.extend(function_annotations(tree, node));
                }
                AnnotationExecution::Eager | AnnotationExecution::Deferred => {
                    annotations.extend(function_annotations(tree, node));
                }
                AnnotationExecution::Stringized => {}
            }
            Regions {
                enclosing,
                annotations,
                body: body.clone(),
                kind: RegionKind::Function,
                parameters: parameter_names(tree, *args),
                type_parameters,
            }
        }
        Node::Lambda { args, body } => {
            enclosing.extend(defaults(tree, *args));
            Regions {
                enclosing,
                annotations,
                body: vec![*body],
                kind: RegionKind::Function,
                parameters: parameter_names(tree, *args),
                type_parameters,
            }
        }
        Node::ClassDef {
            bases,
            keywords,
            body,
            decorator_list,
            ..
        } => {
            enclosing.extend(decorator_list.iter().copied());
            let keyword_values = keywords
                .iter()
                .filter_map(|&keyword| match tree.node(keyword) {
                    Node::Keyword { value, .. } => Some(*value),
                    _ => None,
                });
            let destination = if type_params.is_empty() {
                &mut enclosing
            } else {
                &mut annotations
            };
            destination.extend(bases.iter().copied());
            destination.extend(keyword_values);
            Regions {
                enclosing,
                annotations,
                body: body.clone(),
                kind: RegionKind::Class,
                parameters: Vec::new(),
                type_parameters,
            }
        }
        Node::TypeAlias { value, .. } => {
            annotations.push(*value);
            Regions {
                enclosing,
                annotations,
                body: Vec::new(),
                kind: RegionKind::Annotation,
                parameters: Vec::new(),
                type_parameters,
            }
        }
        _ => Regions {
            enclosing,
            annotations,
            body: Vec::new(),
            kind: RegionKind::Annotation,
            parameters: Vec::new(),
            type_parameters,
        },
    }
}

/// `module_annotation_execution`: the future import takes precedence over
/// the target minor's default behavior.
pub fn module_annotation_execution(tree: &Tree, target: TargetMinor) -> AnnotationExecution {
    if tree.future_annotations() {
        AnnotationExecution::Stringized
    } else if target.minor() < 14 {
        AnnotationExecution::Eager
    } else {
        AnnotationExecution::Deferred
    }
}

/// `definition_evaluation_regions`: (immediate roots, deferred roots).
pub fn evaluation_regions(
    tree: &Tree,
    node: NodeId,
    annotation_execution: AnnotationExecution,
) -> (Vec<NodeId>, Vec<NodeId>) {
    let regions = regions(tree, node, annotation_execution);
    let mut immediate = regions.enclosing.clone();
    match tree.node(node) {
        Node::ClassDef {
            bases, keywords, ..
        } => {
            if !regions.type_parameters.is_empty() {
                immediate.extend(bases.iter().copied());
                immediate.extend(
                    keywords
                        .iter()
                        .filter_map(|&keyword| match tree.node(keyword) {
                            Node::Keyword { value, .. } => Some(*value),
                            _ => None,
                        }),
                );
            }
            immediate.extend(regions.body.iter().copied());
        }
        Node::FunctionDef { .. }
            if !regions.type_parameters.is_empty() && annotation_execution.is_eager() =>
        {
            immediate.extend(function_annotations(tree, node));
        }
        Node::ListComp { .. } | Node::SetComp { .. } | Node::DictComp { .. } => {
            immediate.extend(regions.body.iter().copied());
        }
        _ => {}
    }
    let immediate_set: std::collections::HashSet<NodeId> = immediate.iter().copied().collect();
    let deferred = regions
        .annotations
        .iter()
        .chain(&regions.body)
        .copied()
        .filter(|child| !immediate_set.contains(child))
        .collect();
    (immediate, deferred)
}

/// `python_pattern_capture_names`: one pattern's captures in source order.
pub fn pattern_capture_names(tree: &Tree, pattern: NodeId, out: &mut Vec<Box<str>>) {
    fn add(name: &Option<Box<str>>, out: &mut Vec<Box<str>>) {
        if let Some(name) = name
            && !name.is_empty()
            && &**name != "_"
            && !out.contains(name)
        {
            out.push(name.clone());
        }
    }
    match tree.node(pattern) {
        Node::MatchAs { pattern, name } => {
            if let Some(pattern) = pattern {
                pattern_capture_names(tree, *pattern, out);
            }
            add(name, out);
        }
        Node::MatchStar { name } => add(name, out),
        Node::MatchMapping { patterns, rest, .. } => {
            for &child in patterns {
                pattern_capture_names(tree, child, out);
            }
            add(rest, out);
        }
        Node::MatchSequence { patterns } | Node::MatchOr { patterns } => {
            for &child in patterns {
                pattern_capture_names(tree, child, out);
            }
        }
        Node::MatchClass {
            patterns,
            kwd_patterns,
            ..
        } => {
            for &child in patterns.iter().chain(kwd_patterns) {
                pattern_capture_names(tree, child, out);
            }
        }
        _ => {}
    }
}

/// `_DeclarationCollector` over `PythonLexicalScopeVisitor`.
struct DeclarationCollector<'t> {
    tree: &'t Tree,
    annotation_execution: AnnotationExecution,
    declarations: Declarations,
}

impl DeclarationCollector<'_> {
    fn header(&mut self, node: NodeId) {
        for expression in regions(self.tree, node, self.annotation_execution).enclosing {
            self.visit(expression);
        }
    }

    fn visit(&mut self, node: NodeId) {
        let tree = self.tree;
        match tree.node(node) {
            Node::Name { id, ctx } => {
                if matches!(ctx, Ctx::Del) {
                    self.declarations.clears.push(node);
                }
                if !matches!(ctx, crate::tree::Ctx::Load) {
                    self.declarations.bound.insert(id.clone());
                }
            }
            Node::Import { names, .. } => {
                for &alias in names {
                    self.declarations
                        .bound
                        .insert(tree.import_binding(alias).into());
                }
            }
            Node::ImportFrom { names, .. } => {
                for &alias in names {
                    if let Node::Alias { name, asname } = tree.node(alias)
                        && &**name != "*"
                    {
                        self.declarations
                            .bound
                            .insert(asname.clone().unwrap_or_else(|| name.clone()));
                    }
                }
            }
            Node::FunctionDef { name, .. } | Node::ClassDef { name, .. } => {
                self.declarations.bound.insert(name.clone());
                self.header(node);
            }
            Node::Lambda { .. } => self.header(node),
            Node::TypeAlias { name, .. } => self.visit(*name),
            Node::Global { names } => self.declarations.globals.extend(names.iter().cloned()),
            Node::Nonlocal { names } => self.declarations.nonlocals.extend(names.iter().cloned()),
            Node::Try { .. } | Node::With { .. } => {
                self.declarations.has_handlers = true;
                self.generic(node);
            }
            Node::ExceptHandler { name, .. } => {
                if let Some(name) = name {
                    self.declarations.clears.push(node);
                    self.declarations.bound.insert(name.clone());
                }
                self.generic(node);
            }
            Node::Match { cases, .. } => {
                for &case in cases {
                    if let Node::MatchCase { pattern, .. } = tree.node(case) {
                        let mut names = Vec::new();
                        pattern_capture_names(tree, *pattern, &mut names);
                        self.declarations.bound.extend(names);
                    }
                }
                self.generic(node);
            }
            Node::Comprehension { iter, ifs, .. } => {
                self.visit(*iter);
                for &condition in ifs {
                    self.visit(condition);
                }
            }
            Node::AnnAssign {
                target,
                annotation,
                value,
                ..
            } => {
                self.visit(*target);
                if let Some(value) = value {
                    self.visit(*value);
                }
                if self.annotation_execution.is_eager() {
                    self.visit(*annotation);
                }
            }
            _ => self.generic(node),
        }
    }

    fn generic(&mut self, node: NodeId) {
        let tree = self.tree;
        tree.node(node).for_each_child(|child| self.visit(child));
    }
}

/// `python_scope_declarations`.
pub fn scope_declarations<'p>(
    tree: &Tree,
    body: &[NodeId],
    parameters: impl IntoIterator<Item = &'p Box<str>>,
    annotation_execution: AnnotationExecution,
) -> Declarations {
    let mut collector = DeclarationCollector {
        tree,
        annotation_execution,
        declarations: Declarations::default(),
    };
    for &statement in body {
        collector.visit(statement);
    }
    let mut declarations = collector.declarations;
    declarations.bound.extend(parameters.into_iter().cloned());
    let Declarations {
        bound,
        globals,
        nonlocals,
        ..
    } = &mut declarations;
    bound.retain(|name| !globals.contains(name) && !nonlocals.contains(name));
    declarations
}

/// `ScopedNamedExprCollector`: walrus targets, without crossing a
/// definition body.
fn named_expression_targets(
    tree: &Tree,
    node: NodeId,
    annotation_execution: AnnotationExecution,
    out: &mut BTreeSet<Box<str>>,
) {
    match tree.node(node) {
        Node::NamedExpr { target, value } => {
            if let Node::Name { id, .. } = tree.node(*target) {
                out.insert(id.clone());
            }
            named_expression_targets(tree, *value, annotation_execution, out);
        }
        Node::FunctionDef { .. }
        | Node::Lambda { .. }
        | Node::ClassDef { .. }
        | Node::TypeAlias { .. } => {
            for expression in regions(tree, node, annotation_execution).enclosing {
                named_expression_targets(tree, expression, annotation_execution, out);
            }
        }
        Node::AnnAssign {
            target,
            annotation,
            value,
            ..
        } => {
            named_expression_targets(tree, *target, annotation_execution, out);
            if let Some(value) = value {
                named_expression_targets(tree, *value, annotation_execution, out);
            }
            if annotation_execution.is_eager() {
                named_expression_targets(tree, *annotation, annotation_execution, out);
            }
        }
        _ => tree.node(node).for_each_child(|child| {
            named_expression_targets(tree, child, annotation_execution, out)
        }),
    }
}

/// `PythonDependencyAuthority.declarations` under one annotation policy.
pub fn definition_declarations(
    tree: &Tree,
    node: NodeId,
    annotation_execution: AnnotationExecution,
) -> Declarations {
    let regions = regions(tree, node, annotation_execution);
    if regions.kind == RegionKind::Comprehension {
        let mut nonlocals = BTreeSet::new();
        for &expression in &regions.body {
            named_expression_targets(tree, expression, annotation_execution, &mut nonlocals);
        }
        return Declarations {
            bound: regions.parameters.into_iter().collect(),
            globals: BTreeSet::new(),
            nonlocals,
            clears: Vec::new(),
            has_handlers: false,
        };
    }
    scope_declarations(
        tree,
        &regions.body,
        &regions.parameters,
        annotation_execution,
    )
}
