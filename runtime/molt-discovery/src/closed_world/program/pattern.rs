//! The refusals of a `match` pattern, in the order of CPython's compiler:
//! the first error of its `codegen_pattern`, and the literal that a value
//! pattern folds to.

use num_traits::ToPrimitive;
use ruff_python_ast::{Operator, UnaryOp};

use super::{CodegenRefusal, ProgramSyntax};
use crate::tree::{Node, NodeId};
use crate::value::Scalar;

impl ProgramSyntax {
    /// The first error of CPython's `codegen_pattern` in its visit order.
    /// `stores` holds the names that this alternative has bound so far. No
    /// name is bound twice, and all alternatives of one `|` bind one set.
    /// `allow` is `allow_irrefutable`: only then can the pattern be a bare
    /// capture or wildcard. A subpattern always allows it.
    pub(super) fn codegen_pattern<'t>(
        &'t self,
        id: NodeId,
        allow: bool,
        stores: &mut Vec<&'t str>,
    ) -> Option<CodegenRefusal> {
        let refuse = |at, message: String| {
            Some(CodegenRefusal::Syntax {
                position: self.tree.position(at).expect("pattern position"),
                message: message.into(),
            })
        };
        let store = |stores: &mut Vec<&'t str>, name: &'t str| {
            if stores.contains(&name) {
                return refuse(
                    id,
                    format!("multiple assignments to name '{name}' in pattern"),
                );
            }
            stores.push(name);
            None
        };
        match self.tree.node(id) {
            Node::MatchAs {
                pattern: None,
                name,
            } if !allow => refuse(
                id,
                match name {
                    Some(name) => {
                        format!("name capture '{name}' makes remaining patterns unreachable")
                    }
                    None => "wildcard makes remaining patterns unreachable".to_owned(),
                },
            ),
            Node::MatchAs { pattern, name } => pattern
                .and_then(|inner| self.codegen_pattern(inner, allow, stores))
                .or_else(|| name.as_deref().and_then(|name| store(stores, name))),
            Node::MatchStar { name } => name.as_deref().and_then(|name| store(stores, name)),
            Node::MatchOr { patterns } => {
                let last = patterns.len().saturating_sub(1);
                let mut control: Option<Vec<&str>> = None;
                for (index, &alternative) in patterns.iter().enumerate() {
                    let mut bound = Vec::new();
                    let error =
                        self.codegen_pattern(alternative, allow && index == last, &mut bound);
                    if error.is_some() {
                        return error;
                    }
                    let first = control.get_or_insert_with(|| bound.clone());
                    // Neither list has a name twice, so this compares two sets.
                    if first.len() != bound.len() || !first.iter().all(|name| bound.contains(name))
                    {
                        return refuse(id, "alternative patterns bind different names".to_owned());
                    }
                }
                control
                    .unwrap_or_default()
                    .into_iter()
                    .find_map(|name| store(stores, name))
            }
            Node::MatchSequence { patterns } => {
                let starred =
                    |&&child: &&NodeId| matches!(self.tree.node(child), Node::MatchStar { .. });
                if patterns.iter().filter(starred).count() > 1 {
                    return refuse(id, "multiple starred names in sequence pattern".to_owned());
                }
                patterns
                    .iter()
                    .find_map(|&child| self.codegen_pattern(child, true, stores))
            }
            Node::MatchMapping {
                keys,
                patterns,
                rest,
            } => {
                // Every key comes before the first subpattern.
                let mut seen: Vec<Scalar> = Vec::new();
                for key in keys.iter().filter_map(|&key| self.pattern_literal(key)) {
                    if seen.iter().any(|other| other.py_eq(&key)) {
                        let key = key.repr(self.target.unicode());
                        return refuse(id, format!("mapping pattern checks duplicate key ({key})"));
                    }
                    seen.push(key);
                }
                patterns
                    .iter()
                    .find_map(|&child| self.codegen_pattern(child, true, stores))
                    .or_else(|| rest.as_deref().and_then(|name| store(stores, name)))
            }
            Node::MatchClass {
                patterns,
                kwd_attrs,
                kwd_patterns,
                ..
            } => {
                for (index, name) in kwd_attrs.iter().enumerate() {
                    let repeated = kwd_attrs
                        .iter()
                        .skip(index + 1)
                        .position(|other| other == name);
                    if let Some(offset) = repeated {
                        return refuse(
                            kwd_patterns[index + 1 + offset],
                            format!("attribute name repeated in class pattern: {name}"),
                        );
                    }
                }
                patterns
                    .iter()
                    .chain(kwd_patterns)
                    .find_map(|&child| self.codegen_pattern(child, true, stores))
            }
            _ => None,
        }
    }

    /// A literal of a pattern after CPython's `fold_pattern_match_value`: a
    /// constant, a negative number, or a real number with an imaginary one.
    fn pattern_literal(&self, id: NodeId) -> Option<Scalar> {
        match self.tree.node(id) {
            Node::Constant { value } => value.scalar(),
            Node::UnaryOp {
                op: UnaryOp::USub,
                operand,
            } => Some(match self.pattern_literal(*operand)? {
                Scalar::Int(value) => Scalar::Int(value.neg()),
                Scalar::Float(value) => Scalar::Float(-value),
                Scalar::Complex(real, imag) => Scalar::Complex(-real, -imag),
                Scalar::None | Scalar::Bool(_) | Scalar::Str(_) | Scalar::Bytes(_) => return None,
            }),
            Node::BinOp { left, op, right } => {
                let real = match self.pattern_literal(*left)? {
                    Scalar::Int(value) => value.to_big().to_f64()?,
                    Scalar::Float(value) => value,
                    _ => return None,
                };
                let Scalar::Complex(zero, imag) = self.pattern_literal(*right)? else {
                    return None;
                };
                match op {
                    Operator::Add => Some(Scalar::Complex(real + zero, imag)),
                    // Since 3.14 a real operand has no imaginary part.
                    Operator::Sub if self.target.minor() >= 14 => {
                        Some(Scalar::Complex(real - zero, -imag))
                    }
                    Operator::Sub => Some(Scalar::Complex(real - zero, 0.0 - imag)),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}
