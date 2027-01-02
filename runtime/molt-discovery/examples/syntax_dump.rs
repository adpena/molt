//! Dump each admitted module's CPython-shaped tree, one node per line.
//!
//! Input lines: `<minor>\t<path>`. For each, a header `#\t<path>` and then
//! either `REFUSED` or one line per node in pre-order (CPython field order):
//! `<kind>|<stmt>,<expr>|<position>|<scalar fields>`. The CPython differential
//! (tests/test_molt_discovery_syntax.py) prints the same from `ast`.

#![allow(clippy::disallowed_methods)] // A probe of a developer. No build runs it.

use std::fmt::Write as _;
use std::io::{self, BufRead, Write};

use molt_discovery::{Constant, Ctx, Node, NodeId, TargetMinor, Tree, lower, parse_module};
use ruff_python_ast::{BoolOp, CmpOp, Operator, UnaryOp};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn constant(value: &Constant) -> String {
    match value {
        Constant::Str(text) => format!("str:{}", hex(text.as_surrogatepass_bytes())),
        Constant::Bytes(bytes) => format!("bytes:{}", hex(bytes)),
        Constant::True => "bool:True".into(),
        Constant::False => "bool:False".into(),
        Constant::Int(value) => format!("int:{value:?}"),
        Constant::Float(value) => format!("float:{:016x}", value.to_bits()),
        Constant::Complex(real, imag) => {
            format!("complex:{:016x}:{:016x}", real.to_bits(), imag.to_bits())
        }
        other => other.type_name().into(),
    }
}

fn ctx(ctx: Ctx) -> &'static str {
    match ctx {
        Ctx::Load => "Load",
        Ctx::Store => "Store",
        Ctx::Del => "Del",
    }
}

fn operator(op: Operator) -> &'static str {
    match op {
        Operator::Add => "Add",
        Operator::Sub => "Sub",
        Operator::Mult => "Mult",
        Operator::MatMult => "MatMult",
        Operator::Div => "Div",
        Operator::Mod => "Mod",
        Operator::Pow => "Pow",
        Operator::LShift => "LShift",
        Operator::RShift => "RShift",
        Operator::BitOr => "BitOr",
        Operator::BitXor => "BitXor",
        Operator::BitAnd => "BitAnd",
        Operator::FloorDiv => "FloorDiv",
    }
}

fn cmpop(op: CmpOp) -> &'static str {
    match op {
        CmpOp::Eq => "Eq",
        CmpOp::NotEq => "NotEq",
        CmpOp::Lt => "Lt",
        CmpOp::LtE => "LtE",
        CmpOp::Gt => "Gt",
        CmpOp::GtE => "GtE",
        CmpOp::Is => "Is",
        CmpOp::IsNot => "IsNot",
        CmpOp::In => "In",
        CmpOp::NotIn => "NotIn",
    }
}

fn opt(name: &Option<Box<str>>) -> &str {
    name.as_deref().unwrap_or("-")
}

fn attrs(node: &Node) -> String {
    match node {
        Node::FunctionDef { name, .. } | Node::ClassDef { name, .. } => name.to_string(),
        Node::AugAssign { op, .. } | Node::BinOp { op, .. } => operator(*op).into(),
        Node::UnaryOp { op, .. } => match op {
            UnaryOp::Invert => "Invert",
            UnaryOp::Not => "Not",
            UnaryOp::UAdd => "UAdd",
            UnaryOp::USub => "USub",
        }
        .into(),
        Node::BoolOp { op, .. } => match op {
            BoolOp::And => "And",
            BoolOp::Or => "Or",
        }
        .into(),
        Node::Compare { ops, .. } => ops
            .iter()
            .map(|op| cmpop(*op))
            .collect::<Vec<_>>()
            .join(","),
        Node::AnnAssign { simple, .. } => (*simple as u8).to_string(),
        Node::Import { is_lazy, .. } => (if *is_lazy { "lazy" } else { "" }).into(),
        Node::ImportFrom {
            module,
            level,
            is_lazy,
            ..
        } => format!(
            "{} {level}{}",
            opt(module),
            if *is_lazy { " lazy" } else { "" }
        ),
        Node::Global { names } | Node::Nonlocal { names } => names.join(","),
        Node::Name { id, ctx: c } => format!("{id} {}", ctx(*c)),
        Node::Attribute { attr, ctx: c, .. } => format!("{attr} {}", ctx(*c)),
        Node::Subscript { ctx: c, .. }
        | Node::Starred { ctx: c, .. }
        | Node::List { ctx: c, .. }
        | Node::Tuple { ctx: c, .. } => ctx(*c).into(),
        Node::FormattedValue { conversion, .. } => (*conversion as i32).to_string(),
        Node::Interpolation {
            text, conversion, ..
        } => format!("{} {}", hex(text.as_bytes()), *conversion as i32),
        Node::Constant { value } | Node::MatchSingleton { value } => constant(value),
        Node::Comprehension { is_async, .. } => (*is_async as u8).to_string(),
        Node::ExceptHandler { name, .. }
        | Node::MatchStar { name }
        | Node::MatchAs { name, .. } => opt(name).into(),
        Node::MatchMapping { rest, .. } => opt(rest).into(),
        Node::Arg { arg, .. } => arg.to_string(),
        Node::Keyword { arg, .. } => opt(arg).into(),
        Node::Alias { name, asname } => format!("{name} {}", opt(asname)),
        Node::MatchClass { kwd_attrs, .. } => kwd_attrs.join(","),
        Node::TypeVar { name, .. }
        | Node::ParamSpec { name, .. }
        | Node::TypeVarTuple { name, .. } => name.to_string(),
        Node::Dict { keys, .. } => keys
            .iter()
            .map(|key| if key.is_some() { "1" } else { "0" })
            .collect::<Vec<_>>()
            .join(","),
        Node::Arguments { kw_defaults, .. } => kw_defaults
            .iter()
            .map(|default| if default.is_some() { "1" } else { "0" })
            .collect::<Vec<_>>()
            .join(","),
        _ => String::new(),
    }
}

fn dump(tree: &Tree, id: NodeId, out: &mut String) {
    let node = tree.node(id);
    let position = match tree.position(id) {
        Some(p) => format!("{},{},{},{}", p.line, p.col, p.end_line, p.end_col),
        None => "-".into(),
    };
    let _ = writeln!(
        out,
        "{}|{},{}|{}|{}",
        node.kind(),
        u8::from(node.is_stmt()),
        u8::from(node.is_expr()),
        position,
        attrs(node)
    );
    for child in tree.children(id) {
        dump(tree, child, out);
    }
}

fn main() -> io::Result<()> {
    let stdin = io::stdin();
    let mut out = io::BufWriter::new(io::stdout().lock());
    for line in stdin.lock().lines() {
        let line = line?;
        let Some((minor, path)) = line.split_once('\t') else {
            continue;
        };
        let target = minor
            .parse::<u8>()
            .ok()
            .and_then(TargetMinor::from_minor)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, line.clone()))?;
        writeln!(out, "#\t{path}")?;
        let Ok(source) = std::fs::read_to_string(path) else {
            writeln!(out, "REFUSED")?;
            continue;
        };
        match parse_module(&source, target) {
            Err(_) => writeln!(out, "REFUSED")?,
            Ok(parsed) => {
                let tree = lower::lower_module(parsed.parsed.syntax(), &source, parsed.target);
                let mut text = String::new();
                dump(&tree, Tree::ROOT, &mut text);
                out.write_all(text.as_bytes())?;
            }
        }
    }
    out.flush()
}
