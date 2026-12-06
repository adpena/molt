//! Parse-time refusals CPython makes that the Ruff parser accepts.
//!
//! Each check names the CPython rule and the target minors it applies to.
//! The CPython parse-acceptance differential found every one of them; a new
//! mismatch adds a check here, never a skip in the differential.

use molt_obj_model::unicode::UnicodeData;
use molt_obj_model::unicode_escape::EscapeError;
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt, walk_type_param};
use ruff_python_ast::{
    Expr, FStringPartRef, InterpolatedStringElement, InterpolatedStringElements, ModModule, Stmt,
    StmtImportFrom, StmtTry, TypeParam,
};
use ruff_text_size::{Ranged, TextRange, TextSize};

use crate::literal;
use crate::source::TargetMinor;

/// The `__future__` features CPython's parser knows (Lib/__future__.py
/// `all_feature_names`, unchanged from 3.7 through 3.15).
const FUTURE_FEATURES: [&str; 10] = [
    "nested_scopes",
    "generators",
    "division",
    "absolute_import",
    "with_statement",
    "print_function",
    "unicode_literals",
    "barry_as_FLUFL",
    "generator_stop",
    "annotations",
];

/// One parse-time refusal: where, and the CPython rule that refuses it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdmissionRefusal {
    pub range: TextRange,
    pub rule: AdmissionRule,
}

/// A CPython parse-time rule that the Ruff parser does not enforce.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AdmissionRule {
    /// `try` with `else` requires an `except` clause (every minor).
    TryElseWithoutExcept,
    /// Type parameter defaults arrive in 3.13 (PEP 696) for every kind.
    TypeParamDefaultBefore313,
    /// From 3.14 the parser refuses an unknown `__future__` feature.
    UnknownFutureFeature,
    /// 3.15 refuses `lazy from __future__ import ...` (PEP 810).
    LazyFutureImport,
    /// `\N{name}` names a character the target's Unicode database lacks, or
    /// one 3.12's lookup cannot spell (Tangut ideographs; a non-uppercase
    /// Hangul syllable or CJK unified ideograph name).
    UnknownCharacterName,
    /// 3.12 decodes escapes in a raw f-string's format specifier.
    InvalidFormatSpecifierEscape(&'static str),
}

/// The first parse-time refusal CPython of `target` makes for `module`.
pub fn first_refusal(
    module: &ModModule,
    source: &str,
    target: TargetMinor,
) -> Option<AdmissionRefusal> {
    let mut checks = Checks {
        target,
        source,
        unicode: UnicodeData::for_version((3, i64::from(target.minor())))
            .expect("every supported target minor has an admitted Unicode database"),
        refusal: None,
    };
    for stmt in &module.body {
        checks.visit_stmt(stmt);
        if checks.refusal.is_some() {
            break;
        }
    }
    checks.refusal
}

struct Checks<'s> {
    target: TargetMinor,
    source: &'s str,
    unicode: &'static UnicodeData,
    refusal: Option<AdmissionRefusal>,
}

impl Checks<'_> {
    /// Check every `\N{...}` escape in a non-raw literal's source text.
    fn check_escapes(&mut self, range: TextRange) {
        let text = &self.source[range];
        let mut chars = text.char_indices();
        while let Some((_, ch)) = chars.next() {
            if ch != '\\' {
                continue;
            }
            let Some((at, escaped)) = chars.next() else {
                return;
            };
            if escaped != 'N' || !text[at + 1..].starts_with('{') {
                continue;
            }
            let Some(close) = text[at + 2..].find('}') else {
                return;
            };
            let name = &text[at + 2..at + 2 + close];
            if !self.names_character(name) {
                let start = range.start() + TextSize::try_from(at).unwrap_or_default();
                self.refuse(
                    TextRange::at(start, TextSize::try_from(close + 3).unwrap_or_default()),
                    AdmissionRule::UnknownCharacterName,
                );
                return;
            }
        }
    }

    fn names_character(&self, name: &str) -> bool {
        let Some(character) = unicode_names2::character(name) else {
            // The parser already refused names it cannot resolve.
            return true;
        };
        if self.unicode.category(u32::from(character)) == "Cn" {
            return false;
        }
        if self.target == TargetMinor::Py312 {
            let upper = name.to_ascii_uppercase();
            if upper.starts_with("TANGUT IDEOGRAPH-") {
                return false;
            }
            if (upper.starts_with("HANGUL SYLLABLE ")
                || upper.starts_with("CJK UNIFIED IDEOGRAPH-"))
                && upper != name
            {
                return false;
            }
        }
        true
    }

    fn check_interpolated(
        &mut self,
        elements: &InterpolatedStringElements,
        escapes: literal::Escapes,
    ) {
        for element in elements {
            match element {
                InterpolatedStringElement::Literal(part) => {
                    if escapes == literal::Escapes::FormatSpec312
                        && let Err(error) = literal::interpolated(self.source, part, escapes)
                    {
                        let message = match error {
                            EscapeError::TrailingBackslash => "\\ at end of string",
                            EscapeError::Invalid { message, .. } => message,
                        };
                        self.refuse(
                            part.range(),
                            AdmissionRule::InvalidFormatSpecifierEscape(message),
                        );
                        return;
                    }
                    if escapes != literal::Escapes::Raw {
                        self.check_escapes(part.range());
                    }
                }
                InterpolatedStringElement::Interpolation(interpolation) => {
                    if let Some(spec) = &interpolation.format_spec {
                        self.check_interpolated(&spec.elements, escapes.format_spec(self.target));
                    }
                }
            }
        }
    }

    fn refuse(&mut self, range: TextRange, rule: AdmissionRule) {
        if self.refusal.is_none() {
            self.refusal = Some(AdmissionRefusal { range, rule });
        }
    }

    fn check_try(&mut self, stmt: &StmtTry) {
        if stmt.handlers.is_empty() && !stmt.orelse.is_empty() {
            self.refuse(stmt.range(), AdmissionRule::TryElseWithoutExcept);
        }
    }

    fn check_import_from(&mut self, stmt: &StmtImportFrom) {
        let is_future = stmt.level == 0
            && stmt
                .module
                .as_ref()
                .is_some_and(|module| module.as_str() == "__future__");
        if !is_future {
            return;
        }
        if stmt.is_lazy && self.target >= TargetMinor::Py315 {
            self.refuse(stmt.range(), AdmissionRule::LazyFutureImport);
        }
        if self.target >= TargetMinor::Py314 {
            for alias in &stmt.names {
                if !FUTURE_FEATURES.contains(&alias.name.as_str()) {
                    self.refuse(alias.range(), AdmissionRule::UnknownFutureFeature);
                }
            }
        }
    }
}

impl<'a> Visitor<'a> for Checks<'_> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        if self.refusal.is_some() {
            return;
        }
        match stmt {
            Stmt::Try(node) => self.check_try(node),
            Stmt::ImportFrom(node) => self.check_import_from(node),
            _ => {}
        }
        walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        if self.refusal.is_some() {
            return;
        }
        match expr {
            Expr::StringLiteral(node) => {
                for literal in &node.value {
                    if !literal.flags.prefix().is_raw() {
                        self.check_escapes(literal.range());
                    }
                }
            }
            Expr::FString(node) => {
                for part in node.value.iter() {
                    match part {
                        FStringPartRef::Literal(literal) => {
                            if !literal.flags.prefix().is_raw() {
                                self.check_escapes(literal.range());
                            }
                        }
                        FStringPartRef::FString(fstring) => {
                            self.check_interpolated(
                                &fstring.elements,
                                literal::Escapes::from_flags(fstring.flags),
                            );
                        }
                    }
                }
            }
            Expr::TString(node) => {
                for tstring in node.value.iter() {
                    self.check_interpolated(
                        &tstring.elements,
                        literal::Escapes::from_flags(tstring.flags),
                    );
                }
            }
            _ => {}
        }
        walk_expr(self, expr);
    }

    fn visit_type_param(&mut self, type_param: &'a TypeParam) {
        if self.target < TargetMinor::Py313 {
            let default = match type_param {
                TypeParam::TypeVar(node) => node.default.is_some(),
                TypeParam::ParamSpec(node) => node.default.is_some(),
                TypeParam::TypeVarTuple(node) => node.default.is_some(),
            };
            if default {
                self.refuse(type_param.range(), AdmissionRule::TypeParamDefaultBefore313);
            }
        }
        walk_type_param(self, type_param);
    }
}

#[cfg(test)]
mod tests {
    use crate::source::{ParseRefusal, TargetMinor, parse_module};

    use super::AdmissionRule;

    /// The rule each minor applies, as CPython of that minor's `ast.parse`
    /// decides (verified against 3.12.16, 3.13.18, 3.14.10 and 3.15.2).
    fn rule(source: &str, target: TargetMinor) -> Option<AdmissionRule> {
        match parse_module(source, target) {
            Ok(_) => None,
            Err(ParseRefusal::Rule(refusal)) => Some(refusal.rule),
            Err(other) => panic!("expected an admission verdict, got {other:?}"),
        }
    }

    #[test]
    fn try_else_requires_an_except_clause() {
        let source = "try:\n    pass\nelse:\n    pass\nfinally:\n    pass\n";
        for target in TargetMinor::ALL {
            assert_eq!(
                rule(source, target),
                Some(AdmissionRule::TryElseWithoutExcept)
            );
        }
        let valid = "try:\n    pass\nexcept E:\n    pass\nelse:\n    pass\n";
        assert_eq!(rule(valid, TargetMinor::Py312), None);
    }

    #[test]
    fn every_type_parameter_default_needs_313() {
        for source in [
            "type X[**P = int] = int\n",
            "type X[*Ts = int] = int\n",
            "type X[T = int] = int\n",
        ] {
            assert!(
                parse_module(source, TargetMinor::Py312).is_err(),
                "{source}"
            );
            assert_eq!(rule(source, TargetMinor::Py313), None, "{source}");
        }
    }

    #[test]
    fn unknown_future_features_refuse_from_314() {
        let source = "from __future__ import nope\n";
        assert_eq!(rule(source, TargetMinor::Py313), None);
        assert_eq!(
            rule(source, TargetMinor::Py314),
            Some(AdmissionRule::UnknownFutureFeature)
        );
        assert_eq!(
            rule("from __future__ import annotations\n", TargetMinor::Py315),
            None
        );
    }

    #[test]
    fn lazy_future_import_refuses_on_315() {
        assert_eq!(
            rule(
                "lazy from __future__ import annotations\n",
                TargetMinor::Py315
            ),
            Some(AdmissionRule::LazyFutureImport)
        );
        assert_eq!(rule("lazy from os import *\n", TargetMinor::Py315), None);
    }

    #[test]
    fn character_names_follow_each_minor_unicode_database() {
        // TROMBONE is Unicode 17.0, which 3.15 ships.
        let trombone = "x = \"\\N{TROMBONE}\"\n";
        for target in [TargetMinor::Py312, TargetMinor::Py313, TargetMinor::Py314] {
            assert_eq!(
                rule(trombone, target),
                Some(AdmissionRule::UnknownCharacterName)
            );
        }
        assert_eq!(rule(trombone, TargetMinor::Py315), None);
        // A raw string spells no escape; a format spec still does.
        assert_eq!(rule("x = r\"\\N{TROMBONE}\"\n", TargetMinor::Py312), None);
        assert_eq!(
            rule("x = f\"{1:\\N{TROMBONE}}\"\n", TargetMinor::Py313),
            Some(AdmissionRule::UnknownCharacterName)
        );
        // 3.12 spells algorithmic Hangul and CJK names only in upper case, and
        // cannot spell Tangut ideographs at all.
        let lower = "x = \"\\N{hangul syllable ga}\"\n";
        assert_eq!(
            rule(lower, TargetMinor::Py312),
            Some(AdmissionRule::UnknownCharacterName)
        );
        assert_eq!(rule(lower, TargetMinor::Py313), None);
        // Tangut ideograph names: 3.12 cannot spell them; 3.13+ can, through
        // the vendored lookup repair (vendor/rust/ruff_unicode_names2).
        let tangut = "x = \"\\N{TANGUT IDEOGRAPH-17000}\"\n";
        assert_eq!(
            rule(tangut, TargetMinor::Py312),
            Some(AdmissionRule::UnknownCharacterName)
        );
        assert_eq!(rule(tangut, TargetMinor::Py313), None);
        // A Unicode 17.0 Tangut supplement ideograph needs 3.15.
        let supplement = "x = \"\\N{TANGUT IDEOGRAPH-18D1E}\"\n";
        assert_eq!(
            rule(supplement, TargetMinor::Py314),
            Some(AdmissionRule::UnknownCharacterName)
        );
        assert_eq!(rule(supplement, TargetMinor::Py315), None);
    }
}
