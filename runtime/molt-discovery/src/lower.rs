//! Lower Ruff's AST into the CPython-shaped [`Tree`].
//!
//! Ruff and CPython agree on most node ranges. The differences this module
//! corrects, each proven by the CPython differential:
//!
//! - A decorated `def`/`class` starts at its keyword (`async`, `def`,
//!   `class`), not at its first decorator.
//! - `elif` clauses become nested `If` nodes in `orelse`, each spanning to the
//!   end of the chain.
//! - A generator expression that is a call's sole argument spans the call's
//!   parentheses.
//! - Implicitly concatenated strings, f-strings and t-strings become one
//!   `Constant`, `JoinedStr` or `TemplateStr`. Adjacent literal pieces,
//!   including `=` debug text, merge into one `Constant` spanning from the
//!   first piece to the last; empty pieces vanish.
//! - Ruff's `Parameters` become `arguments`: defaults align to the trailing
//!   positional parameters and `kw_defaults` to the keyword-only ones.

use std::borrow::Cow;

use ruff_python_ast::{self as ast, Expr, Pattern, Stmt, TypeParam};
use ruff_text_size::{Ranged, TextRange, TextSize};

use crate::{PythonString, TargetMinor, literal};

use crate::tree::{Constant, Ctx, Node, NodeId, Position, Tree};
use crate::value::PyInt;

/// Line starts of a source, with CPython's newline rules (`\n`, `\r\n`, `\r`).
pub struct LineIndex {
    starts: ruff_source_file::LineIndex,
}

impl LineIndex {
    pub fn new(source: &str) -> Self {
        let starts = ruff_source_file::LineIndex::from_source_text(source);
        Self { starts }
    }

    /// The 1-based line and UTF-8 byte column of an offset.
    pub fn location(&self, offset: TextSize) -> (u32, u32) {
        // CPython AST columns count UTF-8 bytes, including within a multibyte line.
        let starts = self.starts.line_starts();
        let line = starts.partition_point(|start| *start <= offset);
        (line as u32, (offset - starts[line - 1]).to_u32())
    }

    pub fn position(&self, range: TextRange) -> Position {
        let (line, col) = self.location(range.start());
        let (end_line, end_col) = self.location(range.end());
        Position {
            line,
            col,
            end_line,
            end_col,
        }
    }
}

/// Build the CPython-shaped tree of a parsed module.
pub fn lower_module(module: &ast::ModModule, source: &str, target: TargetMinor) -> Tree {
    let mut lower = Lower {
        source,
        target,
        lines: LineIndex::new(source),
        tree: Tree {
            target,
            symbols: Default::default(),
            nodes: Vec::new(),
            positions: Vec::new(),
            parents: Vec::new(),
            import_bindings: std::collections::HashMap::new(),
            definition_names: std::collections::HashMap::new(),
            future_annotations: future_annotations(module, target),
            annotation_text: std::collections::HashMap::new(),
        },
        unicode_literals: std::collections::HashSet::new(),
    };
    let root = lower.reserve(None);
    let body = lower.stmts(&module.body, root);
    lower.set(root, Node::Module { body });
    lower.tree
}

fn future_annotations(module: &ast::ModModule, target: TargetMinor) -> bool {
    let doc = matches!(module.body.first(), Some(Stmt::Expr(expr)) if matches!(expr.value.as_ref(), Expr::StringLiteral(_)));
    module.body[usize::from(doc)..]
        .iter()
        .map_while(|stmt| match stmt {
            Stmt::ImportFrom(import)
                if import
                    .module
                    .as_ref()
                    .is_some_and(|module| module.as_str() == "__future__")
                    && (import.level == 0 || target == TargetMinor::Py312)
                    && !import.is_lazy =>
            {
                Some(&import.names)
            }
            _ => None,
        })
        .flatten()
        .any(|alias| alias.name.as_str() == "annotations")
}

/// A stringized annotation is the compiler's spelling of the decoded tree.
/// The enclosing expression sets a minimum precedence. Only a subscript
/// accepts an ungrouped tuple, and union associates to the left.
fn annotation_text(lower: &Lower, root: NodeId) -> Option<Box<str>> {
    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    enum Level {
        Tuple,
        Union,
        Unary,
        Primary,
    }
    fn write(lower: &Lower, id: NodeId, level: Level, out: &mut String) -> Option<()> {
        match lower.tree.node(id) {
            Node::Name { id, .. } => out.push_str(id),
            Node::Constant { value } => match value {
                Constant::None => out.push_str("None"),
                Constant::True => out.push_str("True"),
                Constant::False => out.push_str("False"),
                Constant::Ellipsis => out.push_str("..."),
                Constant::Int(value) => {
                    use std::fmt::Write;
                    // The sign is a separate syntax node. Include the magnitude
                    // of i64::MIN without unbounded decimal conversion.
                    match value {
                        PyInt::Small(n) => write!(out, "{n}").ok()?,
                        PyInt::Big(n) if n.bits() <= u64::BITS.into() => write!(out, "{n}").ok()?,
                        PyInt::Big(_) => return None,
                    }
                }
                // Other code points require the target's printability table.
                Constant::Str(s) if s.as_surrogatepass_bytes().is_ascii() => {
                    if lower.unicode_literals.contains(&id) {
                        out.push('u');
                    }
                    out.push_str(&s.repr())
                }
                _ => return None,
            },
            Node::Attribute { value, attr, .. } => {
                write(lower, *value, Level::Primary, out)?;
                // Separate the attribute delimiter from a decimal token.
                if matches!(
                    lower.tree.node(*value),
                    Node::Constant {
                        value: Constant::Int(_)
                    }
                ) {
                    out.push(' ');
                }
                out.push('.');
                out.push_str(attr);
            }
            Node::Subscript { value, slice, .. } => {
                write(lower, *value, Level::Primary, out)?;
                out.push('[');
                write(lower, *slice, Level::Tuple, out)?;
                out.push(']');
            }
            Node::UnaryOp { op, operand } => {
                let sign = match op {
                    ast::UnaryOp::UAdd => '+',
                    ast::UnaryOp::USub => '-',
                    _ => return None,
                };
                let group = level > Level::Unary;
                if group {
                    out.push('(');
                }
                out.push(sign);
                write(lower, *operand, Level::Unary, out)?;
                if group {
                    out.push(')');
                }
            }
            Node::BinOp {
                left,
                op: ast::Operator::BitOr,
                right,
            } => {
                let group = level > Level::Union;
                if group {
                    out.push('(');
                }
                write(lower, *left, Level::Union, out)?;
                out.push_str(" | ");
                write(lower, *right, Level::Unary, out)?;
                if group {
                    out.push(')');
                }
            }
            node @ (Node::Tuple { elts, .. } | Node::List { elts, .. } | Node::Set { elts }) => {
                let (open, close) = match node {
                    Node::List { .. } => ("[", "]"),
                    Node::Set { .. } => ("{", "}"),
                    _ if elts.is_empty() || level > Level::Tuple => ("(", ")"),
                    _ => ("", ""),
                };
                out.push_str(open);
                for (index, &item) in elts.iter().enumerate() {
                    if index != 0 {
                        out.push_str(", ");
                    }
                    write(lower, item, Level::Union, out)?;
                }
                if elts.len() == 1 && matches!(node, Node::Tuple { .. }) {
                    out.push(',');
                }
                out.push_str(close);
            }
            Node::Dict { keys, values } => {
                out.push('{');
                for (index, (&key, &value)) in keys.iter().zip(values).enumerate() {
                    if index != 0 {
                        out.push_str(", ");
                    }
                    write(lower, key?, Level::Union, out)?;
                    out.push_str(": ");
                    write(lower, value, Level::Union, out)?;
                }
                out.push('}');
            }
            _ => return None,
        }
        Some(())
    }
    let mut out = String::new();
    write(lower, root, Level::Union, &mut out)?;
    Some(out.into_boxed_str())
}

struct Lower<'a> {
    source: &'a str,
    target: TargetMinor,
    lines: LineIndex,
    tree: Tree,
    /// Strings whose first token starts with a lowercase `u`: the tokens
    /// whose `Constant.kind` CPython sets.
    unicode_literals: std::collections::HashSet<NodeId>,
}

/// A literal piece of an implicitly concatenated string expression.
struct Piece {
    value: PythonString,
    range: TextRange,
}

/// One element of a lowered `JoinedStr`/`TemplateStr`: a literal piece or a
/// lowered interpolation node.
enum Element {
    Literal(Piece),
    Node(NodeId),
}

fn ctx(context: ast::ExprContext) -> Ctx {
    match context {
        ast::ExprContext::Store => Ctx::Store,
        ast::ExprContext::Del => Ctx::Del,
        ast::ExprContext::Load | ast::ExprContext::Invalid => Ctx::Load,
    }
}

fn name(identifier: &ast::Identifier) -> Box<str> {
    identifier.id.as_str().into()
}

impl<'a> Lower<'a> {
    /// Allocate a node slot before its children so ids stay in pre-order.
    fn reserve(&mut self, parent: Option<NodeId>) -> NodeId {
        let id = NodeId(self.tree.nodes.len() as u32);
        self.tree.nodes.push(Node::Pass);
        self.tree.positions.push(None);
        self.tree.parents.push(parent);
        id
    }

    fn set(&mut self, id: NodeId, node: Node) {
        self.tree.nodes[id.index()] = node;
    }

    fn at(&mut self, id: NodeId, range: TextRange) {
        self.tree.positions[id.index()] = Some(self.lines.position(range));
    }

    /// A compound statement whose block ends in a same-line `;` spans it.
    fn at_compound(&mut self, id: NodeId, range: TextRange) {
        let end = self.compound_end(range.end());
        self.at(id, TextRange::new(range.start(), end));
    }

    fn compound_end(&self, end: TextSize) -> TextSize {
        let bytes = self.source.as_bytes();
        let mut index = end.to_usize();
        while index < bytes.len() && matches!(bytes[index], b' ' | b'\t' | b'\x0c') {
            index += 1;
        }
        if bytes.get(index) == Some(&b';') {
            TextSize::new(index as u32 + 1)
        } else {
            end
        }
    }

    fn stmts(&mut self, body: &[Stmt], parent: NodeId) -> Box<[NodeId]> {
        body.iter().map(|stmt| self.stmt(stmt, parent)).collect()
    }

    fn exprs(&mut self, exprs: &[Expr], parent: NodeId) -> Box<[NodeId]> {
        exprs.iter().map(|expr| self.expr(expr, parent)).collect()
    }

    fn opt_expr(&mut self, expr: Option<&Expr>, parent: NodeId) -> Option<NodeId> {
        expr.map(|expr| self.expr(expr, parent))
    }

    /// Where a definition's keyword begins: CPython positions a decorated
    /// `def`/`class` there, after its decorators.
    fn definition_start(
        &self,
        range: TextRange,
        name_start: TextSize,
        has_decorators: bool,
        keyword: &str,
        is_async: bool,
    ) -> TextSize {
        if !has_decorators {
            return range.start();
        }
        let bytes = self.source.as_bytes();
        let skip_back = |mut end: usize| {
            loop {
                while end > 0 && matches!(bytes[end - 1], b' ' | b'\t' | b'\x0c') {
                    end -= 1;
                }
                // A backslash continuation joins the keyword and the name.
                if end >= 2 && bytes[end - 1] == b'\n' && bytes[end - 2] == b'\\' {
                    end -= 2;
                } else if end >= 3 && &bytes[end - 3..end] == b"\\\r\n" {
                    end -= 3;
                } else if end >= 2 && bytes[end - 1] == b'\r' && bytes[end - 2] == b'\\' {
                    end -= 2;
                } else {
                    return end;
                }
            }
        };
        let end = skip_back(name_start.to_usize());
        let mut start = end - keyword.len();
        debug_assert_eq!(&self.source[start..end], keyword);
        if is_async {
            let end = skip_back(start);
            start = end - "async".len();
            debug_assert_eq!(&self.source[start..end], "async");
        }
        TextSize::new(start as u32)
    }

    fn annotation(&mut self, expr: &Expr, parent: NodeId) -> NodeId {
        let id = self.expr(expr, parent);
        if self.tree.future_annotations
            && let Some(text) = annotation_text(self, id)
        {
            self.tree.annotation_text.insert(id, text);
        }
        id
    }

    fn stmt(&mut self, stmt: &Stmt, parent: NodeId) -> NodeId {
        let id = self.reserve(Some(parent));
        let node = match stmt {
            Stmt::FunctionDef(def) => {
                let start = self.definition_start(
                    def.range,
                    def.name.range.start(),
                    !def.decorator_list.is_empty(),
                    "def",
                    def.is_async,
                );
                self.at_compound(id, TextRange::new(start, def.range.end()));
                let type_params = self.type_params(def.type_params.as_deref(), id);
                let args = self.arguments(Some(&def.parameters), id);
                let returns = def.returns.as_deref().map(|expr| self.annotation(expr, id));
                let body = self.stmts(&def.body, id);
                let decorator_list = def
                    .decorator_list
                    .iter()
                    .map(|decorator| self.expr(&decorator.expression, id))
                    .collect();
                Node::FunctionDef {
                    is_async: def.is_async,
                    name: name(&def.name),
                    args,
                    body,
                    decorator_list,
                    returns,
                    type_params,
                }
            }
            Stmt::ClassDef(class) => {
                let start = self.definition_start(
                    class.range,
                    class.name.range.start(),
                    !class.decorator_list.is_empty(),
                    "class",
                    false,
                );
                self.at_compound(id, TextRange::new(start, class.range.end()));
                let type_params = self.type_params(class.type_params.as_deref(), id);
                let (bases, keywords) = match class.arguments.as_deref() {
                    Some(arguments) => (
                        self.exprs(&arguments.args, id),
                        self.keywords(&arguments.keywords, id),
                    ),
                    None => (Box::default(), Box::default()),
                };
                let body = self.stmts(&class.body, id);
                let decorator_list = class
                    .decorator_list
                    .iter()
                    .map(|decorator| self.expr(&decorator.expression, id))
                    .collect();
                Node::ClassDef {
                    name: name(&class.name),
                    bases,
                    keywords,
                    body,
                    decorator_list,
                    type_params,
                }
            }
            Stmt::Return(ret) => {
                self.at(id, ret.range);
                Node::Return {
                    value: self.opt_expr(ret.value.as_deref(), id),
                }
            }
            Stmt::Delete(delete) => {
                self.at(id, delete.range);
                Node::Delete {
                    targets: self.exprs(&delete.targets, id),
                }
            }
            Stmt::TypeAlias(alias) => {
                self.at(id, alias.range);
                let name = self.expr(&alias.name, id);
                let type_params = self.type_params(alias.type_params.as_deref(), id);
                Node::TypeAlias {
                    name,
                    type_params,
                    value: self.expr(&alias.value, id),
                }
            }
            Stmt::Assign(assign) => {
                self.at(id, assign.range);
                let targets = self.exprs(&assign.targets, id);
                Node::Assign {
                    targets,
                    value: self.expr(&assign.value, id),
                    annotation: None,
                }
            }
            Stmt::AugAssign(assign) => {
                self.at(id, assign.range);
                let target = self.expr(&assign.target, id);
                Node::AugAssign {
                    target,
                    op: assign.op,
                    value: self.expr(&assign.value, id),
                }
            }
            Stmt::AnnAssign(assign) => {
                self.at(id, assign.range);
                let target = self.expr(&assign.target, id);
                let annotation = self.annotation(&assign.annotation, id);
                Node::AnnAssign {
                    target,
                    annotation,
                    value: self.opt_expr(assign.value.as_deref(), id),
                    simple: assign.simple,
                }
            }
            Stmt::For(for_) => {
                self.at_compound(id, for_.range);
                let target = self.expr(&for_.target, id);
                let iter = self.expr(&for_.iter, id);
                let body = self.stmts(&for_.body, id);
                Node::For {
                    is_async: for_.is_async,
                    target,
                    iter,
                    body,
                    orelse: self.stmts(&for_.orelse, id),
                }
            }
            Stmt::While(while_) => {
                self.at_compound(id, while_.range);
                let test = self.expr(&while_.test, id);
                let body = self.stmts(&while_.body, id);
                Node::While {
                    test,
                    body,
                    orelse: self.stmts(&while_.orelse, id),
                }
            }
            Stmt::If(if_) => {
                self.at_compound(id, if_.range);
                let test = self.expr(&if_.test, id);
                let body = self.stmts(&if_.body, id);
                let orelse = self.elif_chain(
                    &if_.elif_else_clauses,
                    self.compound_end(if_.range.end()),
                    id,
                );
                Node::If { test, body, orelse }
            }
            Stmt::With(with) => {
                self.at_compound(id, with.range);
                let items = with
                    .items
                    .iter()
                    .map(|item| {
                        let item_id = self.reserve(Some(id));
                        let context_expr = self.expr(&item.context_expr, item_id);
                        let optional_vars = self.opt_expr(item.optional_vars.as_deref(), item_id);
                        self.set(
                            item_id,
                            Node::WithItem {
                                context_expr,
                                optional_vars,
                            },
                        );
                        item_id
                    })
                    .collect();
                Node::With {
                    is_async: with.is_async,
                    items,
                    body: self.stmts(&with.body, id),
                }
            }
            Stmt::Match(match_) => {
                self.at_compound(id, match_.range);
                let subject = self.expr(&match_.subject, id);
                let cases = match_
                    .cases
                    .iter()
                    .map(|case| {
                        let case_id = self.reserve(Some(id));
                        let pattern = self.pattern(&case.pattern, case_id);
                        let guard = self.opt_expr(case.guard.as_deref(), case_id);
                        let body = self.stmts(&case.body, case_id);
                        self.set(
                            case_id,
                            Node::MatchCase {
                                pattern,
                                guard,
                                body,
                            },
                        );
                        case_id
                    })
                    .collect();
                Node::Match { subject, cases }
            }
            Stmt::Raise(raise) => {
                self.at(id, raise.range);
                let exc = self.opt_expr(raise.exc.as_deref(), id);
                Node::Raise {
                    exc,
                    cause: self.opt_expr(raise.cause.as_deref(), id),
                }
            }
            Stmt::Try(try_) => {
                self.at_compound(id, try_.range);
                let body = self.stmts(&try_.body, id);
                let handlers = try_
                    .handlers
                    .iter()
                    .map(|handler| {
                        let ast::ExceptHandler::ExceptHandler(handler) = handler;
                        let handler_id = self.reserve(Some(id));
                        self.at_compound(handler_id, handler.range);
                        let type_ = self.opt_expr(handler.type_.as_deref(), handler_id);
                        let body = self.stmts(&handler.body, handler_id);
                        self.set(
                            handler_id,
                            Node::ExceptHandler {
                                type_,
                                name: handler.name.as_ref().map(name),
                                body,
                            },
                        );
                        handler_id
                    })
                    .collect();
                let orelse = self.stmts(&try_.orelse, id);
                Node::Try {
                    is_star: try_.is_star,
                    body,
                    handlers,
                    orelse,
                    finalbody: self.stmts(&try_.finalbody, id),
                }
            }
            Stmt::Assert(assert) => {
                self.at(id, assert.range);
                let test = self.expr(&assert.test, id);
                Node::Assert {
                    test,
                    msg: self.opt_expr(assert.msg.as_deref(), id),
                }
            }
            Stmt::Import(import) => {
                self.at(id, import.range);
                Node::Import {
                    names: self.aliases(&import.names, id),
                    is_lazy: import.is_lazy,
                }
            }
            Stmt::ImportFrom(import) => {
                self.at(id, import.range);
                Node::ImportFrom {
                    module: import.module.as_ref().map(name),
                    names: self.aliases(&import.names, id),
                    level: import.level,
                    is_lazy: import.is_lazy,
                }
            }
            Stmt::Global(global) => {
                self.at(id, global.range);
                Node::Global {
                    names: global.names.iter().map(name).collect(),
                }
            }
            Stmt::Nonlocal(nonlocal) => {
                self.at(id, nonlocal.range);
                Node::Nonlocal {
                    names: nonlocal.names.iter().map(name).collect(),
                }
            }
            Stmt::Expr(expr) => {
                self.at(id, expr.range);
                Node::Expr {
                    value: self.expr(&expr.value, id),
                }
            }
            Stmt::Pass(pass) => {
                self.at(id, pass.range);
                Node::Pass
            }
            Stmt::Break(stmt) => {
                self.at(id, stmt.range);
                Node::Break
            }
            Stmt::Continue(stmt) => {
                self.at(id, stmt.range);
                Node::Continue
            }
            Stmt::IpyEscapeCommand(_) => {
                unreachable!("module-mode parses carry no IPython escapes")
            }
        };
        self.set(id, node);
        id
    }

    /// `elif`/`else` clauses: each `elif` is a nested `If` in `orelse` that
    /// spans from its keyword to the end of the chain.
    fn elif_chain(
        &mut self,
        clauses: &[ast::ElifElseClause],
        end: TextSize,
        parent: NodeId,
    ) -> Box<[NodeId]> {
        let Some((first, rest)) = clauses.split_first() else {
            return Box::default();
        };
        match &first.test {
            None => self.stmts(&first.body, parent),
            Some(test) => {
                let id = self.reserve(Some(parent));
                self.at(id, TextRange::new(first.range.start(), end));
                let test = self.expr(test, id);
                let body = self.stmts(&first.body, id);
                let orelse = self.elif_chain(rest, end, id);
                self.set(id, Node::If { test, body, orelse });
                Box::new([id])
            }
        }
    }

    fn aliases(&mut self, aliases: &[ast::Alias], parent: NodeId) -> Box<[NodeId]> {
        aliases
            .iter()
            .map(|alias| {
                let id = self.reserve(Some(parent));
                self.at(id, alias.range);
                self.set(
                    id,
                    Node::Alias {
                        name: name(&alias.name),
                        asname: alias.asname.as_ref().map(name),
                    },
                );
                id
            })
            .collect()
    }

    fn keywords(&mut self, keywords: &[ast::Keyword], parent: NodeId) -> Box<[NodeId]> {
        keywords
            .iter()
            .map(|keyword| {
                let id = self.reserve(Some(parent));
                self.at(id, keyword.range);
                let value = self.expr(&keyword.value, id);
                self.set(
                    id,
                    Node::Keyword {
                        arg: keyword.arg.as_ref().map(name),
                        value,
                    },
                );
                id
            })
            .collect()
    }

    fn type_params(&mut self, params: Option<&ast::TypeParams>, parent: NodeId) -> Box<[NodeId]> {
        let Some(params) = params else {
            return Box::default();
        };
        params
            .type_params
            .iter()
            .map(|param| {
                let id = self.reserve(Some(parent));
                let node = match param {
                    TypeParam::TypeVar(var) => {
                        self.at(id, var.range);
                        let bound = self.opt_expr(var.bound.as_deref(), id);
                        Node::TypeVar {
                            name: name(&var.name),
                            bound,
                            default_value: self.opt_expr(var.default.as_deref(), id),
                        }
                    }
                    TypeParam::ParamSpec(spec) => {
                        self.at(id, spec.range);
                        Node::ParamSpec {
                            name: name(&spec.name),
                            default_value: self.opt_expr(spec.default.as_deref(), id),
                        }
                    }
                    TypeParam::TypeVarTuple(tuple) => {
                        self.at(id, tuple.range);
                        Node::TypeVarTuple {
                            name: name(&tuple.name),
                            default_value: self.opt_expr(tuple.default.as_deref(), id),
                        }
                    }
                };
                self.set(id, node);
                id
            })
            .collect()
    }

    /// `*args`/`**kwargs`: CPython's `arg` starts at the name, after the stars.
    fn star_parameter(&mut self, parameter: &ast::Parameter, parent: NodeId) -> NodeId {
        let id = self.parameter(parameter, parent);
        self.at(
            id,
            TextRange::new(parameter.name.range.start(), parameter.range.end()),
        );
        id
    }

    fn parameter(&mut self, parameter: &ast::Parameter, parent: NodeId) -> NodeId {
        let id = self.reserve(Some(parent));
        self.at(id, parameter.range);
        let annotation = parameter
            .annotation
            .as_deref()
            .map(|expr| self.annotation(expr, id));
        self.set(
            id,
            Node::Arg {
                arg: name(&parameter.name),
                annotation,
            },
        );
        id
    }

    fn arguments(&mut self, parameters: Option<&ast::Parameters>, parent: NodeId) -> NodeId {
        let id = self.reserve(Some(parent));
        let Some(parameters) = parameters else {
            self.set(
                id,
                Node::Arguments {
                    posonlyargs: Box::default(),
                    args: Box::default(),
                    vararg: None,
                    kwonlyargs: Box::default(),
                    kw_defaults: Box::default(),
                    kwarg: None,
                    defaults: Box::default(),
                },
            );
            return id;
        };
        let posonlyargs: Box<[NodeId]> = parameters
            .posonlyargs
            .iter()
            .map(|param| self.parameter(&param.parameter, id))
            .collect();
        let args: Box<[NodeId]> = parameters
            .args
            .iter()
            .map(|param| self.parameter(&param.parameter, id))
            .collect();
        let vararg = parameters
            .vararg
            .as_deref()
            .map(|param| self.star_parameter(param, id));
        let kwonlyargs: Box<[NodeId]> = parameters
            .kwonlyargs
            .iter()
            .map(|param| self.parameter(&param.parameter, id))
            .collect();
        let kw_defaults = parameters
            .kwonlyargs
            .iter()
            .map(|param| self.opt_expr(param.default.as_deref(), id))
            .collect();
        let kwarg = parameters
            .kwarg
            .as_deref()
            .map(|param| self.star_parameter(param, id));
        let defaults = parameters
            .posonlyargs
            .iter()
            .chain(parameters.args.iter())
            .filter_map(|param| param.default.as_deref())
            .map(|default| self.expr(default, id))
            .collect();
        self.set(
            id,
            Node::Arguments {
                posonlyargs,
                args,
                vararg,
                kwonlyargs,
                kw_defaults,
                kwarg,
                defaults,
            },
        );
        id
    }

    fn comprehensions(
        &mut self,
        generators: &[ast::Comprehension],
        parent: NodeId,
    ) -> Box<[NodeId]> {
        generators
            .iter()
            .map(|generator| {
                let id = self.reserve(Some(parent));
                let target = self.expr(&generator.target, id);
                let iter = self.expr(&generator.iter, id);
                let ifs = self.exprs(&generator.ifs, id);
                self.set(
                    id,
                    Node::Comprehension {
                        target,
                        iter,
                        ifs,
                        is_async: generator.is_async,
                    },
                );
                id
            })
            .collect()
    }

    fn constant(&mut self, value: Constant, range: TextRange, parent: NodeId) -> NodeId {
        let id = self.reserve(Some(parent));
        self.at(id, range);
        self.set(id, Node::Constant { value });
        id
    }

    fn expr(&mut self, expr: &Expr, parent: NodeId) -> NodeId {
        self.expr_at(expr, parent, None)
    }

    /// Lower an expression; `range` overrides its position (a sole
    /// generator argument spans its call's parentheses).
    fn expr_at(&mut self, expr: &Expr, parent: NodeId, range: Option<TextRange>) -> NodeId {
        match expr {
            Expr::StringLiteral(string) => {
                let mut parts = (&string.value).into_iter();
                let mut value =
                    literal::ordinary(self.source, parts.next().expect("literal token"));
                for part in parts {
                    value.push_python_string(&literal::ordinary(self.source, part));
                }
                let id = self.constant(Constant::Str(value), string.range, parent);
                if self.tree.future_annotations
                    && self.source[string.range.start().to_usize()..].starts_with('u')
                {
                    self.unicode_literals.insert(id);
                }
                return id;
            }
            Expr::BytesLiteral(bytes) => {
                return self.constant(
                    Constant::Bytes(bytes.value.bytes().collect()),
                    bytes.range,
                    parent,
                );
            }
            Expr::NumberLiteral(number) => {
                let value = match &number.value {
                    ast::Number::Int(int) => Constant::Int(match int.as_i64() {
                        Some(small) => PyInt::Small(small),
                        None => PyInt::parse_literal(&int.to_string())
                            .expect("the parser admits only valid integer literals"),
                    }),
                    ast::Number::Float(value) => Constant::Float(*value),
                    ast::Number::Complex { real, imag } => Constant::Complex(*real, *imag),
                };
                return self.constant(value, number.range, parent);
            }
            Expr::BooleanLiteral(boolean) => {
                let value = if boolean.value {
                    Constant::True
                } else {
                    Constant::False
                };
                return self.constant(value, boolean.range, parent);
            }
            Expr::NoneLiteral(none) => return self.constant(Constant::None, none.range, parent),
            Expr::EllipsisLiteral(ellipsis) => {
                return self.constant(Constant::Ellipsis, ellipsis.range, parent);
            }
            _ => {}
        }
        let id = self.reserve(Some(parent));
        self.at(id, range.unwrap_or_else(|| expr.range()));
        let node = match expr {
            Expr::BoolOp(op) => Node::BoolOp {
                op: op.op,
                values: self.exprs(&op.values, id),
            },
            Expr::Named(named) => {
                let target = self.expr(&named.target, id);
                Node::NamedExpr {
                    target,
                    value: self.expr(&named.value, id),
                }
            }
            Expr::BinOp(op) => {
                let left = self.expr(&op.left, id);
                Node::BinOp {
                    left,
                    op: op.op,
                    right: self.expr(&op.right, id),
                }
            }
            Expr::UnaryOp(op) => Node::UnaryOp {
                op: op.op,
                operand: self.expr(&op.operand, id),
            },
            Expr::Lambda(lambda) => {
                let args = self.arguments(lambda.parameters.as_deref(), id);
                Node::Lambda {
                    args,
                    body: self.expr(&lambda.body, id),
                }
            }
            Expr::If(if_) => {
                let test = self.expr(&if_.test, id);
                let body = self.expr(&if_.body, id);
                Node::IfExp {
                    test,
                    body,
                    orelse: self.expr(&if_.orelse, id),
                }
            }
            Expr::Dict(dict) => {
                let keys = dict
                    .items
                    .iter()
                    .map(|item| self.opt_expr(item.key.as_ref(), id))
                    .collect();
                let values = dict
                    .items
                    .iter()
                    .map(|item| self.expr(&item.value, id))
                    .collect();
                Node::Dict { keys, values }
            }
            Expr::Set(set) => Node::Set {
                elts: self.exprs(&set.elts, id),
            },
            Expr::ListComp(comp) => {
                let elt = self.expr(&comp.elt, id);
                Node::ListComp {
                    elt,
                    generators: self.comprehensions(&comp.generators, id),
                }
            }
            Expr::SetComp(comp) => {
                let elt = self.expr(&comp.elt, id);
                Node::SetComp {
                    elt,
                    generators: self.comprehensions(&comp.generators, id),
                }
            }
            Expr::DictComp(comp) => {
                // `{**m for m in ms}` (3.15): CPython's key is the unpacked
                // mapping and its value is absent.
                let (key, value) = match comp.key.as_deref() {
                    Some(key) => {
                        let key = self.expr(key, id);
                        (key, Some(self.expr(&comp.value, id)))
                    }
                    None => (self.expr(&comp.value, id), None),
                };
                Node::DictComp {
                    key,
                    value,
                    generators: self.comprehensions(&comp.generators, id),
                }
            }
            Expr::Generator(generator) => {
                let elt = self.expr(&generator.elt, id);
                Node::GeneratorExp {
                    elt,
                    generators: self.comprehensions(&generator.generators, id),
                }
            }
            Expr::Await(await_) => Node::Await {
                value: self.expr(&await_.value, id),
            },
            Expr::Yield(yield_) => Node::Yield {
                value: self.opt_expr(yield_.value.as_deref(), id),
            },
            Expr::YieldFrom(yield_) => Node::YieldFrom {
                value: self.expr(&yield_.value, id),
            },
            Expr::Compare(compare) => {
                let (left, rest) = compare
                    .operands
                    .split_first()
                    .expect("a comparison has a left operand");
                let left = self.expr(left, id);
                Node::Compare {
                    left,
                    ops: compare.ops.clone(),
                    comparators: self.exprs(rest, id),
                }
            }
            Expr::Call(call) => {
                let func = self.expr(&call.func, id);
                let arguments = &call.arguments;
                let sole_generator = arguments.args.len() == 1
                    && arguments.keywords.is_empty()
                    && matches!(
                        &arguments.args[0],
                        Expr::Generator(generator) if !generator.parenthesized
                    );
                let args = if sole_generator {
                    Box::from([self.expr_at(&arguments.args[0], id, Some(arguments.range))])
                } else {
                    self.exprs(&arguments.args, id)
                };
                Node::Call {
                    func,
                    args,
                    keywords: self.keywords(&arguments.keywords, id),
                }
            }
            Expr::FString(fstring) => {
                let mut elements = Vec::new();
                for part in fstring.value.iter() {
                    match part {
                        ast::FStringPartRef::Literal(literal) => {
                            elements.push(Element::Literal(Piece {
                                value: literal::ordinary(self.source, literal),
                                range: literal.range,
                            }))
                        }
                        ast::FStringPartRef::FString(part) => self.interpolated_elements(
                            &part.elements,
                            id,
                            false,
                            literal::Escapes::from_flags(part.flags),
                            &mut elements,
                        ),
                    }
                }
                Node::JoinedStr {
                    values: self.merge(elements, id),
                }
            }
            Expr::TString(tstring) => {
                let mut elements = Vec::new();
                for part in tstring.value.iter() {
                    self.interpolated_elements(
                        &part.elements,
                        id,
                        true,
                        literal::Escapes::from_flags(part.flags),
                        &mut elements,
                    );
                }
                Node::TemplateStr {
                    values: self.merge(elements, id),
                }
            }
            Expr::Attribute(attribute) => Node::Attribute {
                value: self.expr(&attribute.value, id),
                attr: name(&attribute.attr),
                ctx: ctx(attribute.ctx),
            },
            Expr::Subscript(subscript) => {
                let value = self.expr(&subscript.value, id);
                Node::Subscript {
                    value,
                    slice: self.expr(&subscript.slice, id),
                    ctx: ctx(subscript.ctx),
                }
            }
            Expr::Starred(starred) => Node::Starred {
                value: self.expr(&starred.value, id),
                ctx: ctx(starred.ctx),
            },
            Expr::Name(name) => Node::Name {
                id: name.id.as_str().into(),
                ctx: ctx(name.ctx),
            },
            Expr::List(list) => Node::List {
                elts: self.exprs(&list.elts, id),
                ctx: ctx(list.ctx),
            },
            Expr::Tuple(tuple) => Node::Tuple {
                elts: self.exprs(&tuple.elts, id),
                ctx: ctx(tuple.ctx),
            },
            Expr::Slice(slice) => {
                let lower = self.opt_expr(slice.lower.as_deref(), id);
                let upper = self.opt_expr(slice.upper.as_deref(), id);
                Node::Slice {
                    lower,
                    upper,
                    step: self.opt_expr(slice.step.as_deref(), id),
                }
            }
            Expr::StringLiteral(_)
            | Expr::BytesLiteral(_)
            | Expr::NumberLiteral(_)
            | Expr::BooleanLiteral(_)
            | Expr::NoneLiteral(_)
            | Expr::EllipsisLiteral(_) => unreachable!("constants return above"),
            Expr::IpyEscapeCommand(_) => {
                unreachable!("module-mode parses carry no IPython escapes")
            }
        };
        self.set(id, node);
        id
    }

    /// Lower an f-string's or t-string's elements in order. `=` debug text is
    /// a literal piece before its interpolation.
    fn interpolated_elements(
        &mut self,
        elements: &ast::InterpolatedStringElements,
        parent: NodeId,
        template: bool,
        escapes: literal::Escapes,
        out: &mut Vec<Element>,
    ) {
        for element in elements.iter() {
            match element {
                ast::InterpolatedStringElement::Literal(literal) => {
                    out.push(Element::Literal(Piece {
                        value: literal::interpolated(self.source, literal, escapes)
                            .expect("source admission checked the f-string or t-string literal"),
                        range: literal.range,
                    }))
                }
                ast::InterpolatedStringElement::Interpolation(interpolation) => {
                    if let Some(debug) = &interpolation.debug_text {
                        let start = interpolation.range.start() + TextSize::new(1);
                        out.push(Element::Literal(Piece {
                            value: interpolation_source_text(debug.as_str(), self.target)
                                .as_ref()
                                .into(),
                            range: TextRange::at(start, TextSize::of(debug.as_str())),
                        }));
                    }
                    out.push(Element::Node(self.interpolation(
                        interpolation,
                        parent,
                        template,
                        escapes,
                    )));
                }
            }
        }
    }

    fn interpolation(
        &mut self,
        interpolation: &ast::InterpolatedElement,
        parent: NodeId,
        template: bool,
        escapes: literal::Escapes,
    ) -> NodeId {
        let id = self.reserve(Some(parent));
        self.at(id, interpolation.range);
        let value = self.expr(&interpolation.expression, id);
        let conversion = interpolation.conversion;
        // A debug expression without a conversion or format spec formats
        // with `repr` (CPython sets conversion `r`).
        let conversion = if interpolation.debug_text.is_some()
            && conversion == ast::ConversionFlag::None
            && interpolation.format_spec.is_none()
        {
            ast::ConversionFlag::Repr
        } else {
            conversion
        };
        let format_spec = interpolation.format_spec.as_deref().map(|spec| {
            let spec_id = self.reserve(Some(id));
            // CPython's spec starts at its `:`; Ruff's after it.
            self.at(
                spec_id,
                TextRange::new(spec.range.start() - TextSize::new(1), spec.range.end()),
            );
            let mut elements = Vec::new();
            self.interpolated_elements(
                &spec.elements,
                spec_id,
                false,
                escapes.format_spec(self.target),
                &mut elements,
            );
            let values = self.merge(elements, spec_id);
            self.set(spec_id, Node::JoinedStr { values });
            spec_id
        });
        let node = if template {
            // The source between `{` and the `=`, conversion, spec or `}`.
            let text = match &interpolation.debug_text {
                Some(debug) => {
                    let text = interpolation_source_text(debug.as_str(), self.target);
                    let mut expression = text.as_ref();
                    loop {
                        let trimmed = expression.trim_end();
                        if expression[trimmed.len()..].contains('\n')
                            && let Some(continued) = trimmed.strip_suffix('\\')
                        {
                            expression = continued;
                        } else {
                            break trimmed.strip_suffix('=').unwrap_or(&text).into();
                        }
                    }
                }
                None => {
                    let start = interpolation.range.start().to_usize() + 1;
                    let mut end = match interpolation.format_spec.as_deref() {
                        Some(spec) => spec.range.start().to_usize() - 1,
                        None => interpolation.range.end().to_usize() - 1,
                    };
                    if interpolation.conversion != ast::ConversionFlag::None {
                        end -= 2;
                    }
                    interpolation_source_text(&self.source[start..end], self.target)
                        .as_ref()
                        .into()
                }
            };
            Node::Interpolation {
                value,
                text,
                conversion,
                format_spec,
            }
        } else {
            Node::FormattedValue {
                value,
                conversion,
                format_spec,
            }
        };
        self.set(id, node);
        id
    }

    /// Merge adjacent literal pieces into `Constant` nodes, dropping empty
    /// ones. The merged constant spans from its first piece to its last.
    fn merge(&mut self, elements: Vec<Element>, parent: NodeId) -> Box<[NodeId]> {
        let mut values = Vec::new();
        let mut pending: Option<Piece> = None;
        for element in elements {
            match element {
                Element::Literal(piece) => {
                    if piece.value.is_empty() {
                        continue;
                    }
                    pending = Some(match pending.take() {
                        None => piece,
                        Some(mut merged) => {
                            merged.value.push_python_string(&piece.value);
                            merged.range = TextRange::new(merged.range.start(), piece.range.end());
                            merged
                        }
                    });
                }
                Element::Node(node) => {
                    if let Some(piece) = pending.take() {
                        values.push(self.constant(Constant::Str(piece.value), piece.range, parent));
                    }
                    values.push(node);
                }
            }
        }
        if let Some(piece) = pending.take() {
            values.push(self.constant(Constant::Str(piece.value), piece.range, parent));
        }
        values.into_boxed_slice()
    }

    fn pattern(&mut self, pattern: &Pattern, parent: NodeId) -> NodeId {
        let id = self.reserve(Some(parent));
        self.at(id, pattern.range());
        let node = match pattern {
            Pattern::MatchValue(value) => Node::MatchValue {
                value: self.expr(&value.value, id),
            },
            Pattern::MatchSingleton(singleton) => Node::MatchSingleton {
                value: match singleton.value {
                    ast::Singleton::None => Constant::None,
                    ast::Singleton::True => Constant::True,
                    ast::Singleton::False => Constant::False,
                },
            },
            Pattern::MatchSequence(sequence) => Node::MatchSequence {
                patterns: sequence
                    .patterns
                    .iter()
                    .map(|pattern| self.pattern(pattern, id))
                    .collect(),
            },
            Pattern::MatchMapping(mapping) => {
                let keys = self.exprs(&mapping.keys, id);
                Node::MatchMapping {
                    keys,
                    patterns: mapping
                        .patterns
                        .iter()
                        .map(|pattern| self.pattern(pattern, id))
                        .collect(),
                    rest: mapping.rest.as_ref().map(name),
                }
            }
            Pattern::MatchClass(class) => {
                let cls = self.expr(&class.cls, id);
                let patterns = class
                    .arguments
                    .patterns
                    .iter()
                    .map(|pattern| self.pattern(pattern, id))
                    .collect();
                let kwd_attrs = class
                    .arguments
                    .keywords
                    .iter()
                    .map(|keyword| name(&keyword.attr))
                    .collect();
                let kwd_patterns = class
                    .arguments
                    .keywords
                    .iter()
                    .map(|keyword| self.pattern(&keyword.pattern, id))
                    .collect();
                Node::MatchClass {
                    cls,
                    patterns,
                    kwd_attrs,
                    kwd_patterns,
                }
            }
            Pattern::MatchStar(star) => Node::MatchStar {
                name: star.name.as_ref().map(name),
            },
            Pattern::MatchAs(as_) => Node::MatchAs {
                pattern: as_
                    .pattern
                    .as_deref()
                    .map(|pattern| self.pattern(pattern, id)),
                name: as_.name.as_ref().map(name),
            },
            Pattern::MatchOr(or) => Node::MatchOr {
                patterns: or
                    .patterns
                    .iter()
                    .map(|pattern| self.pattern(pattern, id))
                    .collect(),
            },
        };
        self.set(id, node);
        id
    }
}

/// CPython's debug and template interpolation text. This is a projection of
/// the original delimited source, separate from the parsed expression. The
/// 3.12 tokenizer cuts at every hash, including one in a quoted expression.
/// Subsequent targets track quote and escape state in the text projection.
fn interpolation_source_text(text: &str, target: TargetMinor) -> Cow<'_, str> {
    let text = if text.contains('\r') {
        Cow::Owned(text.replace("\r\n", "\n").replace('\r', "\n"))
    } else {
        Cow::Borrowed(text)
    };
    if !text.contains('#') {
        return text;
    }
    let bytes = text.as_bytes();
    let mut out = None;
    let mut quote = None;
    let mut index = 0;
    let mut copied = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'#' && quote.is_none() {
            out.get_or_insert_with(|| String::with_capacity(text.len()))
                .push_str(&text[copied..index]);
            index += bytes[index..]
                .iter()
                .position(|&next| next == b'\n')
                .unwrap_or(bytes.len() - index);
            copied = index;
        } else if target != TargetMinor::Py312 && byte == b'\\' {
            index += 2;
        } else {
            if target != TargetMinor::Py312 && matches!(byte, b'\'' | b'"') {
                if quote.is_none() {
                    quote = Some(byte);
                } else if quote == Some(byte) {
                    quote = None;
                }
            }
            index += 1;
        }
    }
    if let Some(mut out) = out {
        out.push_str(&text[copied..]);
        Cow::Owned(out)
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_interpolation_uses_the_target_metadata_without_shortening_the_span() {
        let source = "f\"\"\"{(\n'#' # comment with Ω\r\n)=}\"\"\"";
        for target in TargetMinor::ALL {
            let parsed = crate::parse_module(source, target).unwrap();
            let tree = lower_module(parsed.parsed.syntax(), source, parsed.target);
            let Node::Module { body } = tree.node(Tree::ROOT) else {
                unreachable!()
            };
            let Node::Expr { value } = tree.node(body[0]) else {
                unreachable!()
            };
            let Node::JoinedStr { values } = tree.node(*value) else {
                unreachable!()
            };
            let Node::Constant {
                value: Constant::Str(prefix),
            } = tree.node(values[0])
            else {
                unreachable!()
            };
            let expected = if target == TargetMinor::Py312 {
                "(\n'\n)="
            } else {
                "(\n'#' \n)="
            };
            assert_eq!(prefix, expected);
            let span = tree.position(values[0]).unwrap();
            assert_eq!(
                (span.line, span.col, span.end_line, span.end_col),
                (1, 5, 3, 2)
            );
        }
    }

    #[test]
    fn typed_annotation_projection_keeps_normalized_text_and_declines_other_spellings() {
        let source = concat!(
            "from __future__ import annotations as flag\n",
            "value: list [ Missing ] = 1\n",
            "alias: Literal[\"\"\"original\"\"\"]\n",
            "proj: Callable [ [Missing, (A, B)], dict[str, T] | (U | V) ] = 1\n",
            "shapes: [{A:B},{C,D},tuple[E,],tuple[()],\"a'b\"]\n",
            "prefix: Literal[u'a' 'b', U'c', 'd' u'e']\n",
            "numbers: Tags[0x20, 6_4, (1).real, (-1).real, -0, +-1, -0x8000000000000000]\n",
            "signed: Literal[1, -1, T | -1, -(A | B), (-1)[x]]\n",
            "fallback: build_type()\n",
        );
        for target in TargetMinor::ALL {
            let parsed = crate::parse_module(source, target).unwrap();
            let tree = lower_module(parsed.parsed.syntax(), source, parsed.target);
            let Node::Module { body } = tree.node(Tree::ROOT) else {
                unreachable!()
            };
            assert!(tree.future_annotations());
            let observed = body[1..]
                .iter()
                .map(|&statement| {
                    let Node::AnnAssign { annotation, .. } = tree.node(statement) else {
                        unreachable!()
                    };
                    tree.annotation_text(*annotation)
                })
                .collect::<Vec<_>>();
            assert_eq!(
                observed,
                [
                    Some("list[Missing]"),
                    Some("Literal['original']"),
                    Some("Callable[[Missing, (A, B)], dict[str, T] | (U | V)]"),
                    Some(r#"[{A: B}, {C, D}, tuple[E,], tuple[()], "a'b"]"#),
                    Some("Literal[u'ab', 'c', 'de']"),
                    Some("Tags[32, 64, 1 .real, (-1).real, -0, +-1, -9223372036854775808]"),
                    Some("Literal[1, -1, T | -1, -(A | B), (-1)[x]]"),
                    None,
                ]
            );
        }
    }
}
