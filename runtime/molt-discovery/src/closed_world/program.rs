//! Souce candidate closure for a catalog of admitted program modules.
//!
//! Each reached module contributes one initializer scan under its supplied
//! premise. The scan retains the requests and binding facts that later rules
//! need to settle import resolution and callable activation.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::{Arc, OnceLock, Weak};

use crate::closed_world::evaluated_text::TextMode;
use molt_codegen_abi::RuntimeRoot;
use num_traits::ToPrimitive;
use ruff_python_ast::{Operator, UnaryOp};

use crate::closed_world::premise::{PolicyReadLog, PolicyReads};
use crate::closed_world::program_texts::{TextSite, text_sites};
use crate::closed_world::scan::{
    Declaration, FunctionKind, ImportInventory, LoweringImportInventory, ModuleContext, ScanUnit,
    SourceAllExports, UnitBody, UnitScan, lowering_import_inventory, scan_unit,
};
use crate::closed_world::scope::{CodeNameLayout, ScopeId, ScopeKind, ScopeTree, Storage};
use crate::closed_world::table::{ModuleTable, module_table_with_scopes, source_scopes};
use crate::closed_world::transfer::{ModuleEvaluation, UnitEntry, UnitPolicy, UnitPolicyInputs};
use crate::module_names::ModuleFunction;
use crate::tree::{Constant, Node, NodeId, Position, SourceKey, Tree};
use crate::value::Scalar;
use crate::{ParseRefusal, PythonString, TargetMinor, canonical, lower, parse_module, symtable};

mod constants;
pub use constants::{TupleConstant, TupleConstants, TupleId};
mod binding_uses;
pub use binding_uses::BindingFact;
mod call_sites;
mod intrinsic;
pub use intrinsic::IntrinsicEvidence;
mod demand;
mod identity;
pub use identity::{OwnedSourceIdentity, SourceIdentity, TextId};
mod demand_flow;
mod schedule;
mod settled;
pub use demand::{
    DemandDiscovery, DemandError, DemandOwner, MappingOwner, MappingWrite, OpenDemand,
    ReceiverFacts,
};
use demand::{DemandTransfers, OpenSolve};
pub use schedule::{LoweringPlan, LoweringSchedule, LoweringStage};
pub use settled::{
    CatalogAction, PendingProvider, ProviderSequence, SettledProgram, SettledSource,
};

mod owners;
pub use owners::{DemandWork, OwnerEvaluationCache, OwnerQuery, OwnerQueryError, SolveEvent};

mod publication;

/// The typed slot of an admitted module in its owning catalog.
/// A resident operation keeps this slot across source generations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModuleId(pub usize);

/// A single target's admitted source revision. Node and name IDs used by the
/// program query are valid only in this tree and its own tables.
pub struct ProgramSource {
    symbols: Arc<symtable::SymbolTable>,
    target: TargetMinor,
    tree: Tree,
    warnings: Box<[SourceWarning]>,
    code_metadata: symtable::CodeMetadata,
    scopes: OnceLock<Arc<ScopeTree>>,
    table: OnceLock<ModuleTable>,
    text_sites: OnceLock<Vec<TextSite>>,
    binding_uses: OnceLock<HashMap<BindingFact, Vec<BindingFact>>>,
    owners: OnceLock<owners::OwnerIndex>,
    call_sites: OnceLock<call_sites::CallSites>,
    tuples: OnceLock<TupleConstants>,
}

/// One class statement's source and the lexical activation that executes it.
pub struct ClassStatementPlan<'a> {
    pub source: SourceKey,
    pub owner: NodeId,
    pub scope: ScopeId,
    pub enclosing: ScopeId,
    pub binding: &'a str,
    pub name: &'a str,
    pub qualname: Cow<'a, str>,
    pub binding_storage: Storage,
    pub bases: &'a [NodeId],
    pub keywords: &'a [NodeId],
    pub decorators: &'a [NodeId],
    pub parameters: &'a [NodeId],
    pub statements: &'a [NodeId],
    pub first_line: u32,
    pub code: CodeNameLayout<'a>,
    pub static_attributes: &'a [Box<str>],
}

/// One function definition's publication inputs. The executable body may
/// come from a different lowering tier but must belong to this exact owner.
pub struct CallableDefinitionPlan<'a> {
    pub owner: NodeId,
    pub definition: &'a Declaration,
    pub scope: ScopeId,
    pub enclosing: ScopeId,
    /// Only a named definition stores its value in the enclosing scope.
    pub binding: Option<(&'a str, Storage)>,
    pub name: &'a str,
    pub qualname: Cow<'a, str>,
    /// A generator expression instead takes its outer iterator implicitly.
    pub arguments: Option<NodeId>,
    pub decorators: &'a [NodeId],
    pub parameters: &'a [NodeId],
    pub statements: &'a [NodeId],
    pub returns: Option<NodeId>,
    pub position: crate::Position,
    pub first_line: u32,
    pub code: CodeNameLayout<'a>,
}

/// Source admission distinguishes the parser and symbol table failures
/// returned by the public syntax facts operation.
#[derive(Debug)]
pub enum ProgramSourceRefusal {
    Parse(ParseRefusal),
    SymbolTable(symtable::SymtableError),
    Codegen(CodegenRefusal),
    UnknownSupportRoots(Vec<Box<str>>),
}

#[derive(Debug, PartialEq, Eq)]
pub enum CodegenRefusal {
    DocstringEncoding(DocstringEncodingError),
    Syntax {
        position: Position,
        message: Box<str>,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub struct DocstringEncodingError {
    pub position: Position,
    pub encoding: &'static str,
    pub object: Vec<u32>,
    pub start: u64,
    pub end: u64,
    pub reason: &'static str,
}

impl DocstringEncodingError {
    fn new(position: Position, text: &PythonString) -> Self {
        // CPython expands tabs before it asks the strict encoder for UTF-8.
        let mut object = Vec::new();
        let mut column = 0;
        for point in text.code_points() {
            match char::from_u32(point) {
                Some('\t') => {
                    let spaces = 8 - column % 8;
                    object.extend(std::iter::repeat_n(u32::from(b' '), spaces));
                    column += spaces;
                }
                character => {
                    object.push(point);
                    column = match character {
                        Some('\n' | '\r') => 0,
                        _ => column + 1,
                    };
                }
            }
        }
        let surrogate = |point: &u32| (0xd800..=0xdfff).contains(point);
        let start = object
            .iter()
            .position(surrogate)
            .expect("surrogate docstring");
        let end = start + object[start..].iter().take_while(|p| surrogate(p)).count();
        Self {
            position,
            encoding: "utf-8",
            object,
            start: start as u64,
            end: end as u64,
            reason: "surrogates not allowed",
        }
    }
}

/// A place in a source that some release of CPython warns about when it
/// compiles the source. The reader knows the releases and the text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceWarning {
    pub position: Position,
    pub kind: SourceWarningKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceWarningKind {
    /// The statement leaves a `finally` suite.
    FinallyExit(ExitStatement),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitStatement {
    Return,
    Break,
    Continue,
}

/// The context of `Python/ast_preprocess.c`. A new suite replaces all three.
#[derive(Clone, Copy, Default)]
struct ExitScope {
    in_finally: bool,
    in_function: bool,
    in_loop: bool,
}

/// Each statement that leaves a `finally` suite, in source order. Code that
/// cannot run counts too, and a class body keeps the context around it.
fn finally_exits(tree: &Tree, id: NodeId, scope: ExitScope, found: &mut Vec<SourceWarning>) {
    let mut walk = |body: &[NodeId], scope| {
        for &child in body {
            finally_exits(tree, child, scope, found);
        }
    };
    let (exit, contained) = match tree.node(id) {
        Node::Module { body }
        | Node::ClassDef { body, .. }
        | Node::With { body, .. }
        | Node::MatchCase { body, .. }
        | Node::ExceptHandler { body, .. } => return walk(body, scope),
        Node::Match { cases, .. } => return walk(cases, scope),
        Node::FunctionDef { body, .. } => {
            let in_function = true;
            return walk(
                body,
                ExitScope {
                    in_function,
                    ..ExitScope::default()
                },
            );
        }
        Node::For { body, orelse, .. } | Node::While { body, orelse, .. } => {
            let in_loop = true;
            walk(
                body,
                ExitScope {
                    in_loop,
                    ..ExitScope::default()
                },
            );
            return walk(orelse, scope);
        }
        Node::If { body, orelse, .. } => {
            walk(body, scope);
            return walk(orelse, scope);
        }
        Node::Try {
            body,
            handlers,
            orelse,
            finalbody,
            ..
        } => {
            for suite in [body, handlers, orelse] {
                walk(suite, scope);
            }
            let in_finally = true;
            return walk(
                finalbody,
                ExitScope {
                    in_finally,
                    ..ExitScope::default()
                },
            );
        }
        Node::Return { .. } => (ExitStatement::Return, scope.in_function),
        Node::Break => (ExitStatement::Break, scope.in_loop),
        Node::Continue => (ExitStatement::Continue, scope.in_loop),
        _ => return,
    };
    if scope.in_finally && !contained {
        found.push(SourceWarning {
            position: tree.position(id).expect("statement position"),
            kind: SourceWarningKind::FinallyExit(exit),
        });
    }
}

/// One lowered source, together with its target's symbol table. Declarations
/// read the original spelling before the source moves into canonical form.
pub struct ProgramSyntax {
    target: TargetMinor,
    tree: Tree,
    warnings: Box<[SourceWarning]>,
    symbols: Result<std::sync::Arc<symtable::SymbolTable>, symtable::SymtableError>,
}

/// A source after canonical rewriting, before support selection or lowering.
pub struct CanonicalProgramSyntax(ProgramSyntax);

impl ProgramSyntax {
    /// The shared entry to executable source, before canonical rewriting.
    pub fn admit(text: &str, target: TargetMinor) -> Result<Self, ProgramSourceRefusal> {
        let syntax = Self::parse(text, target).map_err(ProgramSourceRefusal::Parse)?;
        if let Some(error) = syntax.codegen_refusal() {
            return Err(ProgramSourceRefusal::Codegen(error));
        }
        Ok(syntax)
    }

    /// The source of a text. `eval` drops leading spaces and tabs and
    /// takes one expression.
    pub fn admit_text(
        text: &str,
        mode: TextMode,
        target: TargetMinor,
    ) -> Result<Self, ProgramSourceRefusal> {
        let text = match mode {
            TextMode::Exec => text,
            TextMode::Eval => {
                let text = text.trim_start_matches([' ', '\t']);
                crate::check_expression(text, target).map_err(ProgramSourceRefusal::Parse)?;
                text
            }
        };
        Self::admit(text, target)
    }

    pub fn parse(text: &str, target: TargetMinor) -> Result<Self, ParseRefusal> {
        let parsed = parse_module(text, target)?;
        let tree = lower::lower_module(parsed.parsed.syntax(), text, parsed.target);
        let mut warnings = Vec::new();
        finally_exits(&tree, Tree::ROOT, ExitScope::default(), &mut warnings);
        let symbols = symtable::build(&tree, target);
        Ok(Self {
            target,
            tree,
            warnings: warnings.into(),
            symbols,
        })
    }

    /// The first code-generation error CPython's compiler raises, in its
    /// statement order. Every source takes the walk: a body that the Rust
    /// front half lowers reaches no other compiler that raises these errors.
    pub fn codegen_refusal(&self) -> Option<CodegenRefusal> {
        if self.symbols.is_err() {
            return None;
        }
        self.codegen_statement(Tree::ROOT, CodegenScope::default())
    }

    fn non_scalar_docstring(&self, body: &[NodeId]) -> Option<(NodeId, &PythonString)> {
        let &first = body.first()?;
        let Constant::Str(doc) = self.tree.statement_docstring(first)? else {
            return None;
        };
        doc.as_utf8().is_none().then_some((first, doc))
    }

    fn codegen_statement(&self, id: NodeId, scope: CodegenScope) -> Option<CodegenRefusal> {
        let walk = |body: &[NodeId], scope| {
            body.iter()
                .find_map(|&child| self.codegen_statement(child, scope))
        };
        let position = |id| self.tree.position(id).expect("codegen statement position");
        let syntax = |message: &str| {
            Some(CodegenRefusal::Syntax {
                position: position(id),
                message: message.into(),
            })
        };
        let node = self.tree.node(id);
        match node {
            Node::Module { body }
            | Node::ClassDef { body, .. }
            | Node::FunctionDef { body, .. } => {
                if let Some((statement, doc)) = self
                    .target
                    .docstrings_require_utf8()
                    .then(|| self.non_scalar_docstring(body))
                    .flatten()
                {
                    return Some(CodegenRefusal::DocstringEncoding(
                        DocstringEncodingError::new(position(statement), doc),
                    ));
                }
                walk(
                    body,
                    CodegenScope {
                        inside_function: matches!(node, Node::FunctionDef { .. }),
                        ..CodegenScope::default()
                    },
                )
            }
            Node::For { body, orelse, .. } | Node::While { body, orelse, .. } => walk(
                body,
                CodegenScope {
                    loop_exit: LoopExit::Available,
                    ..scope
                },
            )
            .or_else(|| walk(orelse, scope)),
            Node::Try {
                is_star,
                body,
                handlers,
                orelse,
                finalbody,
            } => {
                let handler_scope = if *is_star {
                    CodegenScope {
                        loop_exit: LoopExit::ExceptStar,
                        inside_except_star: true,
                        ..scope
                    }
                } else {
                    scope
                };
                let handlers = || walk(handlers, handler_scope);
                walk(body, scope)
                    .or_else(|| {
                        if *is_star {
                            handlers().or_else(|| walk(orelse, scope))
                        } else {
                            walk(orelse, scope).or_else(handlers)
                        }
                    })
                    .or_else(|| walk(finalbody, scope))
            }
            Node::Return { .. } if !scope.inside_function => syntax("'return' outside function"),
            Node::Return { .. } if scope.inside_except_star => syntax(EXCEPT_STAR_EXIT),
            Node::Break | Node::Continue if scope.loop_exit == LoopExit::ExceptStar => {
                syntax(EXCEPT_STAR_EXIT)
            }
            Node::Break if scope.loop_exit == LoopExit::Unavailable => {
                syntax("'break' outside loop")
            }
            Node::Continue if scope.loop_exit == LoopExit::Unavailable => {
                syntax("'continue' not properly in loop")
            }
            Node::If { body, orelse, .. } => walk(body, scope).or_else(|| walk(orelse, scope)),
            Node::With { body, .. }
            | Node::MatchCase { body, .. }
            | Node::ExceptHandler { body, .. } => walk(body, scope),
            Node::Match { cases, .. } => {
                // compiler_match: a case may be irrefutable only when it is
                // the last one or carries a guard.
                let last = cases.len().saturating_sub(1);
                cases.iter().enumerate().find_map(|(index, &case)| {
                    let Node::MatchCase { pattern, guard, .. } = self.tree.node(case) else {
                        unreachable!("match cases are match_case nodes")
                    };
                    // CPython compiles each pattern before its body.
                    let irrefutable = guard.is_some() || index == last;
                    self.codegen_pattern(*pattern, irrefutable, &mut Vec::new())
                        .or_else(|| self.codegen_statement(case, scope))
                })
            }
            _ => None,
        }
    }

    /// The first error of CPython's `codegen_pattern` in its visit order.
    /// `stores` holds the names that this alternative has bound so far. No
    /// name is bound twice, and all alternatives of one `|` bind one set.
    /// `allow` is `allow_irrefutable`: only then can the pattern be a bare
    /// capture or wildcard. A subpattern always allows it.
    fn codegen_pattern<'t>(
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

    pub fn declarations(&self) -> Result<crate::ModuleNames, &symtable::SymtableError> {
        self.symbols
            .as_ref()
            .map(|symbols| crate::module_names::from_symbols(&self.tree, symbols))
    }

    /// The same lexical result used by declarations and the canonical source.
    pub fn symbol_table(&self) -> Result<&symtable::SymbolTable, &symtable::SymtableError> {
        self.symbols.as_deref()
    }

    pub fn into_canonical(mut self) -> CanonicalProgramSyntax {
        canonical::canonicalize(&mut self.tree);
        CanonicalProgramSyntax(self)
    }
}

const EXCEPT_STAR_EXIT: &str = "'break', 'continue' and 'return' cannot appear in an except* block";

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum LoopExit {
    #[default]
    Unavailable,
    Available,
    ExceptStar,
}

#[derive(Clone, Copy, Default)]
struct CodegenScope {
    inside_function: bool,
    inside_except_star: bool,
    loop_exit: LoopExit,
}

impl CanonicalProgramSyntax {
    pub fn tree(&self) -> &Tree {
        &self.0.tree
    }

    /// Install the support slice and issue declarations for its retained
    /// definitions from the same symbol table.
    pub fn select_support(
        &mut self,
        roots: &[Box<str>],
    ) -> Result<Option<Vec<ModuleFunction>>, Vec<Box<str>>> {
        self.prune_support(roots)?;
        let ProgramSyntax { tree, symbols, .. } = &self.0;
        let Node::Module { body } = tree.node(Tree::ROOT) else {
            unreachable!("support slice retains the module root")
        };
        let selected = body.iter().copied().collect();
        Ok(symbols
            .as_ref()
            .ok()
            .map(|symbols| crate::module_names::module_functions(tree, symbols, Some(&selected))))
    }

    /// Keep only the required definitions when the consumer needs syntax
    /// without the declaration rows used by graph settlement.
    pub fn prune_support(&mut self, roots: &[Box<str>]) -> Result<(), Vec<Box<str>>> {
        crate::support_slice::prune_support_slice(&mut self.0.tree, roots)?;
        Ok(())
    }

    pub fn into_program(self) -> Result<ProgramSource, Box<(Tree, symtable::SymtableError)>> {
        let ProgramSyntax {
            target,
            tree,
            warnings,
            symbols,
        } = self.0;
        match symbols {
            Ok(symbols) => Ok(ProgramSource {
                target,
                tree,
                warnings,
                code_metadata: symbols.code_metadata(),
                symbols,
                scopes: OnceLock::new(),
                table: OnceLock::new(),
                owners: OnceLock::new(),
                call_sites: OnceLock::new(),
                tuples: OnceLock::new(),
                binding_uses: OnceLock::new(),
                text_sites: OnceLock::new(),
            }),
            Err(error) => Err(Box::new((tree, error))),
        }
    }
}

impl ProgramSource {
    /// All code objects compiled from a source share its constant identities.
    pub fn tuple_constants(&self) -> &TupleConstants {
        self.tuples.get_or_init(|| TupleConstants::of(self.tree()))
    }

    pub fn parse(text: &str, target: TargetMinor) -> Result<Self, ProgramSourceRefusal> {
        ProgramSyntax::admit(text, target)?
            .into_canonical()
            .into_program()
            .map_err(|refusal| ProgramSourceRefusal::SymbolTable(refusal.1))
    }

    /// The calls of `eval` and `exec`, in source order.
    pub fn text_sites(&self) -> &[TextSite] {
        self.text_sites.get_or_init(|| {
            let names = &self.table().names;
            if names.find("eval").is_none() && names.find("exec").is_none() {
                return Vec::new();
            }
            text_sites(&self.tree)
        })
    }

    /// What the source, as it was written, makes the compiler warn about.
    pub fn warnings(&self) -> &[SourceWarning] {
        &self.warnings
    }

    pub fn tree(&self) -> &Tree {
        &self.tree
    }

    fn initializer_policy<'a>(
        &self,
        platform: Option<&'a str>,
        callback: &'a crate::closed_world::premise::CallbackWritable,
    ) -> UnitPolicy<'a> {
        use crate::closed_world::transfer::CodeRebinding;
        use molt_python_identity::Bits;
        UnitPolicy {
            callback,
            canonical_imports: false,
            noncanonical_imports: &[],
            callback_member_writes: Bits([u64::MAX; 3]),
            entry_invalid_members: Bits([u64::MAX; 3]),
            normal_none_intrinsics: Default::default(),
            foreign_writes_builtins: true,
            target_minor: self.target().minor(),
            target_sys_platform: platform,
            entry: UnitEntry::MODULE,
            native_class_preparation: false,
            activation_arguments: &[],
            code_rebinding: CodeRebinding::Possible {
                opaque_activation_sources: None,
            },
        }
    }

    /// Only unconditional facts may remove code from a published initializer.
    /// Treat all names as writable across guest calls. An unresolved test
    /// retains both arms, including when an intrinsic binding was replaced.
    pub fn initializer_branches(&self, platform: &str) -> BTreeMap<NodeId, bool> {
        use crate::closed_world::{cfg::Terminator, premise::CallbackWritable};
        let own = crate::namespace_summary::namespace_summary(self.tree(), None, self.target);
        let callback = CallbackWritable::ALL
            .with_initializer_writes(&self.table().names, &own.initializer_writes);
        let policy = self.initializer_policy(Some(platform), &callback);
        let mut evaluation = ModuleEvaluation::new(self.tree(), self.table(), &policy);
        self.table().graphs[ScopeId::MODULE.index()]
            .cfg()
            .blocks
            .iter()
            .filter_map(|block| {
                let Terminator::Branch { test, .. } = block.terminator else {
                    return None;
                };
                evaluation.truth(test).map(|truth| (test, truth))
            })
            .collect()
    }

    pub fn target(&self) -> TargetMinor {
        self.target
    }

    /// The callee's optional receiver cannot cross a resume edge as a word.
    pub fn method_arguments_suspend(&self, callee: NodeId) -> bool {
        self.code_metadata.suspended_methods.contains(&callee)
    }

    pub fn future_annotations(&self) -> bool {
        self.tree.future_annotations()
    }

    /// The owners of the source's evaluator code objects (annotation and
    /// type-value functions), in node order.
    pub fn type_evaluator_owners(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.type_evaluators().iter().map(|(owner, _)| *owner)
    }

    fn type_evaluators(&self) -> &[(NodeId, symtable::TypeEvaluator)] {
        &self.code_metadata.evaluators
    }

    pub fn type_evaluator(&self, expression: NodeId) -> Option<&symtable::TypeEvaluator> {
        let rows = self.type_evaluators();
        let index = rows
            .binary_search_by_key(&expression.index(), |(owner, _)| owner.index())
            .ok()?;
        Some(&rows[index].1)
    }

    /// Ordered names and implicit class cells of the source code object.
    pub fn code_name_layout(&self, owner: NodeId) -> Option<CodeNameLayout<'_>> {
        let scopes = self.scopes();
        let scope = scopes.scope_of(owner)?;
        let class_cells = if matches!(self.tree.node(owner), crate::Node::ClassDef { .. }) {
            *self.code_metadata.classes.get(&owner)?
        } else {
            symtable::ClassCells::default()
        };
        let freevars = self
            .code_metadata
            .freevars
            .get(&owner)
            .map_or(&[][..], Vec::as_slice);
        let cellvars = self
            .code_metadata
            .cellvars
            .get(&owner)
            .map_or(&[][..], Vec::as_slice);
        scopes.code_name_layout(
            &self.tree,
            scope,
            self.target,
            class_cells,
            freevars,
            cellvars,
        )
    }

    /// Follow settled lexical ownership to spell a source definition's code name.
    pub fn definition_qualname(&self, owner: NodeId) -> Option<Cow<'_, str>> {
        let scopes = self.scopes();
        let mut current = scopes.scope_of(owner)?;
        let mut parts = Vec::new();
        loop {
            let scope = scopes.scope(current);
            let binding = match self.tree.node(scope.node) {
                Node::ClassDef { name, .. } | Node::FunctionDef { name, .. } => {
                    parts.push(self.tree.definition_name(scope.node)?);
                    Some(name)
                }
                Node::Lambda { .. } => {
                    parts.push(symtable::LAMBDA_NAME);
                    None
                }
                _ if scope.kind == ScopeKind::Comprehension => {
                    let index = scopes.symbols().block_for(scope.node, false)?;
                    if scopes.symbols().code_owner(index) != Some(scope.node) {
                        return None;
                    }
                    parts.push(symtable::comprehension_code_name(
                        self.tree.node(scope.node),
                    ));
                    None
                }
                _ => return None,
            };
            let mut parent = self.enclosing_definition_scope(current)?;
            // PEP 709 targets have lexical scopes but no code object or
            // qualname segment. An enclosing generator remains a code owner.
            if let Some(host) = scopes.inline_chain(parent).last() {
                parent = host;
                if scopes.scope(parent).kind == ScopeKind::Annotation {
                    parent = self.enclosing_definition_scope(parent)?;
                }
            }
            let parent_scope = scopes.scope(parent);
            if parent_scope.kind == ScopeKind::Module
                || binding.is_some_and(|name| parent_scope.declarations.globals.contains(name))
            {
                break;
            }
            if parent_scope.kind == ScopeKind::Function {
                parts.push("<locals>");
            }
            current = parent;
        }
        if parts.len() == 1 {
            return Some(Cow::Borrowed(parts[0]));
        }
        parts.reverse();
        Some(Cow::Owned(parts.join(".")))
    }

    fn enclosing_definition_scope(&self, scope: ScopeId) -> Option<ScopeId> {
        let scopes = self.scopes();
        let mut parent = scopes.scope(scope).parent?;
        while scopes.scope(parent).kind == ScopeKind::Annotation {
            parent = scopes.scope(parent).parent?;
        }
        Some(parent)
    }

    fn definition_first_line(&self, position: u32, decorators: &[NodeId]) -> u32 {
        decorators
            .first()
            .and_then(|&decorator| self.tree.position(decorator))
            .map_or(position, |location| location.line)
    }

    /// Settle code layout and definition binding against the same source revision.
    pub fn class_statement(&self, owner: NodeId) -> Option<ClassStatementPlan<'_>> {
        let Node::ClassDef {
            name: binding,
            bases,
            keywords,
            body,
            decorator_list,
            type_params,
        } = self.tree.node(owner)
        else {
            return None;
        };
        let scopes = self.scopes();
        let scope = scopes.scope_of(owner)?;
        let enclosing = self.enclosing_definition_scope(scope)?;
        let source = self.tree.source_key(owner);
        let first_line = self.definition_first_line(source.line, decorator_list);
        Some(ClassStatementPlan {
            source,
            owner,
            scope,
            enclosing,
            binding,
            name: self.tree.definition_name(owner)?,
            qualname: self.definition_qualname(owner)?,
            binding_storage: scopes.resolve(owner),
            bases,
            keywords,
            decorators: decorator_list,
            parameters: type_params,
            statements: body,
            first_line,
            code: self.code_name_layout(owner)?,
            static_attributes: self
                .code_metadata
                .static_attributes
                .get(&owner)
                .map_or(&[], Vec::as_slice),
        })
    }

    /// Read the binding, signature and code layout for this definition occurrence.
    pub fn callable_definition(&self, owner: NodeId) -> Option<CallableDefinitionPlan<'_>> {
        let (binding, name, arguments, decorators, parameters, statements, returns) =
            match self.tree.node(owner) {
                Node::FunctionDef {
                    name,
                    args,
                    body,
                    decorator_list,
                    type_params,
                    returns,
                    ..
                } => (
                    Some(name.as_ref()),
                    self.tree.definition_name(owner)?,
                    Some(*args),
                    decorator_list.as_ref(),
                    type_params.as_ref(),
                    body.as_ref(),
                    *returns,
                ),
                Node::Lambda { args, .. } => (
                    None,
                    symtable::LAMBDA_NAME,
                    Some(*args),
                    &[][..],
                    &[][..],
                    &[][..],
                    None,
                ),
                Node::GeneratorExp { .. } => (
                    None,
                    symtable::GENERATOR_NAME,
                    None,
                    &[][..],
                    &[][..],
                    &[][..],
                    None,
                ),
                _ => return None,
            };
        let scopes = self.scopes();
        let scope = scopes.scope_of(owner)?;
        let enclosing = self.enclosing_definition_scope(scope)?;
        let position = self.tree.position(owner)?;
        let named = self.code_metadata.functions.get(&owner)?;
        Some(CallableDefinitionPlan {
            owner,
            definition: named.get(&self.tree, owner)?,
            scope,
            enclosing,
            binding: binding.map(|name| (name, scopes.resolve(owner))),
            name,
            qualname: self.definition_qualname(owner)?,
            arguments,
            decorators,
            parameters,
            statements,
            returns,
            position,
            first_line: self.definition_first_line(position.line, decorators),
            code: self.code_name_layout(owner)?,
        })
    }

    /// All import sites needed for source classification, including dormant
    /// consumers. This query neither schedules providers nor activates owners.
    pub fn import_inventory(
        &self,
        context: &ModuleContext<'_>,
        policy: &UnitPolicy<'_>,
    ) -> ImportInventory {
        ImportInventory::collect(
            self,
            context,
            policy,
            super::regions::RegionExtent::LoweringInventory,
        )
    }

    /// The initializer alone, for providers whose deferred code is native.
    pub fn initialization_import_inventory(
        &self,
        context: &ModuleContext<'_>,
        policy: &UnitPolicy<'_>,
    ) -> ImportInventory {
        ImportInventory::collect(
            self,
            context,
            policy,
            super::regions::RegionExtent::ExecutedUnit,
        )
    }

    /// The scheduling observations of this source under its admitted policy.
    /// Dormant definitions may supply lowering dependencies without becoming
    /// executable import edges.
    fn lowering_import_inventory(
        &self,
        context: &ModuleContext<'_>,
        policy: &UnitPolicy<'_>,
        reads: &PolicyReadLog,
    ) -> LoweringImportInventory {
        let table = self.table();
        let mut evaluation =
            ModuleEvaluation::for_file_inventory(self.tree(), table, policy, Some(reads));
        lowering_import_inventory(self.tree(), table, &mut evaluation, context)
    }

    /// The source-owned kind and argument binding shape used by discovery.
    pub fn callable_declaration(&self, owner: NodeId) -> Option<&Declaration> {
        if let Some(declaration) = self.code_metadata.functions.get(&owner) {
            return declaration.get(&self.tree, owner);
        }
        self.table().callable_declaration(&self.tree, owner)
    }

    pub fn callable_kind(&self, owner: NodeId) -> Option<FunctionKind> {
        self.code_metadata.functions.get(&owner).map(|row| row.kind)
    }

    pub fn lexical_scopes(&self) -> &ScopeTree {
        self.scopes()
    }

    pub fn module_imports(&self) -> &symtable::ModuleImports {
        &self.code_metadata.module_imports
    }

    /// A support slice owns its pruned tree; a complete source stays resident.
    pub fn into_tree(self) -> Tree {
        self.tree
    }

    /// Reverse def-use edges in stable event order. Build only when a
    /// consumer asks for provenance, never once per callable owner.
    pub fn binding_uses(&self, fact: BindingFact) -> &[BindingFact] {
        self.binding_uses
            .get_or_init(|| binding_uses::uses(self))
            .get(&fact)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    pub fn table(&self) -> &ModuleTable {
        self.table.get_or_init(|| {
            module_table_with_scopes(
                &self.tree,
                Arc::clone(self.scopes()),
                Some(Arc::clone(&self.code_metadata.functions)),
            )
        })
    }

    fn scopes(&self) -> &Arc<ScopeTree> {
        self.scopes
            .get_or_init(|| Arc::new(source_scopes(&self.tree, self.target, self.symbols.clone())))
    }

    fn owner_index(&self) -> &owners::OwnerIndex {
        self.owners
            .get_or_init(|| owners::OwnerIndex::new(&self.tree, self.scopes()))
    }
}

/// The inputs of one admitted module. Its policy is for the initializer.
pub struct ProgramModule<'source, 'policy> {
    pub identity: SourceIdentity<&'source str>,
    pub source: &'source Arc<ProgramSource>,
    pub context: ModuleContext<'source>,
    pub policy: &'policy UnitPolicy<'policy>,
    pub opaque_activation_sources: Option<&'policy [SourceKey]>,
}

/// Why the solve rejected its input catalog or roots before scanning.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgramInputError {
    EmptyModuleName(ModuleId),
    DuplicateModuleName {
        first: ModuleId,
        second: ModuleId,
    },
    ContextualModulePolicy(ModuleId),
    /// A text starts in the globals of its caller, a module in its own.
    EntryMismatch(ModuleId),
    TargetMismatch {
        module: ModuleId,
        source: TargetMinor,
        policy_minor: u8,
    },
    MixedTargets(ModuleId),
    InvalidModuleSlot(ModuleId),
    UnknownRoot(ModuleId),
}

/// Source admission of a projected import candidate. An unlisted candidate
/// still needs source resolution, including when it names a possible member.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SourceAdmission {
    Admitted(ModuleId),
    Leaf(ModuleId, ProgramLeafKind),
    RequiresResolver,
    ObservedAbsent,
    RuntimeOnly,
    PolicyExcluded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProgramLeafKind {
    NativeArtifact,
    Namespace,
    RefusedSource,
}

impl SourceAdmission {
    fn source(self) -> Option<ModuleId> {
        match self {
            Self::Admitted(id) => Some(id),
            _ => None,
        }
    }

    fn dependency(self) -> Option<ModuleId> {
        match self {
            Self::Leaf(id, _) => Some(id),
            _ => self.source(),
        }
    }
}

/// One unit's scan and the catalog outcome of each import candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnitDiscovery<S = UnitScan> {
    scan: Arc<S>,
    admissions: Vec<SourceAdmission>,
    star_children: Vec<(String, SourceAdmission)>,
}

impl UnitDiscovery {
    pub fn scan(&self) -> &UnitScan {
        &self.scan
    }

    #[cfg(test)]
    pub(super) fn admission_count(&self) -> usize {
        self.admissions.len()
    }
}

impl<S: std::ops::Deref<Target = UnitBody>> UnitDiscovery<S> {
    /// The candidates in scan order. An admitted candidate schedules a
    /// source scan. The original sites retain runtime import obligations.
    pub fn candidates(&self) -> impl Iterator<Item = (&str, SourceAdmission)> + '_ {
        self.scan
            .imports
            .iter()
            .map(String::as_str)
            .zip(self.admissions.iter().copied())
            .chain(
                self.star_children
                    .iter()
                    .map(|(name, admission)| (name.as_str(), *admission)),
            )
    }
}

/// A captured activation and the exact local definition it invokes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextualCallDiscovery {
    pub definition: NodeId,
    pub unit: UnitDiscovery,
}

/// Only import observations escape a demanded unit. Receiver writes
/// enter the current solve when the unit is observed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReachedOwner {
    protocol: bool,
    candidates: Box<[(Box<str>, SourceAdmission)]>,
}

impl<S: std::ops::Deref<Target = UnitBody>> UnitDiscovery<S> {
    fn settle(self) -> ReachedOwner {
        ReachedOwner {
            protocol: self.scan.uses_runtime_import_protocol,
            candidates: self
                .candidates()
                .map(|(name, answer)| (name.into(), answer))
                .collect(),
        }
    }
}

/// A reached module's initializer and the function bodies it can activate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleDiscovery {
    pub initializer: UnitDiscovery,
    /// The defining nodes belong to this module's canonical tree.
    pub owners: BTreeMap<NodeId, UnitDiscovery>,
    /// Captured activations keyed by call node in this module's tree.
    pub contextual_calls: BTreeMap<NodeId, ContextualCallDiscovery>,
    /// Bodies reached by a program demand outside their initializer.
    pub demanded: BTreeMap<DemandOwner, ReachedOwner>,
    /// An indirect importer can require runtime machinery even if no
    /// module name was statically bound at the call.
    indirect: Option<IndirectImports>,
    /// The modules the runtime imports when this body completes
    /// (`RuntimeRoot::completion`).
    completion: Vec<(&'static str, SourceAdmission)>,
}

/// Pending star owners must survive the first, unresolved catalog read.
/// A later provider answer can add children without another call event.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct IndirectImports {
    modules: BTreeMap<String, SourceAdmission>,
    stars: BTreeSet<String>,
}

impl ModuleDiscovery {
    fn local_units(&self) -> impl Iterator<Item = &UnitDiscovery> {
        std::iter::once(&self.initializer)
            .chain(self.owners.values())
            .chain(self.contextual_calls.values().map(|call| &call.unit))
    }

    pub fn uses_runtime_import_protocol(&self) -> bool {
        self.indirect.is_some()
            || self
                .local_units()
                .any(|unit| unit.scan.uses_runtime_import_protocol)
            || self.demanded.values().any(|unit| unit.protocol)
    }

    pub fn candidates(&self) -> impl Iterator<Item = (&str, SourceAdmission)> + '_ {
        self.local_units()
            .flat_map(UnitDiscovery::candidates)
            .chain(self.demanded.values().flat_map(|unit| {
                unit.candidates
                    .iter()
                    .map(|(name, answer)| (name.as_ref(), *answer))
            }))
            .chain(
                self.indirect
                    .iter()
                    .flat_map(|indirect| &indirect.modules)
                    .map(|(name, admission)| (name.as_str(), *admission)),
            )
            .chain(self.completion.iter().copied())
    }

    /// The admitted providers the reached units import, including those a
    /// contextual call's proven arguments select.
    pub fn providers(&self) -> BTreeSet<ModuleId> {
        self.candidates()
            .filter_map(|(_, admission)| admission.dependency())
            .collect()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActivationScan {
    Owner(NodeId),
    Contextual { site: NodeId, definition: NodeId },
}

#[derive(Clone, PartialEq, Eq)]
struct LocalScans {
    initializer: Arc<UnitScan>,
    publication: Arc<publication::InitializerPublication>,
    activations: Vec<(ActivationScan, Arc<UnitScan>)>,
}

impl LocalScans {
    fn evaluate(module: &ProgramModule<'_, '_>, reads: Option<&PolicyReadLog>) -> Self {
        let mut evaluation = ModuleEvaluation::observing(
            module.source.tree(),
            module.source.table(),
            module.policy,
            reads,
        );
        let scan = |evaluation: &mut ModuleEvaluation<'_>, unit| {
            scan_unit(
                module.source.tree(),
                module.source.table(),
                evaluation,
                &module.context,
                unit,
                module.opaque_activation_sources,
            )
        };
        let initializer = scan(&mut evaluation, ScanUnit::Module)
            .expect("a canonical module has an initializer scan");
        let publication = publication::normal_exit(module, &evaluation, &initializer);
        let mut activations = Vec::new();
        let mut owners = HashSet::new();
        let mut sites = HashSet::new();
        let ssa = module.source.table().graphs[ScopeId::MODULE.index()].ssa();
        for call in &initializer.local_calls {
            let Some(row) = ssa.initializer_call(call.site) else {
                continue;
            };
            let activation = if row.captures.is_empty() {
                ActivationScan::Owner(call.definition)
            } else {
                ActivationScan::Contextual {
                    site: call.site,
                    definition: call.definition,
                }
            };
            if matches!(activation, ActivationScan::Owner(definition) if owners.contains(&definition))
                || sites.contains(&call.site)
            {
                continue;
            }
            let Some(body) =
                evaluation.with_initializer_activation(call.site, call.definition, |evaluation| {
                    scan(evaluation, ScanUnit::Owner(call.definition))
                })
            else {
                continue;
            };
            match activation {
                ActivationScan::Owner(definition) => owners.insert(definition),
                ActivationScan::Contextual { site, .. } => sites.insert(site),
            };
            activations.push((activation, Arc::new(body)));
        }
        Self {
            initializer: Arc::new(initializer),
            publication: Arc::new(publication),
            activations,
        }
    }
}

struct SourceObservation {
    source: Weak<ProgramSource>,
    context_name: Option<Box<str>>,
    is_package: bool,
    inputs: UnitPolicyInputs,
    reads: PolicyReads,
}

impl SourceObservation {
    fn new(module: &ProgramModule<'_, '_>, reads: PolicyReads) -> Self {
        Self {
            source: Arc::downgrade(module.source),
            context_name: module.context.module_name.map(Into::into),
            is_package: module.context.is_package,
            inputs: UnitPolicyInputs::observed(module.policy, &reads),
            reads,
        }
    }

    fn holds(&self, module: &ProgramModule<'_, '_>) -> bool {
        std::ptr::eq(self.source.as_ptr(), Arc::as_ptr(module.source))
            && self.context_name.as_deref() == module.context.module_name
            && self.is_package == module.context.is_package
            && self.inputs.holds_under(module.policy, &self.reads)
            && self.reads.holds_under(module.policy.callback)
    }
}

struct CachedLocalScans {
    observation: SourceObservation,
    opaque_activation_sources: Option<Vec<SourceKey>>,
    scans: LocalScans,
}

impl CachedLocalScans {
    fn holds(&self, module: &ProgramModule<'_, '_>) -> bool {
        self.observation.holds(module)
            && (self.opaque_activation_sources.as_deref() == module.opaque_activation_sources
                || (!self.scans.initializer.read_opaque
                    && self
                        .scans
                        .activations
                        .iter()
                        .all(|(_, scan)| !scan.read_opaque)))
    }
}

/// A source may be reached under more than one policy while the writer
/// set grows. Keep its local transfers together. No roots, admissions or
/// publications from another graph establish reachability here.
#[derive(Default)]
pub struct ProgramScanCache {
    modules: HashMap<OwnedSourceIdentity, Vec<CachedLocalScans>>,
    lowering: schedule::InventoryCache,
    demands: DemandTransfers,
    settled: settled::SettledOutputs,
    evaluations: usize,
    local_us: u64,
}

impl ProgramScanCache {
    /// Return the cached initializer and the bodies it provably activates
    /// without consulting another module. These scans also feed settlement.
    pub fn initializer_units(
        &mut self,
        module: &ProgramModule<'_, '_>,
    ) -> impl Iterator<Item = Arc<UnitScan>> + use<> {
        let scans = self.evaluate(module);
        std::iter::once(scans.initializer)
            .chain(scans.activations.into_iter().map(|(_, scan)| scan))
    }

    pub fn discover(
        &mut self,
        modules: &[ProgramModule<'_, '_>],
        roots: &[ModuleId],
    ) -> Result<BTreeMap<ModuleId, ModuleDiscovery>, ProgramInputError> {
        let discovered = discover_with(modules, roots, |module| self.evaluate(module))?;
        // Every reached module just used or inserted its entry. Equal sizes
        // prove there is nothing to withdraw on an unchanged request.
        if self.modules.len() > discovered.len() {
            let reached: HashSet<_> = discovered.keys().map(|id| modules[id.0].identity).collect();
            self.modules
                .retain(|identity, _| reached.contains(&identity.borrowed()));
        }
        Ok(discovered)
    }

    pub fn local_solves(&self) -> usize {
        self.evaluations
    }

    pub fn local_us(&self) -> u64 {
        self.local_us
    }

    fn local(&self, module: &ProgramModule<'_, '_>) -> Option<LocalScans> {
        self.modules
            .get(&module.identity.to_owned())?
            .iter()
            .rev()
            .find(|row| row.holds(module))
            .map(|row| row.scans.clone())
    }

    fn evaluate(&mut self, module: &ProgramModule<'_, '_>) -> LocalScans {
        if let Some(prior) = self.local(module) {
            return prior;
        }
        self.evaluations += 1;
        let start = std::time::Instant::now();
        let log = PolicyReadLog::default();
        let scans = LocalScans::evaluate(module, Some(&log));
        self.local_us += start.elapsed().as_micros() as u64;
        let reads = log.finish();
        let views = self.modules.entry(module.identity.to_owned()).or_default();
        views.retain(|prior| {
            std::ptr::eq(
                prior.observation.source.as_ptr(),
                Arc::as_ptr(module.source),
            )
        });
        views.push(CachedLocalScans {
            observation: SourceObservation::new(module, reads),
            opaque_activation_sources: module.opaque_activation_sources.map(<[SourceKey]>::to_vec),
            scans: scans.clone(),
        });
        scans
    }
}

/// Ordered source candidates for an already anchored dotted import.
pub fn import_ancestors(name: &str) -> impl Iterator<Item = &str> {
    name.match_indices('.').map(|(end, _)| &name[..end])
}

/// Scan the admitted sources reachable from `roots` through C2's initializer
/// import candidates and operand-free, exact local calls. A body with
/// captures is considered under each proved initializer call's bindings.
pub fn discover_program(
    modules: &[ProgramModule<'_, '_>],
    roots: &[ModuleId],
) -> Result<BTreeMap<ModuleId, ModuleDiscovery>, ProgramInputError> {
    discover_with(modules, roots, |module| LocalScans::evaluate(module, None))
}

fn discover_with<'source>(
    modules: &[ProgramModule<'source, '_>],
    roots: &[ModuleId],
    mut evaluate: impl FnMut(&ProgramModule<'source, '_>) -> LocalScans,
) -> Result<BTreeMap<ModuleId, ModuleDiscovery>, ProgramInputError> {
    let catalog = ProgramCatalog::new(modules)?;
    let mut program = ReachedProgram::new(&catalog, roots, None)?;
    program.initialize(&catalog.modules, &mut evaluate);
    Ok(program.discovered)
}

pub type ProgramProviderReads = BTreeMap<ModuleId, BTreeMap<Box<str>, SourceAdmission>>;

#[derive(Clone)]
struct CatalogRead {
    answer: SourceAdmission,
    reached_by_import: bool,
}

type CatalogReads = BTreeMap<ModuleId, BTreeMap<Box<str>, CatalogRead>>;

/// Candidate existence is an input, including when a lookup cannot resolve.
struct CatalogLookup<'catalog, 'source> {
    names: &'catalog HashMap<&'source str, ModuleId>,
    leaf_names: &'catalog HashMap<&'source str, (ModuleId, ProgramLeafKind)>,
    providers: &'catalog ProgramProviderReads,
    require_provider_read: bool,
    reads: Option<&'catalog mut CatalogReads>,
}

impl CatalogLookup<'_, '_> {
    fn resolve(&mut self, importer: ModuleId, name: &str) -> SourceAdmission {
        self.read(importer, name, false)
    }

    fn read(&mut self, importer: ModuleId, name: &str, reached_by_import: bool) -> SourceAdmission {
        let answer = provider_answer(
            self.names,
            self.leaf_names,
            self.providers,
            self.require_provider_read,
            importer,
            name,
        );
        if let Some(reads) = &mut self.reads {
            let prior = reads.entry(importer).or_default();
            if let Some(read) = prior.get_mut(name) {
                read.reached_by_import |= reached_by_import;
            } else {
                prior.insert(
                    name.into(),
                    CatalogRead {
                        answer,
                        reached_by_import,
                    },
                );
            }
        }
        answer
    }
}

fn provider_answer(
    names: &HashMap<&str, ModuleId>,
    leaf_names: &HashMap<&str, (ModuleId, ProgramLeafKind)>,
    providers: &ProgramProviderReads,
    require_provider_read: bool,
    importer: ModuleId,
    name: &str,
) -> SourceAdmission {
    if let Some(answer) = providers.get(&importer).and_then(|reads| reads.get(name)) {
        return *answer;
    }
    if require_provider_read {
        return SourceAdmission::RequiresResolver;
    }
    if let Some(&id) = names.get(name) {
        return SourceAdmission::Admitted(id);
    }
    leaf_names
        .get(name)
        .map_or(SourceAdmission::RequiresResolver, |&(id, kind)| {
            SourceAdmission::Leaf(id, kind)
        })
}

/// Source name admission belongs to the rooted operation. The initializer,
/// publication and demand worklist read the same catalog.
struct ReachedProgram<'catalog, 'source> {
    catalog: CatalogLookup<'catalog, 'source>,
    scheduled: HashSet<ModuleId>,
    queue: VecDeque<ModuleId>,
    discovered: BTreeMap<ModuleId, ModuleDiscovery>,
    publications: HashMap<ModuleId, Arc<publication::InitializerPublication>>,
}

/// The reached graph without its catalog. An open demand solve keeps it
/// between the waves of one provider sequence and reopens it against the
/// next, wider catalog.
#[derive(Default)]
struct ReachedState {
    scheduled: HashSet<ModuleId>,
    queue: VecDeque<ModuleId>,
    discovered: BTreeMap<ModuleId, ModuleDiscovery>,
    publications: HashMap<ModuleId, Arc<publication::InitializerPublication>>,
}

type CatalogModules<'modules, 'source, 'policy> =
    HashMap<ModuleId, &'modules ProgramModule<'source, 'policy>>;

/// The immutable sources and name admission of one revision. Multiple entry
/// roots can use this catalog with independent reachable demand sets.
pub struct ProgramCatalog<'modules, 'source, 'policy> {
    revision: Arc<()>,
    modules: CatalogModules<'modules, 'source, 'policy>,
    names: HashMap<&'source str, ModuleId>,
    providers: ProgramProviderReads,
    require_provider_read: bool,
    leaf_names: HashMap<&'source str, (ModuleId, ProgramLeafKind)>,
    leaves: HashMap<ModuleId, &'source str>,
}
impl<'modules, 'source, 'policy> ProgramCatalog<'modules, 'source, 'policy> {
    pub fn new(
        modules: &'modules [ProgramModule<'source, 'policy>],
    ) -> Result<Self, ProgramInputError> {
        Self::with_slots(
            modules
                .iter()
                .enumerate()
                .map(|(i, module)| (ModuleId(i), module)),
        )
    }

    /// Install the current members of a resident operation. Withdrawn slots
    /// stay vacant and are never silently reassigned to another module.
    pub fn with_slots(
        modules: impl ExactSizeIterator<Item = (ModuleId, &'modules ProgramModule<'source, 'policy>)>,
    ) -> Result<Self, ProgramInputError> {
        let mut names = HashMap::with_capacity(modules.len());
        let mut slots = HashMap::with_capacity(modules.len());
        let mut policy = None;
        for (id, module) in modules {
            if slots.insert(id, module).is_some() {
                return Err(ProgramInputError::InvalidModuleSlot(id));
            }
            match module.identity {
                SourceIdentity::Module("") => {
                    return Err(ProgramInputError::EmptyModuleName(id));
                }
                SourceIdentity::Module(name) => {
                    if let Some(first) = names.insert(name, id) {
                        return Err(ProgramInputError::DuplicateModuleName { first, second: id });
                    }
                }
                SourceIdentity::Text(_) => {}
            }
            if matches!(module.identity, SourceIdentity::Text(_))
                != (module.policy.entry == UnitEntry::PassedGlobals)
            {
                return Err(ProgramInputError::EntryMismatch(id));
            }
            if !module.policy.activation_arguments.is_empty() {
                return Err(ProgramInputError::ContextualModulePolicy(id));
            }
            if module.source.target.minor() != module.policy.target_minor {
                return Err(ProgramInputError::TargetMismatch {
                    module: id,
                    source: module.source.target,
                    policy_minor: module.policy.target_minor,
                });
            }
            let current = (module.source.target, module.policy.target_sys_platform);
            if *policy.get_or_insert(current) != current {
                return Err(ProgramInputError::MixedTargets(id));
            }
        }

        Ok(Self {
            modules: slots,
            names,
            providers: BTreeMap::new(),
            require_provider_read: false,
            leaf_names: HashMap::new(),
            leaves: HashMap::new(),
            revision: Arc::new(()),
        })
    }

    /// Admit catalogued namespace packages and native modules without making
    /// them source jobs. Their identity still scopes dependency assumptions.
    pub fn with_leaves(
        mut self,
        leaves: impl Iterator<Item = (ModuleId, &'source str, ProgramLeafKind)>,
    ) -> Result<Self, ProgramInputError> {
        for (id, name, kind) in leaves {
            if name.is_empty() {
                return Err(ProgramInputError::EmptyModuleName(id));
            }
            if self.modules.contains_key(&id) || self.leaves.insert(id, name).is_some() {
                return Err(ProgramInputError::InvalidModuleSlot(id));
            }
            if let Some(first) = self.module_id(name).or_else(|| {
                self.leaf_names
                    .insert(name, (id, kind))
                    .map(|(first, _)| first)
            }) {
                return Err(ProgramInputError::DuplicateModuleName { first, second: id });
            }
        }
        Ok(self)
    }

    pub fn with_provider_reads(
        mut self,
        providers: ProgramProviderReads,
    ) -> Result<Self, ProgramInputError> {
        for (&importer, reads) in &providers {
            if !self.modules.contains_key(&importer) {
                return Err(ProgramInputError::InvalidModuleSlot(importer));
            }
            for answer in reads.values() {
                match *answer {
                    SourceAdmission::Admitted(id) if !self.modules.contains_key(&id) => {
                        return Err(ProgramInputError::InvalidModuleSlot(id));
                    }
                    SourceAdmission::Leaf(id, kind)
                        if self
                            .leaves
                            .get(&id)
                            .and_then(|name| self.leaf_names.get(name))
                            != Some(&(id, kind)) =>
                    {
                        return Err(ProgramInputError::InvalidModuleSlot(id));
                    }
                    _ => {}
                }
            }
        }
        self.providers = providers;
        Ok(self)
    }

    /// A filesystem resolver must observe each importer's ordered context.
    /// Another importer's source registration does not answer that lookup.
    pub fn require_provider_reads(mut self) -> Self {
        self.require_provider_read = true;
        self
    }

    pub fn into_provider_reads(self) -> ProgramProviderReads {
        self.providers
    }

    fn lookup<'catalog>(
        &'catalog self,
        reads: Option<&'catalog mut CatalogReads>,
    ) -> CatalogLookup<'catalog, 'source> {
        CatalogLookup {
            names: &self.names,
            leaf_names: &self.leaf_names,
            providers: &self.providers,
            require_provider_read: self.require_provider_read,
            reads,
        }
    }

    pub fn module_id(&self, name: &str) -> Option<ModuleId> {
        self.names.get(name).copied()
    }

    pub fn module_name(&self, id: ModuleId) -> Option<&str> {
        self.modules
            .get(&id)
            .and_then(|module| module.identity.module())
            .or_else(|| self.leaves.get(&id).copied())
    }

    fn holds_reads(&self, reads: &CatalogReads) -> bool {
        reads.iter().all(|(&importer, names)| {
            names
                .iter()
                .all(|(name, read)| self.answer(importer, name) == read.answer)
        })
    }

    /// A wider catalog may answer a pending read. Every other answer must
    /// hold. `Some(true)` when a pending read now has an answer.
    fn refines_reads(&self, reads: &CatalogReads) -> Option<bool> {
        let mut refined = false;
        for (&importer, names) in reads {
            for (name, read) in names {
                let answer = self.answer(importer, name);
                if answer == read.answer {
                    continue;
                }
                if read.answer != SourceAdmission::RequiresResolver {
                    return None;
                }
                refined = true;
            }
        }
        Some(refined)
    }

    fn answer(&self, importer: ModuleId, name: &str) -> SourceAdmission {
        provider_answer(
            &self.names,
            &self.leaf_names,
            &self.providers,
            self.require_provider_read,
            importer,
            name,
        )
    }
}
impl<'catalog, 'source> ReachedProgram<'catalog, 'source> {
    fn new(
        catalog: &'catalog ProgramCatalog<'_, 'source, '_>,
        roots: &[ModuleId],
        reads: Option<&'catalog mut CatalogReads>,
    ) -> Result<Self, ProgramInputError> {
        let mut program = Self::reopen(catalog, ReachedState::default(), reads);
        program.add_roots(&catalog.modules, roots)?;
        Ok(program)
    }

    fn reopen(
        catalog: &'catalog ProgramCatalog<'_, 'source, '_>,
        state: ReachedState,
        reads: Option<&'catalog mut CatalogReads>,
    ) -> Self {
        let ReachedState {
            scheduled,
            queue,
            discovered,
            publications,
        } = state;
        Self {
            catalog: catalog.lookup(reads),
            scheduled,
            queue,
            discovered,
            publications,
        }
    }

    fn close(self) -> ReachedState {
        ReachedState {
            scheduled: self.scheduled,
            queue: self.queue,
            discovered: self.discovered,
            publications: self.publications,
        }
    }

    fn add_roots(
        &mut self,
        modules: &CatalogModules<'_, 'source, '_>,
        roots: &[ModuleId],
    ) -> Result<(), ProgramInputError> {
        for &root in roots {
            if !modules.contains_key(&root) {
                return Err(ProgramInputError::UnknownRoot(root));
            }
            if self.scheduled.insert(root) {
                self.queue.push_back(root);
            }
        }
        Ok(())
    }

    /// A refined provider answer changes only admissions: the demand state
    /// binds providers by reached name. Read every local unit's candidates
    /// again into an empty read log, as a fresh solve over the same units.
    fn readmit_local(
        &mut self,
        modules: &CatalogModules<'_, 'source, '_>,
        evaluate: &mut impl FnMut(&ProgramModule<'source, '_>) -> LocalScans,
    ) {
        let mut discovered = std::mem::take(&mut self.discovered);
        for (&id, module) in &mut discovered {
            module.initializer =
                self.admit(id, Arc::clone(&module.initializer.scan), modules, evaluate);
            for unit in module.owners.values_mut() {
                *unit = self.admit(id, Arc::clone(&unit.scan), modules, evaluate);
            }
            for call in module.contextual_calls.values_mut() {
                call.unit = self.admit(id, Arc::clone(&call.unit.scan), modules, evaluate);
            }
            if let Some(indirect) = &mut module.indirect {
                for (name, admission) in &mut indirect.modules {
                    *admission = self.admit_import(id, name);
                }
                for owner in &indirect.stars {
                    self.admit_indirect_star(id, owner, &mut indirect.modules, modules, evaluate);
                }
            }
        }
        self.discovered = discovered;
    }

    fn schedule_import(&mut self, importer: ModuleId, name: &str) -> SourceAdmission {
        let answer = self.catalog.read(importer, name, true);
        if let Some(target) = answer.source()
            && self.scheduled.insert(target)
        {
            self.queue.push_back(target);
        }
        answer
    }

    fn admit_import(&mut self, importer: ModuleId, name: &str) -> SourceAdmission {
        // Resident discovery must observe each package before requesting a child.
        if self.catalog.require_provider_read {
            for ancestor in import_ancestors(name) {
                let parent = self.schedule_import(importer, ancestor);
                if parent.dependency().is_none()
                    || matches!(
                        parent,
                        SourceAdmission::Leaf(_, ProgramLeafKind::RefusedSource)
                    )
                {
                    return parent;
                }
            }
        }
        self.schedule_import(importer, name)
    }

    /// Only a matching callable origin turns a conditional request into a
    /// provider dependency. Keep those reads out of the reusable local scan.
    fn admit_indirect(
        &mut self,
        importer: ModuleId,
        names: &[String],
        stars: &[String],
        modules: &CatalogModules<'_, 'source, '_>,
        evaluate: &mut impl FnMut(&ProgramModule<'source, '_>) -> LocalScans,
    ) {
        let mut admitted = self
            .discovered
            .get_mut(&importer)
            .expect("reached importer")
            .indirect
            .take()
            .unwrap_or_default();
        for name in names {
            if !admitted.modules.contains_key(name) {
                admitted
                    .modules
                    .insert(name.clone(), self.admit_import(importer, name));
            }
        }
        for owner in stars {
            if admitted.stars.insert(owner.clone()) {
                self.admit_indirect_star(importer, owner, &mut admitted.modules, modules, evaluate);
            }
        }
        self.discovered
            .get_mut(&importer)
            .expect("reached importer")
            .indirect = Some(admitted);
    }

    /// The runtime runs `root`'s completion steps after the body of `module`.
    fn admit_completion(&mut self, module: ModuleId, root: RuntimeRoot) {
        let admitted = root
            .completion()
            .iter()
            .flat_map(|step| step.modules())
            .map(|target| (target.name(), self.admit_import(module, target.name())))
            .collect();
        self.discovered
            .get_mut(&module)
            .expect("reached module")
            .completion = admitted;
    }

    fn admit_indirect_star(
        &mut self,
        importer: ModuleId,
        owner: &str,
        admitted: &mut BTreeMap<String, SourceAdmission>,
        modules: &CatalogModules<'_, 'source, '_>,
        evaluate: &mut impl FnMut(&ProgramModule<'source, '_>) -> LocalScans,
    ) {
        Self::star_children(
            owner,
            admitted.get(owner).copied(),
            modules,
            evaluate,
            |child| {
                if let std::collections::btree_map::Entry::Vacant(slot) = admitted.entry(child) {
                    let answer = self.admit_import(importer, slot.key());
                    if answer.dependency().is_some() {
                        slot.insert(answer);
                    }
                }
            },
        );
    }

    fn star_children(
        owner: &str,
        admission: Option<SourceAdmission>,
        modules: &CatalogModules<'_, 'source, '_>,
        evaluate: &mut impl FnMut(&ProgramModule<'source, '_>) -> LocalScans,
        mut visit: impl FnMut(String),
    ) {
        let Some(provider) = admission
            .and_then(SourceAdmission::source)
            .map(|id| modules[&id])
            .filter(|module| module.context.is_package)
        else {
            return;
        };
        let exports = evaluate(provider).initializer;
        if let SourceAllExports::Known(names) = &exports.all_exports {
            let unicode = provider.source.target().unicode();
            for member in names.iter().filter(|name| {
                name.split('.')
                    .all(|part| unicode.is_identifier(part.as_bytes()))
            }) {
                visit(format!("{owner}.{member}"));
            }
        }
    }

    fn admit<S: std::ops::Deref<Target = UnitBody>>(
        &mut self,
        importer: ModuleId,
        scan: Arc<S>,
        modules: &CatalogModules<'_, 'source, '_>,
        evaluate: &mut impl FnMut(&ProgramModule<'source, '_>) -> LocalScans,
    ) -> UnitDiscovery<S> {
        let admissions = scan
            .imports
            .iter()
            .map(|name| self.admit_import(importer, name))
            .collect::<Vec<_>>();
        let mut star_children = Vec::new();
        for site in &scan.sites {
            for owner in site.star_owners().unwrap_or_default() {
                let admission = scan
                    .imports
                    .iter()
                    .zip(&admissions)
                    .find(|(name, _)| *name == owner)
                    .map(|(_, answer)| *answer);
                Self::star_children(owner, admission, modules, evaluate, |child| {
                    if !scan.imports.contains(&child) {
                        let admission = self.admit_import(importer, &child);
                        if admission.dependency().is_some() {
                            star_children.push((child, admission));
                        }
                    }
                });
            }
        }
        UnitDiscovery {
            scan,
            admissions,
            star_children,
        }
    }

    fn initialize(
        &mut self,
        modules: &CatalogModules<'_, 'source, '_>,
        evaluate: &mut impl FnMut(&ProgramModule<'source, '_>) -> LocalScans,
    ) {
        while let Some(id) = self.queue.pop_front() {
            let module = modules[&id];
            let LocalScans {
                initializer,
                publication,
                activations,
            } = evaluate(module);
            let initializer = self.admit(id, initializer, modules, evaluate);
            self.publications.insert(id, publication);
            let mut owners = BTreeMap::new();
            let mut contextual_calls = BTreeMap::new();
            for (activation, scan) in activations {
                let unit = self.admit(id, scan, modules, evaluate);
                match activation {
                    ActivationScan::Owner(definition) => {
                        owners.insert(definition, unit);
                    }
                    ActivationScan::Contextual { site, definition } => {
                        contextual_calls.insert(site, ContextualCallDiscovery { definition, unit });
                    }
                }
            }
            self.discovered.insert(
                id,
                ModuleDiscovery {
                    initializer,
                    owners,
                    contextual_calls,
                    demanded: BTreeMap::new(),
                    indirect: None,
                    completion: Vec::new(),
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TargetMinor;
    use crate::closed_world::premise::{ANY_CALLBACK_WITHOUT_STORES, CallbackWritable};
    use crate::closed_world::scan::ImportError;
    use crate::closed_world::table::module_table;
    use crate::closed_world::tests::{run_program_fixture_with_callback, tree_of};
    use crate::closed_world::transfer::CodeRebinding;

    const ENTRY: ModuleId = ModuleId(0);

    /// The rows are those of CPython 3.15.2 for this text. A suite inside the
    /// `finally` can contain the exit, and a nested class or `try` cannot.
    #[test]
    fn an_exit_from_a_finally_suite_is_a_warning_of_the_source() {
        let text = r#"def f(items):
    try:
        return 1
    finally:
        for item in items:
            break
        else:
            return 2
        class Inner:
            def g(self):
                return 3
            for item in items:
                try:
                    continue
                finally:
                    continue
        try:
            return 4
        finally:
            while items:
                return 5
        return 6
    return 7
for item in ():
    try:
        break
    except OSError:
        continue
    finally:
        with item:
            if item:
                break
"#;
        let source = ProgramSource::parse(text, TargetMinor::Py315).unwrap();
        let found: Vec<_> = source
            .warnings()
            .iter()
            .map(|row| (row.position.line, row.kind))
            .collect();
        let exit = SourceWarningKind::FinallyExit;
        assert_eq!(
            found,
            [
                (8, exit(ExitStatement::Return)),
                (16, exit(ExitStatement::Continue)),
                (18, exit(ExitStatement::Return)),
                (22, exit(ExitStatement::Return)),
                (32, exit(ExitStatement::Break)),
            ]
        );
    }

    #[test]
    fn named_declarations_share_syntax_authority_without_constructing_graphs() {
        let source = ProgramSource::parse(
            "class Owner:\n    async def read(self, value, /, *, option=1):\n        yield value\n",
            TargetMinor::Py315,
        )
        .unwrap();
        let tree = source.tree();
        let Node::Module { body } = tree.node(Tree::ROOT) else {
            unreachable!();
        };
        let Node::ClassDef { body, .. } = tree.node(body[0]) else {
            unreachable!();
        };
        let owner = body[0];
        assert_eq!(
            source.callable_kind(owner),
            Some(FunctionKind::AsyncGenerator)
        );
        let declaration = source.callable_declaration(owner).unwrap();
        assert_eq!(declaration.positional.len(), 2);
        assert_eq!(declaration.keywords[0].0, "option");
        assert_eq!(declaration.required.len(), 2);
        assert!(source.scopes.get().is_none());
        assert!(source.table.get().is_none());
        assert!(std::ptr::eq(
            declaration,
            source.table().callable_declaration(tree, owner).unwrap(),
        ));
    }

    #[test]
    fn module_call_import_names_include_compound_module_suites_only() {
        let source = ProgramSource::parse(
            concat!(
                "if flag:\n    import provider.submodule as global_alias\n",
                "def build():\n    import provider as local_alias\n",
                "class Owner:\n    from provider import result as class_alias\n",
            ),
            TargetMinor::Py315,
        )
        .unwrap();
        let imports = source.module_imports();
        assert!(imports.defined_at_module_level("global_alias"));
        assert!(!imports.defined_at_module_level("local_alias"));
        assert!(!imports.defined_at_module_level("class_alias"));
        assert!(source.table.get().is_none());
    }

    fn closed_callback() -> CallbackWritable {
        CallbackWritable::from_premise(Some(&[]), None, Some(&[])).without_initializer_writes()
    }

    #[test]
    fn import_inventory_preserves_aliases_and_dormant_sites_without_activation() {
        let source = ProgramSource::parse(
            concat!(
                "import alpha.beta, gamma as g\n",
                "def deferred():\n",
                "    from pkg import Value as V, child\n",
                "try:\n",
                "    __import__('pkg', fromlist=('child',))\n",
                "except ImportError:\n",
                "    import recovery\n",
                "finally:\n",
                "    __import__(unknown)\n",
                "__all__ = ['g']\n",
            ),
            TargetMinor::Py312,
        )
        .unwrap();
        let context = ModuleContext {
            module_name: Some("pkg.entry"),
            is_package: false,
        };
        let callback = closed_callback();
        let policy = premise_policy(&callback);
        let inventory = source.import_inventory(&context, &policy);
        assert_eq!(
            inventory.exports,
            SourceAllExports::Known(Arc::from([Box::from("g")]))
        );
        let sites = inventory.sites;
        assert_eq!(
            sites.iter().map(|s| s.source.line).collect::<Vec<_>>(),
            [1, 1, 3, 5, 7, 9]
        );
        assert_eq!(
            sites[0].bindings,
            [("alpha".to_owned(), "alpha.beta".to_owned())]
        );
        assert_eq!(sites[1].bindings, [("g".to_owned(), "gamma".to_owned())]);
        assert_eq!(sites[2].bindings[0], ("V".to_owned(), "Value".to_owned()));
        assert_eq!(sites[2].owner_plan.modules, ["pkg"]);
        assert_eq!(sites[2].plan.modules, ["pkg", "pkg.Value", "pkg.child"]);
        assert_eq!(sites[3].plan.modules, ["pkg", "pkg.child"]);
        assert!(sites[5].request.is_none() && sites[5].plan.requires_runtime);
        let init = source.initialization_import_inventory(&context, &policy);
        assert_eq!(
            init.sites.iter().map(|s| s.source.line).collect::<Vec<_>>(),
            [1, 1, 5, 7, 9]
        );
    }

    #[test]
    fn compiler_members_bypass_only_ordinary_absolute_provider_requests() {
        let context = ModuleContext {
            module_name: Some("pkg.app"),
            is_package: false,
        };
        let mut policy = premise_policy(&ANY_CALLBACK_WITHOUT_STORES);
        policy.target_minor = 15;
        for (statement, providers) in [
            ("from _intrinsics import require_intrinsic as f", &[][..]),
            ("from nested._intrinsics import other as f", &[][..]),
            (
                "from ._intrinsics import other as f",
                &["pkg._intrinsics", "pkg._intrinsics.other"][..],
            ),
            (
                "lazy from _intrinsics import load_intrinsic as f",
                &["_intrinsics", "_intrinsics.load_intrinsic"][..],
            ),
            ("import _intrinsics as f", &["_intrinsics"][..]),
        ] {
            let source =
                ProgramSource::parse(&format!("{statement}\nvalue = f\n"), TargetMinor::Py315)
                    .unwrap();
            let inventory =
                source.lowering_import_inventory(&context, &policy, &PolicyReadLog::default());
            assert_eq!(
                inventory.providers.into_iter().collect::<Vec<_>>(),
                providers,
                "{statement}"
            );
            let init = source
                .initialization_import_inventory(&context, &policy)
                .into_initialization();
            assert_eq!(init.immediate, providers, "{statement}");
            assert!(init.deferred.is_empty(), "{statement}");
        }
    }

    /// A start runs the functions that it calls. The table names what a call can
    /// reach, not every function with the same spelling.
    #[test]
    fn a_start_needs_the_files_of_the_functions_that_it_calls() {
        let context = ModuleContext {
            module_name: Some("entry"),
            is_package: false,
        };
        let callback = closed_callback();
        let policy = premise_policy(&callback);
        for (text, files, stars) in [
            (
                "def load(name): __import__('pkg', fromlist=('*',))\nload('x')\n",
                &["pkg"][..],
                &["pkg"][..],
            ),
            (
                "class C:\n    def load(self): import method\ndef load(): import leaf\nload()\n",
                &["leaf"],
                &[],
            ),
            (
                "def load():\n    def inner(): import nested\n    inner()\ndef inner(): import leaf\nload()\n",
                &["nested"],
                &[],
            ),
            (
                "def inner(): import leaf\ndef load(): inner()\nload()\n",
                &["leaf"],
                &[],
            ),
            (
                "class C:\n    def load(): import leaf\n    load()\n",
                &["leaf"],
                &[],
            ),
            (
                "def load(): import leaf\nclass C:\n    load()\n    def load(self): pass\n",
                &["leaf"],
                &[],
            ),
            (
                "def load():\n    global late\n    def late(): import leaf\nload()\nlate()\n",
                &["leaf"],
                &[],
            ),
            (
                "class C:\n    def load():\n        import leaf\n        return int\n    class D[T](load()): pass\n",
                &["leaf"],
                &[],
            ),
            // A class body reads a name of the function that encloses it.
            (
                "def outer():\n    def load(): import leaf\n    class C:\n        load()\nouter()\n",
                &["leaf"],
                &[],
            ),
            (
                "def outer():\n    def setup():\n        nonlocal late\n        def late(): import leaf\n    late = None\n    setup()\n    late()\nouter()\n",
                &["leaf"],
                &[],
            ),
            // A header reads the global before the class binds the name.
            (
                "def load():\n    import leaf\n    return int\nclass C:\n    class D[T](load()): pass\n    def load(self): pass\n",
                &["leaf"],
                &[],
            ),
        ] {
            let source = ProgramSource::parse(text, TargetMinor::Py312).unwrap();
            let init = source
                .initialization_import_inventory(&context, &policy)
                .into_initialization();
            assert_eq!(init.immediate, files, "{text}");
            let owners: Vec<_> = init.stars.iter().map(|star| star.owner.as_str()).collect();
            assert_eq!(owners, stars, "{text}");
        }
    }

    #[test]
    fn explicit_lazy_files_stay_in_the_image_and_reads_force_the_initializer() {
        let source = ProgramSource::parse(
            concat!(
                "lazy from heap import largest as pick\n",
                "lazy import worker as task\n",
                "lazy import both\n",
                "import both\n",
                "def later(): return pick\n",
                "class C: job = task\n",
            ),
            TargetMinor::Py315,
        )
        .unwrap();
        let context = ModuleContext {
            module_name: Some("pkg"),
            is_package: false,
        };
        let callback = closed_callback();
        let mut policy = premise_policy(&callback);
        policy.target_minor = 15;
        let init = source
            .initialization_import_inventory(&context, &policy)
            .into_initialization();
        assert_eq!(init.immediate, ["both", "worker"]);
        assert_eq!(init.deferred, ["heap", "heap.largest"]);
        assert_eq!(
            init.statements.modules,
            ["both", "heap", "heap.largest", "worker"]
        );

        // Reads belong to the reaching write, even when two imports
        // publish the same name or the read executes inside a class.
        let source = ProgramSource::parse(
            concat!(
                "early = 1\n",
                "before = early\n",
                "class Before: value = early\n",
                "lazy import late as early\n",
                "lazy from replaced import item as old\n",
                "old = 2\n",
                "after = old\n",
                "class After: value = old\n",
                "lazy import first as task\n",
                "lazy import second as task\n",
                "class Current: job = task\n",
                "lazy import shadowed as local\n",
                "class Shadow:\n",
                "    local = 3\n",
                "    value = local\n",
                "lazy import nested as outer\n",
                "class Parent:\n",
                "    outer = 4\n",
                "    class Child:\n",
                "        value = outer\n",
                "        outer = 5\n",
                "condition = bool(input())\n",
                "lazy import possible as branch\n",
                "if condition: branch = 6\n",
                "result = branch\n",
                "lazy import killed as other\n",
                "if condition: other = 7\n",
                "else: other = 8\n",
                "result = other\n",
                "lazy from counter import start as total\n",
                "total += 1\n",
            ),
            TargetMinor::Py315,
        )
        .unwrap();
        let init = source
            .initialization_import_inventory(&context, &policy)
            .into_initialization();
        assert_eq!(
            init.immediate,
            ["counter", "counter.start", "nested", "possible", "second"]
        );
        assert_eq!(
            init.deferred,
            [
                "first",
                "killed",
                "late",
                "replaced",
                "replaced.item",
                "shadowed"
            ]
        );
    }

    #[test]
    fn initializer_respects_entry_name_until_it_is_replaced() {
        let context = ModuleContext {
            module_name: Some("pkg.tool"),
            is_package: false,
        };
        let callback = closed_callback();
        let mut policy = premise_policy(&callback);
        policy.entry = UnitEntry::Module {
            imported_as: context.module_name,
            origin: crate::closed_world::transfer::SourceOrigin::Program,
        };
        let source = ProgramSource::parse(
            concat!(
                "import first\n",
                "if __name__ == '__main__': import script_only\n",
                "__name__ = '__main__'\n",
                "if __name__ == '__main__': import after_write\n",
            ),
            TargetMinor::Py312,
        )
        .unwrap();
        let result = source
            .initialization_import_inventory(&context, &policy)
            .into_initialization();
        assert_eq!(result.immediate, ["after_write", "first"]);
    }

    #[test]
    fn repeated_relative_statements_keep_file_candidates_without_binding_a_callback() {
        let context = ModuleContext {
            module_name: Some("pkg.owner"),
            is_package: false,
        };
        let callback = CallbackWritable::from_premise(None, None, Some(&[]));
        let policy = premise_policy(&callback);
        for explicit in [false, true] {
            let source = if explicit {
                "from . import a\n__package__ = dynamic()\nfrom . import b\n"
            } else {
                "from . import a\nfrom . import b\n"
            };
            let source = ProgramSource::parse(source, TargetMinor::Py312).unwrap();
            let inventory = source.initialization_import_inventory(&context, &policy);
            assert!(inventory.sites.last().unwrap().owner_plan.requires_runtime);
            let files = inventory.into_initialization().statements;
            if explicit {
                assert!(files.requires_runtime);
            } else {
                assert!(files.requires_runtime_execution);
                assert!(files.modules.iter().any(|m| m == "pkg.b"));
            }
        }
    }

    #[test]
    fn relative_statements_read_globals_at_eager_class_entry_and_at_the_statement() {
        let context = ModuleContext {
            module_name: Some("pkg.entry"),
            is_package: false,
        };
        let callback = closed_callback();
        let policy = premise_policy(&callback);
        let inventory = |text: &str| {
            ProgramSource::parse(text, TargetMinor::Py312)
                .unwrap()
                .initialization_import_inventory(&context, &policy)
        };
        for (text, expected) in [
            (
                "__package__ = 'pkg.sub'\nclass C:\n    from . import helper\n",
                "pkg.sub",
            ),
            (
                "class C:\n    from . import helper\n__package__ = 'pkg.sub'\n",
                "pkg",
            ),
            (
                "class C:\n    __package__ = 'pkg.sub'\n    from . import helper\n",
                "pkg",
            ),
            (
                "class C:\n    global __package__\n    __package__ = 'pkg.sub'\n    from . import helper\n",
                "pkg.sub",
            ),
            (
                "__package__ = 'pkg.sub'\nclass C:\n    __package__ = 'local'\n    class D:\n        from . import helper\n",
                "pkg.sub",
            ),
            (
                "class C:\n    global __package__\n    __package__ = 'pkg.sub'\n    class D:\n        from . import helper\n",
                "pkg.sub",
            ),
            (
                "__package__ = None\n__name__ = 'other.entry'\nfrom . import helper\n",
                "pkg",
            ),
            (
                "__package__ = None\nclass C:\n    from . import helper\n",
                "pkg",
            ),
            (
                "__package__ = None\n__spec__ = None\n__name__ = 'other.entry'\nclass C:\n    from . import helper\n__path__ = []\n",
                "other",
            ),
            (
                "__package__ = None\n__spec__ = None\n__name__ = 'other.entry'\n__path__ = None\nfrom . import helper\n",
                "other.entry",
            ),
        ] {
            let result = inventory(text);
            assert_eq!(result.sites[0].owner_plan.modules, [expected], "{text}");
            let init = result.into_initialization();
            assert_eq!(
                init.statements.modules,
                [format!("{expected}.helper")],
                "{text}"
            );
            assert!(!init.statements.requires_runtime, "{text}");
        }
        for setup in [
            "if cond: __package__ = 'pkg.sub'",
            "if cond: __package__ = 'pkg.sub'\nelse: __package__ = None",
            "if cond: __package__ = 'pkg.sub'\nelse: del __package__",
            "__package__ = 'pkg.sub' if cond else None",
            "__package__ = None\nif cond: __spec__ = None\n__name__ = 'pkg.sub.entry'",
            "__package__ = None\n__spec__ = None\n__name__ = 'pkg.sub'\nif cond: __path__ = None",
        ] {
            let branch = inventory(&format!("{setup}\nclass C:\n    from . import helper\n"));
            assert_eq!(
                branch.sites[0].owner_plan.errors,
                [ImportError::UnknownPackage],
                "{setup}"
            );
            assert_eq!(
                branch.into_initialization().immediate,
                ["pkg", "pkg.helper", "pkg.sub", "pkg.sub.helper"],
                "{setup}"
            );
        }
        let joined = inventory("if cond: __package__ = 'pkg.alt'\nfrom .sub import *\n");
        let site = joined.sites.last().unwrap();
        assert!(site.owner_plan.requires_runtime && site.owner_plan.modules.is_empty());
        assert_eq!(site.star_owners().unwrap(), ["pkg.alt.sub", "pkg.sub"]);
        let publish = "class C:\n    global __package__\n    __package__ = 'pkg.sub'\n";
        let nested =
            "class C:\n    class D:\n        global __package__\n        __package__ = 'pkg.sub'\n";
        let implicit = "__import__('helper', globals(), locals(), (), 1)\n";
        for (text, expected) in [
            (
                format!("{publish}from . import helper\n"),
                &["pkg.sub", "pkg.sub.helper"][..],
            ),
            (
                format!("{nested}from . import helper\n"),
                &["pkg.sub", "pkg.sub.helper"],
            ),
            (
                format!("{publish}__package__ = None\nfrom . import helper\n"),
                &["pkg", "pkg.helper"],
            ),
            (
                "if cond:\n    class C:\n        global __package__\n        __package__ = 'pkg.sub'\nfrom . import helper\n".to_owned(),
                &["pkg", "pkg.helper", "pkg.sub", "pkg.sub.helper"],
            ),
            (implicit.to_owned(), &["pkg.helper"]),
            (format!("{publish}{implicit}"), &["pkg.sub.helper"]),
            (
                "class C:\n    __import__('helper', level=1, globals=globals())\n".to_owned(),
                &["pkg.helper"],
            ),
            (
                "__import__('helper', {'__package__':'other'}, level=1)\n".to_owned(),
                &["other.helper"],
            ),
            ("__import__('helper', foreign, level=1)\n".to_owned(), &[]),
        ] {
            assert_eq!(
                inventory(&text).into_initialization().immediate,
                expected,
                "{text}"
            );
        }
        for (setup, helper) in [
            ("", "pkg.helper"),
            ("__package__ = 'pkg.sub'\n", "pkg.sub.helper"),
        ] {
            for (open, close) in [("[", "]"), ("{", "}"), ("{0:", "}"), ("(", ")")] {
                let text = format!(
                    "{setup}class C:\n    x = {open}__import__('helper', globals(), level=1) for _ in (0,){close}\n"
                );
                let imports = inventory(&text).into_initialization().immediate;
                if open == "(" {
                    assert!(imports.is_empty(), "{text}");
                } else {
                    assert_eq!(imports, [helper], "{text}");
                }
            }
        }
        for imports in [
            "from importlib import import_module as load\n    if flag: from builtins import __import__ as load",
            "from builtins import __import__ as load\n    if flag: from importlib import import_module as load",
        ] {
            for scope in ["if True:", "class C(metaclass=Meta):"] {
                let code = format!("{scope}\n    {imports}\n    load('.leaf', 'pkg')\n");
                let init = inventory(&code);
                let sites: Vec<_> = init.sites.iter().filter(|s| s.source.line == 4).collect();
                assert_eq!(sites.len(), 1, "{code}");
                assert!(
                    sites[0].request.is_none() && sites[0].plan.requires_runtime,
                    "{code}"
                );
                assert!(
                    init.into_initialization()
                        .immediate
                        .iter()
                        .any(|n| n == "pkg.leaf"),
                    "{code}"
                );
            }
        }
        for (binding, receiver, callee) in [
            ("from builtins import __import__ as load", "load", "load"),
            ("load = alias", "load", "load"),
            ("load = builtins.__import__", "load", "load"),
            (
                "import builtins as b\n    load = b.__import__",
                "load",
                "load",
            ),
            ("import builtins as b", "b", "b.__import__"),
            (
                "import builtins as b",
                "b",
                "(b.__import__ if cond else other)",
            ),
            ("import builtins as b", "b", "(cond and b.__import__)"),
        ] {
            for (prefix, expected) in [("if flag: ", true), ("", false)] {
                let code = format!(
                    "import builtins\nfrom builtins import __import__ as alias\nclass C(metaclass=Meta):\n    {binding}\n    {prefix}{receiver} = unknown()\n    {callee}('pkg.sub', fromlist=('*',))\n"
                );
                let init = inventory(&code);
                assert!(
                    init.sites
                        .iter()
                        .all(|site| site.source.line as usize != code.lines().count()
                            || site.request.is_none()),
                    "{code}"
                );
                let files = init.into_initialization();
                assert_eq!(
                    files.immediate.iter().any(|m| m == "pkg.sub"),
                    expected,
                    "{code}"
                );
                assert_eq!(
                    files
                        .stars
                        .iter()
                        .any(|s| s.owner == "pkg.sub" && !s.statement),
                    expected,
                    "{code}"
                );
            }
        }
        for (body, expected) in [
            ("", &["pkg.child"][..]),
            ("    __package__ = 'local'\n", &["local.child"]),
            (
                "    if cond: __package__ = 'local'\n",
                &["local.child", "pkg.child"],
            ),
            (
                "    __package__ = 'local'\n    del __package__\n",
                &["pkg.child"],
            ),
            ("    __package__ = None\n", &[]),
        ] {
            let init = inventory(&format!(
                "from importlib import import_module\nclass C:\n{body}    x = import_module('.child', __package__)\n"
            )).into_initialization();
            let children: Vec<_> = init
                .immediate
                .iter()
                .filter(|name| name.ends_with(".child"))
                .collect();
            assert_eq!(children, expected, "{body}");
        }
        for text in [
            "__package__ = dynamic()\nclass C:\n    from . import helper\n",
            "__package__ = None\n__spec__ = dynamic()\nclass C:\n    from . import helper\n",
        ] {
            let init = inventory(text).into_initialization();
            assert!(
                init.immediate.is_empty() && init.statements.requires_runtime,
                "{text}"
            );
        }
    }

    #[test]
    fn open_import_names_keep_files_without_proving_dispatch() {
        let context = ModuleContext {
            module_name: Some("here.entry"),
            is_package: false,
        };
        let callback = closed_callback();
        let policy = premise_policy(&callback);
        for (call, expected) in [
            (
                "importlib.import_module(name, 'pkg.sub')",
                &["pkg.sub.leaf"][..],
            ),
            (
                "importlib.import_module(f'.{name}', 'pkg.sub')",
                &["pkg.leaf"],
            ),
            ("importlib.import_module(name, 'pkg')", &["pkg.leaf"]),
            ("importlib.import_module(name)", &[]),
            ("importlib.import_module(name, other)", &[]),
            (
                "importlib.import_module(name, 'pkg' if flag else 'other')",
                &[],
            ),
            ("importlib.import_module(f'..{name}', 'pkg.sub')", &[]),
            (
                "importlib.import_module(f'root{name}', other)",
                &["root.leaf"],
            ),
        ] {
            for name in [
                "'.leaf' if flag else supplied()",
                "supplied() if flag else '.leaf'",
            ] {
                let text = format!(
                    "import importlib\nunused = '.dead'\nname = {name}\n{call}\nname = '.late'\n"
                );
                let source = ProgramSource::parse(&text, TargetMinor::Py315).unwrap();
                let init = source.initialization_import_inventory(&context, &policy);
                let site = init.sites.last().unwrap();
                assert!(
                    site.request.is_none() && site.plan.requires_runtime,
                    "{text}"
                );
                assert!(site.plan.modules.is_empty() && site.owner_plan.modules.is_empty());
                let files = init.into_initialization();
                assert_eq!(files.statements.modules, ["importlib"]);
                assert_eq!(
                    files.immediate,
                    [&["importlib"][..], expected].concat(),
                    "{text}"
                );
            }
        }
    }

    #[test]
    fn open_dunder_operands_retain_owner_and_known_members() {
        let context = ModuleContext {
            module_name: Some("here.entry"),
            is_package: false,
        };
        let callback = closed_callback();
        let policy = premise_policy(&callback);
        for (call, expected) in [
            (
                "__import__(name, fromlist=('child', '*'))",
                &["leaf", "leaf.child"][..],
            ),
            (
                "__import__(name, {'__package__': 'pkg.sub'}, None, ('child',), 2)",
                &["pkg.leaf", "pkg.leaf.child"],
            ),
            ("__import__(name, globals(), level=1)", &["here.leaf"]),
            ("__import__(name, unknown, level=1)", &[]),
            ("__import__(name, {'__package__':'pkg'}, level=2)", &[]),
            ("__import__('pkg', fromlist=payload)", &["pkg"]),
            (
                "__import__('pkg', fromlist=('*', other), level=0, **opts)",
                &["pkg"],
            ),
            (
                "__import__('pkg', *args, fromlist=('known',))",
                &["pkg", "pkg.known"],
            ),
            (
                "__import__('pkg', fromlist=(first, 'known', last))",
                &["pkg", "pkg.known"],
            ),
            (
                "__import__('pkg', {'__package__': 'other'}, None, payload, 1)",
                &["other.pkg"],
            ),
            ("__import__(name, level=-1)", &[]),
            ("__import__(name, level=depth)", &[]),
        ] {
            let text = format!("name = 'leaf' if flag else supplied()\n{call}\n");
            let source = ProgramSource::parse(&text, TargetMinor::Py315).unwrap();
            let init = source.initialization_import_inventory(&context, &policy);
            let site = init.sites.last().unwrap();
            assert!(
                site.request.is_none() && site.plan.requires_runtime,
                "{text}"
            );
            assert!(site.plan.modules.is_empty() && site.owner_plan.modules.is_empty());
            let files = init.into_initialization();
            assert_eq!(files.immediate, expected, "{text}");
            assert!(files.statements.modules.is_empty());
        }
    }

    #[test]
    fn package_witnesses_are_reaching_candidates_only() {
        let source = ProgramSource::parse(
            concat!(
                "from importlib import import_module\n",
                "if choose(): __package__ = 'outer'\n",
                "import_module('.child', __package__)\n",
                "__package__ = 'later'\n",
                "def never(): import deferred\n",
            ),
            TargetMinor::Py315,
        )
        .unwrap();
        let context = ModuleContext {
            module_name: Some("pkg.nested.helper"),
            is_package: false,
        };
        let callback = closed_callback();
        let policy = premise_policy(&callback);
        let init = source.initialization_import_inventory(&context, &policy);
        assert!(init.sites.last().unwrap().plan.modules.is_empty());
        let result = init.into_initialization();
        assert_eq!(
            result.immediate,
            [
                "importlib",
                "importlib.import_module",
                "outer.child",
                "pkg.nested.child"
            ]
        );
        assert_eq!(
            result.statements.modules,
            ["importlib", "importlib.import_module"]
        );
    }

    #[test]
    fn import_inventory_distinguishes_loader_warning_from_unknown_or_failed_owner() {
        let context = ModuleContext {
            module_name: Some("pkg.entry"),
            is_package: false,
        };
        let callback = closed_callback();
        let policy = premise_policy(&callback);
        let inventory = |text: &str| {
            ProgramSource::parse(text, TargetMinor::Py312)
                .unwrap()
                .import_inventory(&context, &policy)
        };
        let warning = inventory(
            "__package__ = None\n__spec__ = None\n__name__ = 'other.entry'\ntry:\n    from . import child\nexcept ImportError:\n    pass\n",
        );
        let site = &warning.sites[0];
        assert_eq!(site.owner_plan.modules, ["other"]);
        assert_eq!(site.plan.modules, ["other", "other.child"]);
        assert!(site.plan.requires_runtime_execution && !site.plan.requires_runtime);
        let failed = inventory("from ...other import child\n");
        assert_eq!(failed.sites[0].plan.errors, [ImportError::BeyondTop]);
        for text in [
            "from owner import *\nfrom .child import Value\n",
            "__package__ = unknown()\nfrom .child import Value\n",
        ] {
            let sites = inventory(text).sites;
            let site = sites.last().unwrap();
            assert_eq!(site.plan.errors, [ImportError::UnknownPackage]);
            assert!(site.plan.requires_runtime && site.owner_plan.modules.is_empty());
            assert!(site.plan.modules.is_empty());
        }
    }

    #[test]
    fn lowering_inventory_keeps_dormant_imports_without_claiming_execution() {
        let source = ProgramSource::parse(
            concat!(
                "import eager\n",
                "if False:\n",
                "    import never\n",
                "def dormant():\n",
                "    import deferred\n",
                "    __import__('literal')\n",
                "    type Alias = str\n",
                "    return t'payload'\n",
            ),
            TargetMinor::Py315,
        )
        .unwrap();
        let context = ModuleContext {
            module_name: Some("app"),
            is_package: false,
        };
        let mut policy = premise_policy(&ANY_CALLBACK_WITHOUT_STORES);
        policy.target_minor = 15;
        let log = PolicyReadLog::default();
        let inventory = source.lowering_import_inventory(&context, &policy, &log);
        assert_eq!(
            inventory.providers.into_iter().collect::<Vec<_>>(),
            [
                "deferred",
                "eager",
                "literal",
                "string.templatelib",
                "typing"
            ],
        );
        assert!(
            inventory.obligations.is_empty(),
            "{:?}",
            inventory.obligations
        );

        let table = source.table();
        let mut evaluation = ModuleEvaluation::new(source.tree(), table, &policy);
        let init = scan_unit(
            source.tree(),
            table,
            &mut evaluation,
            &context,
            ScanUnit::Module,
            None,
        )
        .unwrap();
        assert_eq!(init.imports, ["eager"]);

        let tree = source.tree();
        let owner = tree
            .walk(Tree::ROOT)
            .into_iter()
            .find(|&node| matches!(tree.node(node), Node::FunctionDef { .. }))
            .unwrap();
        let activated = scan_unit(
            tree,
            table,
            &mut evaluation,
            &context,
            ScanUnit::Owner(owner),
            None,
        )
        .unwrap();
        assert_eq!(
            activated.imports,
            ["deferred", "literal", "typing", "string.templatelib"]
        );
    }

    #[test]
    fn lowering_inventory_keeps_provider_candidates_with_open_import_obligations() {
        use crate::closed_world::scan::LoweringImportRequirement;

        let source = ProgramSource::parse(
            "from pkg import *\n__package__ = None\nfrom .extra import named\n",
            TargetMinor::Py315,
        )
        .unwrap();
        let policy = UnitPolicy {
            target_minor: 15,
            ..premise_policy(&ANY_CALLBACK_WITHOUT_STORES)
        };
        let context = ModuleContext {
            module_name: Some("pkg.entry"),
            is_package: false,
        };
        let inventory =
            source.lowering_import_inventory(&context, &policy, &PolicyReadLog::default());
        assert_eq!(
            inventory.providers.into_iter().collect::<Vec<_>>(),
            ["pkg", "pkg.extra", "pkg.extra.named",]
        );
        assert!(inventory.obligations.iter().any(|obligation| {
            obligation.source.line == 1
                && obligation.requirement == LoweringImportRequirement::ReadStarExports
                && obligation.candidates == ["pkg"]
        }));
        assert!(inventory.obligations.iter().any(|obligation| {
            obligation.source.line == 3
                && obligation.requirement == LoweringImportRequirement::ResolveAtRuntime
                && obligation.candidates == ["pkg.extra", "pkg.extra.named"]
        }));
    }

    #[test]
    fn lowering_plan_fences_dormant_provider_appearance_and_ignores_unread_names() {
        let names = ["app", "pkg", "unrelated", "pkg.optional"];
        let sources = [
            "def dormant():\n    from pkg.optional import run\n",
            "",
            "",
            "",
        ]
        .map(|text| Arc::new(ProgramSource::parse(text, TargetMinor::Py312).unwrap()));
        let policy = premise_policy(&ANY_CALLBACK_WITHOUT_STORES);
        let modules = std::array::from_fn::<_, 4, _>(|i| ProgramModule {
            identity: SourceIdentity::Module(names[i]),
            source: &sources[i],
            context: ModuleContext {
                module_name: Some(names[i]),
                is_package: names[i] == "pkg",
            },
            policy: &policy,
            opaque_activation_sources: None,
        });
        let [app, package, unrelated, optional] = [10, 4, 2, 7].map(ModuleId);
        let slots = [app, package, unrelated, optional];
        let catalog = |count: usize| {
            ProgramCatalog::with_slots(slots[..count].iter().copied().zip(&modules[..count]))
                .unwrap()
        };
        let selected = BTreeMap::from([(app, BTreeSet::new()), (package, BTreeSet::new())]);
        let mut cache = ProgramScanCache::default();
        let before = cache.plan_lowering(&catalog(2), &selected).unwrap();
        assert_eq!(cache.lowering.evaluations, 2);
        assert!(before.open_imports().is_empty());
        assert_eq!(before.schedule().closure(app).unwrap(), [package, app]);
        assert!(before.catalog_reads_hold(&catalog(3)));
        assert!(!before.catalog_reads_hold(&catalog(4)));
        let after_unrelated = cache.plan_lowering(&catalog(3), &selected).unwrap();
        assert!(Arc::ptr_eq(&before, &after_unrelated));

        let after = cache.plan_lowering(&catalog(4), &selected).unwrap();
        assert!(!Arc::ptr_eq(&before, &after));
        assert_eq!(cache.lowering.evaluations, 2);
        assert_eq!(
            after.schedule().closure(app).unwrap(),
            [package, optional, app]
        );
        assert!(after.schedule().closure(optional).is_none());
        assert!(!after.catalog_reads_hold(&catalog(3)));

        let edited_source = Arc::new(
            ProgramSource::parse("def dormant():\n    import unrelated\n", TargetMinor::Py312)
                .unwrap(),
        );
        let edited_app = ProgramModule {
            identity: SourceIdentity::Module("app"),
            source: &edited_source,
            context: ModuleContext {
                module_name: Some("app"),
                is_package: false,
            },
            policy: &policy,
            opaque_activation_sources: None,
        };
        let edited =
            ProgramCatalog::with_slots([app, package, unrelated, optional].into_iter().zip([
                &edited_app,
                &modules[1],
                &modules[2],
                &modules[3],
            ]))
            .unwrap();
        let changed = cache.plan_lowering(&edited, &selected).unwrap();
        assert_eq!(cache.lowering.evaluations, 3);
        assert_eq!(changed.schedule().closure(app).unwrap(), [unrelated, app]);
        assert!(!Arc::ptr_eq(&after, &changed));

        let same_answer_source = Arc::new(
            ProgramSource::parse(
                "def dormant():\n    import unrelated\n    return 42\n",
                TargetMinor::Py312,
            )
            .unwrap(),
        );
        let same_answer_app = ProgramModule {
            source: &same_answer_source,
            ..edited_app
        };
        let same_answer =
            ProgramCatalog::with_slots([app, package, unrelated, optional].into_iter().zip([
                &same_answer_app,
                &modules[1],
                &modules[2],
                &modules[3],
            ]))
            .unwrap();
        let retained = cache.plan_lowering(&same_answer, &selected).unwrap();
        assert!(Arc::ptr_eq(&changed, &retained));
        assert_eq!(cache.lowering.evaluations, 4);

        // A mixed operand must observe provider arrival and withdrawal even
        // while the runtime obligation stays open. It must never activate it.
        for (text, star) in [
            (
                "import importlib\nname = '.optional' if flag else supplied()\nimportlib.import_module(name, 'pkg')\n",
                false,
            ),
            (
                "name = 'optional' if flag else supplied()\n__import__(name, globals(), level=1)\n",
                false,
            ),
            (
                "__import__('pkg.optional', fromlist=('*', external))\n",
                true,
            ),
            (
                "name = 'optional' if flag else supplied()\n__import__(name, globals(), None, ('*',), 1)\n",
                true,
            ),
        ] {
            let open_source = Arc::new(ProgramSource::parse(text, TargetMinor::Py312).unwrap());
            let open_app = ProgramModule {
                identity: SourceIdentity::Module("pkg.app"),
                context: ModuleContext {
                    module_name: Some("pkg.app"),
                    is_package: false,
                },
                source: &open_source,
                ..same_answer_app
            };
            let open_catalog = |count: usize| {
                ProgramCatalog::with_slots(slots[..count].iter().copied().zip([
                    &open_app,
                    &modules[1],
                    &modules[2],
                    &modules[3],
                ]))
                .unwrap()
            };
            for count in [3, 4, 3, 4] {
                let catalog = open_catalog(count);
                let plan = cache.plan_lowering(&catalog, &selected).unwrap();
                let fresh = ProgramScanCache::default()
                    .plan_lowering(&catalog, &selected)
                    .unwrap();
                assert_eq!(plan.dependencies, fresh.dependencies);
                assert_eq!(plan.open_imports(), fresh.open_imports());
                use crate::closed_world::scan::LoweringImportRequirement as Requirement;
                let obligations = &plan.open_imports()[&app];
                assert!(
                    obligations
                        .iter()
                        .any(|o| o.requirement == Requirement::ResolveAtRuntime
                            && o.candidates.is_empty()),
                    "{text}"
                );
                assert_eq!(
                    plan.dependencies[&app].contains(&optional),
                    count == 4,
                    "{text}"
                );
                assert_eq!(
                    obligations
                        .iter()
                        .find(|o| o.requirement == Requirement::ReadStarExports)
                        .map(|o| o.candidates.as_slice()),
                    star.then_some(&["pkg.optional".to_owned()][..]),
                    "{text}"
                );
                assert!(plan.schedule().closure(optional).is_none());
            }
        }
        assert_eq!(cache.lowering.evaluations, 8);
    }

    #[test]
    fn pending_provider_revision_cannot_advance_a_completed_lowering_plans_inputs() {
        let sources = ["", "def dormant():\n    import external\n"]
            .map(|text| Arc::new(ProgramSource::parse(text, TargetMinor::Py312).unwrap()));
        let policy = premise_policy(&ANY_CALLBACK_WITHOUT_STORES);
        let modules = sources.each_ref().map(|source| ProgramModule {
            identity: SourceIdentity::Module("app"),
            source,
            context: ModuleContext {
                module_name: Some("app"),
                is_package: false,
            },
            policy: &policy,
            opaque_activation_sources: None,
        });
        let app = ModuleId(0);
        let external = ModuleId(1);
        let entered = |index, resolved| {
            let catalog =
                ProgramCatalog::with_slots(std::iter::once((app, &modules[index]))).unwrap();
            if resolved {
                catalog
                    .with_leaves(std::iter::once((
                        external,
                        "external",
                        ProgramLeafKind::Namespace,
                    )))
                    .unwrap()
                    .with_provider_reads(BTreeMap::from([(
                        app,
                        BTreeMap::from([(
                            "external".into(),
                            SourceAdmission::Leaf(external, ProgramLeafKind::Namespace),
                        )]),
                    )]))
                    .unwrap()
                    .require_provider_reads()
            } else {
                catalog.require_provider_reads()
            }
        };
        let selected = BTreeMap::from([(app, BTreeSet::new())]);
        let mut cache = ProgramScanCache::default();
        let original = cache.plan_lowering(&entered(0, false), &selected).unwrap();
        assert!(original.dependencies[&app].is_empty());

        let pending = cache.plan_lowering(&entered(1, false), &selected).unwrap();
        assert!(pending.provider_queries[&app].contains("external"));
        let settled = cache.plan_lowering(&entered(1, true), &selected).unwrap();
        assert!(settled.provider_queries.is_empty());
        assert_eq!(settled.dependencies[&app], BTreeSet::from([external]));
        assert_eq!(settled.schedule().closure(app).unwrap(), [app, external]);

        let previous = cache.plan_lowering(&entered(0, false), &selected).unwrap();
        let pending = cache.plan_lowering(&entered(1, false), &selected).unwrap();
        assert!(pending.provider_queries[&app].contains("external"));
        let retry = cache.plan_lowering(&entered(0, false), &selected).unwrap();
        assert!(Arc::ptr_eq(&previous, &retry));
    }

    fn premise_policy(callback: &CallbackWritable) -> UnitPolicy<'_> {
        UnitPolicy {
            callback,
            canonical_imports: true,
            noncanonical_imports: &[],
            callback_member_writes: Default::default(),
            entry_invalid_members: Default::default(),
            normal_none_intrinsics: Default::default(),
            foreign_writes_builtins: false,
            target_minor: 12,
            target_sys_platform: None,
            entry: UnitEntry::MODULE,
            native_class_preparation: false,
            activation_arguments: &[],
            code_rebinding: CodeRebinding::Closed,
        }
    }

    #[test]
    fn callable_publication_reuses_the_solver_scopes_without_building_flow() {
        let source = ProgramSource::parse(
            "class Model:\n    def method(self):\n        return lambda: self\n",
            TargetMinor::from_minor(15).unwrap(),
        )
        .unwrap();

        let owners = source.callable_owners();
        assert_eq!(
            owners.iter().map(|(key, _)| key.kind).collect::<Vec<_>>(),
            [crate::SourceKind::FunctionDef, crate::SourceKind::Lambda],
        );
        assert!(source.table.get().is_none());
        assert!(owners.iter().all(|(key, _)| source.has_owner(*key)));
        assert!(Arc::ptr_eq(source.scopes(), &source.table().scopes));
    }

    #[test]
    fn code_name_layout_uses_scope_and_evaluation_order() {
        let source = ProgramSource::parse(
            concat!(
                "import os.path as path\n",
                "result = wrapper(path.sep)\n",
                "if flag:\n",
                "    from collections import Counter as CounterAlias\n",
                "class Model:\n",
                "    marker = wrap(Base.value)\n",
                "    def read(self, z):\n",
                "        q = derive(z)\n",
                "        return q.mark\n",
            ),
            TargetMinor::from_minor(15).unwrap(),
        )
        .unwrap();

        let module = source.code_name_layout(Tree::ROOT).unwrap();
        assert!(module.variables.is_empty());
        assert_eq!(
            module.names,
            [
                "os.path",
                "path",
                "wrapper",
                "sep",
                "result",
                "flag",
                "collections",
                "Counter",
                "CounterAlias",
                "Model",
            ]
        );
        let method = source.callable_owners()[0].1.unwrap();
        let method = source.code_name_layout(method).unwrap();
        assert_eq!(method.variables, ["self", "z", "q"]);
        assert_eq!(method.names, ["derive", "mark"]);
        assert!(source.table.get().is_none());
    }

    #[test]
    fn method_plans_keep_each_rebound_declaration_and_its_activation() {
        use crate::closed_world::scan::FunctionKind::{Async, Generator};
        let source = ProgramSource::parse(
            concat!(
                "def make():\n",
                "    class Item[T]:\n",
                "        @wrap\n",
                "        def same(self, /, *, marker=1):\n",
                "            yield __class__\n",
                "        async def same(self, value):\n",
                "            return value\n",
            ),
            TargetMinor::Py315,
        )
        .unwrap();
        let Node::Module { body } = source.tree.node(Tree::ROOT) else {
            unreachable!()
        };
        let maker = source.callable_definition(body[0]).unwrap();
        let class = source.class_statement(maker.statements[0]).unwrap();
        let [first, second] = class.statements else {
            unreachable!()
        };
        let generator = source.callable_definition(*first).unwrap();
        let asynchronous = source.callable_definition(*second).unwrap();
        assert_eq!(class.enclosing, maker.scope);
        assert_eq!(class.binding_storage, Storage::Fast);
        assert_eq!(generator.binding, Some(("same", Storage::ClassNamespace)));
        assert_eq!(generator.enclosing, asynchronous.enclosing);
        assert_ne!(generator.scope, asynchronous.scope);
        assert_ne!(generator.definition.owner, asynchronous.definition.owner);
        assert_eq!(generator.definition.kind, Generator);
        assert_eq!(asynchronous.definition.kind, Async);
        assert_eq!(generator.first_line, 3);
        assert_eq!(generator.qualname, "make.<locals>.Item.same");
        assert_eq!(generator.qualname, asynchronous.qualname);
        assert_eq!(generator.code.freevars, ["__class__"]);
        assert!(asynchronous.code.freevars.is_empty());
    }

    #[test]
    fn captured_parameters_precede_cell_only_locals_in_code_metadata() {
        let text = concat!(
            "def build(z, /, shared, *tail, key, **options):\n",
            "    zebra = z\n",
            "    alpha = shared\n",
            "    def use(): return z, shared, tail, key, options, zebra, alpha\n",
            "    return use\n",
        );
        for target in TargetMinor::ALL {
            let source = ProgramSource::parse(text, target).unwrap();
            let Node::Module { body } = source.tree.node(Tree::ROOT) else {
                unreachable!()
            };
            let build = source.callable_definition(body[0]).unwrap();
            assert_eq!(
                build.code.cellvars,
                ["z", "shared", "key", "tail", "options", "alpha", "zebra"],
                "{target:?}",
            );
        }
    }

    #[test]
    fn class_code_places_transitive_freevars_beside_live_namespace_bindings() {
        let source = ProgramSource::parse(
            concat!(
                "def build(shared, captured, changed):\n",
                "    class Inner:\n",
                "        value = captured\n",
                "        shared = 7\n",
                "        local = shared\n",
                "        nonlocal changed\n",
                "        changed = 4\n",
                "        def read(self): return shared\n",
            ),
            TargetMinor::Py315,
        )
        .unwrap();
        let Node::Module { body } = source.tree.node(Tree::ROOT) else {
            unreachable!()
        };
        let build = source.callable_definition(body[0]).unwrap();
        let class = source.class_statement(build.statements[0]).unwrap();
        assert_eq!(class.code.freevars, ["captured", "changed", "shared"]);
        assert!(class.code.names.contains(&"shared"));
        assert!(!class.code.names.contains(&"captured"));
        assert!(!class.code.names.contains(&"changed"));
    }

    #[test]
    fn class_statement_uses_the_enclosing_namespace_and_mangled_binding() {
        let source = ProgramSource::parse(
            concat!(
                "def build():\n",
                "    global Export\n",
                "    @decorate\n",
                "    class Export(Base):\n",
                "        class __Nested: pass\n",
                "    class Local: pass\n",
            ),
            TargetMinor::from_minor(15).unwrap(),
        )
        .unwrap();
        let Node::Module { body } = source.tree.node(Tree::ROOT) else {
            unreachable!()
        };
        let Node::FunctionDef { body: classes, .. } = source.tree.node(body[0]) else {
            unreachable!()
        };
        let exported = source.class_statement(classes[1]).unwrap();
        let local = source.class_statement(classes[2]).unwrap();
        let nested = source.class_statement(exported.statements[0]).unwrap();
        assert_eq!(exported.enclosing, local.enclosing);
        assert_eq!(exported.binding_storage, Storage::Global);
        assert_eq!(exported.first_line, 3);
        assert_eq!(exported.qualname, "Export");
        assert_eq!(local.qualname, "build.<locals>.Local");
        assert_eq!(nested.qualname, "Export.__Nested");
        assert_eq!(exported.source.line, 4);
        assert_eq!(local.binding_storage, Storage::Fast);
        assert_eq!(nested.binding_storage, Storage::ClassNamespace);
        assert_eq!(nested.binding, "_Export__Nested");
        assert_eq!(nested.name, "__Nested");
    }

    #[test]
    fn class_static_attributes_follow_compiled_units_and_store_forms() {
        for target in TargetMinor::ALL {
            let source = ProgramSource::parse(
                concat!(
                    "class Marker:\n",
                    "    self.suite = 1\n",
                    "    inlined = [0 for self.inline in ()]\n",
                    "    deferred = (0 for self.generator in ())\n",
                    "    annotation: (0 for self.compiled_annotation in ())\n",
                    "    (other): (0 for self.eager_annotation in ())\n",
                    "    def method(self) -> (0 for self.signature in ()):\n",
                    "        self.__private = 1\n",
                    "        self.augmented += 1\n",
                    "        self.annotation_only: int\n",
                    "        del self.deleted\n",
                    "        local: (0 for self.ignored_annotation in ())\n",
                    "        if False: self.unreachable = 1\n",
                    "        def nested(): self.nested = 1\n",
                    "        class Inner:\n",
                    "            self.inner_suite = 1\n",
                    "            def method(self): self.inner_method = 1\n",
                ),
                target,
            )
            .unwrap();
            let Node::Module { body } = source.tree().node(Tree::ROOT) else {
                unreachable!()
            };
            let plan = source.class_statement(body[0]).unwrap();
            let expected = match target.minor() {
                12 => &[][..],
                13 => &[
                    "__private",
                    "compiled_annotation",
                    "eager_annotation",
                    "generator",
                    "inner_suite",
                    "nested",
                    "signature",
                    "unreachable",
                ],
                _ => &[
                    "__private",
                    "compiled_annotation",
                    "generator",
                    "inner_suite",
                    "nested",
                    "signature",
                    "unreachable",
                ],
            };
            assert!(
                plan.static_attributes
                    .iter()
                    .map(Box::as_ref)
                    .eq(expected.iter().copied())
            );
        }
    }

    #[test]
    fn class_and_method_code_layout_use_the_same_symbol_table_cells() {
        for target in TargetMinor::ALL {
            let source = ProgramSource::parse(
                concat!(
                    "class Owner:\n",
                    "    if True:\n",
                    "        marker: int = 1\n",
                    "    def method(self, arg):\n",
                    "        capture = 2\n",
                    "        other = 3\n",
                    "        def callback(): return (arg, capture, __class__)\n",
                    "        return callback\n",
                ),
                target,
            )
            .unwrap();
            let Node::Module { body } = source.tree().node(Tree::ROOT) else {
                unreachable!();
            };
            let class = source.class_statement(body[0]).unwrap();
            let method = source.callable_definition(class.statements[1]).unwrap();
            if target.minor() >= 14 {
                assert_eq!(
                    class.code.cellvars,
                    ["__class__", "__classdict__", "__conditional_annotations__"],
                );
            } else {
                assert_eq!(class.code.cellvars, ["__class__"]);
            }
            assert_eq!(method.code.variables, ["self", "arg", "other", "callback"]);
            assert_eq!(method.code.cellvars, ["arg", "capture"]);
            assert_eq!(method.code.freevars, ["__class__"]);
        }
    }

    #[test]
    fn method_code_layout_retains_the_settled_class_capture() {
        for target in TargetMinor::ALL {
            let source = ProgramSource::parse(
                concat!(
                    "class Owner:\n",
                    "    def inherited(self): return super().read()\n",
                    "    def explicit(self): return (__class__, self.__class__)\n",
                    "    def local(self, __class__): return __class__\n",
                ),
                target,
            )
            .unwrap();
            let Node::Module { body } = source.tree.node(Tree::ROOT) else {
                unreachable!()
            };
            let Node::ClassDef { body: methods, .. } = source.tree.node(body[0]) else {
                unreachable!()
            };
            let inherited = source.code_name_layout(methods[0]).unwrap();
            assert_eq!(inherited.freevars, ["__class__"]);
            assert_eq!(inherited.names, ["super", "read"]);
            let explicit = source.code_name_layout(methods[1]).unwrap();
            assert_eq!(explicit.freevars, ["__class__"]);
            assert_eq!(explicit.names, ["__class__"]);
            let local = source.code_name_layout(methods[2]).unwrap();
            assert!(local.freevars.is_empty());
            assert!(local.names.is_empty());
        }
    }

    #[test]
    fn class_code_names_use_the_implicit_cpython_cells_of_the_target() {
        for target in TargetMinor::ALL {
            let source = ProgramSource::parse(
                "class Owner:\n    def method(self):\n        return __class__\n",
                target,
            )
            .unwrap();
            let crate::Node::Module { body } = source.tree.node(Tree::ROOT) else {
                unreachable!();
            };
            let layout = source.code_name_layout(body[0]).unwrap();
            let mut names = vec!["__name__", "__module__", "__qualname__"];
            if target.minor() >= 13 {
                names.push("__firstlineno__");
            }
            names.push("method");
            if target.minor() >= 13 {
                names.push("__static_attributes__");
            }
            if target.minor() >= 14 {
                names.push("__classdictcell__");
            }
            names.push("__classcell__");
            assert_eq!(layout.names, names);
            assert!(layout.class_cells.class);
            assert_eq!(layout.class_cells.namespace, target.minor() >= 14);
            assert!(!layout.class_cells.conditional_annotations);
            assert!(source.table.get().is_none());
        }
    }

    #[test]
    fn runtime_dependencies_follow_calls_through_bound_descriptors() {
        use molt_codegen_abi::RuntimeRoot;
        let closed = closed_callback().with_frame_locals_writer(false);
        let frame_writer = closed_callback().with_frame_locals_writer(true);
        let two_names = "for name in ('real', 'imag'): getattr(object(), name)()";
        for (callback, text, expected) in [
            (&frame_writer, two_names, true),
            (&frame_writer, "getattr(object(), 'real')()", false),
        ]
        .into_iter()
        .chain([
            ("print('hello')", false),
            // Every name of a closed set is selected, and no other.
            (two_names, false),
            (
                "for name in ['real', 'imag']: getattr(object(), name)()",
                false,
            ),
            (
                "for name in ('real', '__reduce__'): getattr(object(), name)()",
                true,
            ),
            // A changed list may hold any name.
            (
                "names = ['real']\nnames.append(input())\nfor name in names: getattr(object(), name)()",
                true,
            ),
            ("ref = object().__reduce__", false),
            // A name with a known part can exclude the object methods. The
            // right operand of `+` can answer with `__radd__`, so only a
            // format proves the part. A method has no member outside the
            // `__x__` names.
            (
                "def f(x, name): return getattr(x, f'do_{name}')()\nf(object(), input())",
                false,
            ),
            (
                "def f(x, name): return getattr(x, 'do_' + name)()\nf(object(), input())",
                true,
            ),
            (
                "def f(x, name): return getattr(x, f'__{name}')()\nf(object(), input())",
                true,
            ),
            (
                "def f(x, name): return getattr(x, name).run()\nf(object(), input())",
                false,
            ),
            (
                "def f(x, name): return getattr(x, name)\nf(object(), input()).run()",
                false,
            ),
            (
                "def f(x, name): return getattr(x, name)\nfor name, member in f(object(), input()).items(): member(object())",
                true,
            ),
            (
                "def f(x, name): return getattr(x, name).__call__()\nf(object(), input())",
                true,
            ),
            ("object().__reduce_ex__(2)", true),
            (
                "def f(obj): return obj.__reduce__()
f(object())",
                true,
            ),
            ("def f(obj): return obj.__reduce__()", false),
            (
                "ref = getattr(object(), '__reduce__')
ref()",
                true,
            ),
            (
                "def f(name): return getattr(object(), name)()\nf(input())",
                true,
            ),
            // A namespace read demands nothing until its value is called,
            // escapes, or is copied out of the flow.
            ("ref = vars(object)[input()]", false),
            ("for name in vars(object): print(name)", false),
            ("vars(object)['__init__'](object())", false),
            ("vars(object).get('__init__')(object())", false),
            ("vars(object)[input()](object())", true),
            ("object.__dict__.get('__reduce__')(object())", true),
            (
                "for name, member in object.__dict__.items(): member(object())",
                true,
            ),
            (
                "def f(space): return space[input()]
f(vars(object))(object())",
                true,
            ),
            ("dict(vars(object))[input()](object())", true),
            ("list(vars(object).values()).pop()(object())", true),
            (
                "def f(x): list(vars(x).values()).pop()(object())\nf(object)",
                true,
            ),
            ("{**vars(object)}[input()](object())", true),
            ("getattr(object.__dict__, input())(input())(object())", true),
            ("ref = object.__getattribute__(object(), input())", false),
            ("object.__getattribute__(object(), '__init__')()", false),
            ("object.__getattribute__(object(), input())()", true),
            ("object().__getattribute__('__reduce__')()", true),
            (
                "object.__getattribute__(object, '__dict__')[input()](object())",
                true,
            ),
            (
                "def f(get): return get(object(), input())
f(getattr)()",
                true,
            ),
        ].map(|(text, expected)| (&closed, text, expected)))
        {
            let policy = premise_policy(callback);
            let source =
                Arc::new(ProgramSource::parse(text, TargetMinor::from_minor(12).unwrap()).unwrap());
            let module = ProgramModule {
                identity: SourceIdentity::Module("app"),
                source: &source,
                context: ModuleContext {
                    module_name: Some("app"),
                    is_package: false,
                },
                policy: &policy,
                opaque_activation_sources: None,
            };
            let answer = ProgramScanCache::default()
                .discover_demands(&[module], &[ENTRY])
                .unwrap();
            assert_eq!(
                answer
                    .runtime_calls
                    .iter()
                    .any(|entry| entry.runtime_roots().contains(&RuntimeRoot::Copyreg)),
                expected,
                "{text}"
            );
        }
    }

    /// The fixture name of a text, whose caller passes its globals.
    const TEXT: &str = "<string>";

    /// A native import object runs a pinned module only in a program that such
    /// an object reaches.
    #[test]
    fn importer_dependencies_follow_the_native_import_objects() {
        use molt_codegen_abi::RuntimeRoot::{
            PrivateFrozenImportlib as Core, PrivateFrozenImportlibExternal as External, Zipimport,
        };
        let finders =
            |call: &str| format!("import sys\nfor finder in sys.meta_path: finder.{call}");
        let roots = |text: &str, evaluated: &[(&str, &str)]| {
            let answer = closed_demands(
                &[&[("app", text), ("other", "def f(): pass\n")], evaluated].concat(),
            );
            let mut roots: Vec<molt_codegen_abi::RuntimeRoot> = answer
                .runtime_calls
                .iter()
                .flat_map(|entry| entry.runtime_roots())
                .copied()
                .filter(|root| [Core, External, Zipimport].contains(root))
                .collect();
            roots.sort_by_key(|root| root.name());
            roots.dedup();
            roots
        };
        for (text, expected) in [
            (
                "def f(x): x.get_source('m')\nf(object())".to_owned(),
                vec![],
            ),
            (
                "def f(x, name): getattr(x, name)()\nf(object(), input())".to_owned(),
                vec![],
            ),
            (
                "import other\nother.f\ndef f(x): x.find_spec('m')\nf(object())".to_owned(),
                vec![],
            ),
            ("import sys\nsys.meta_path".to_owned(), vec![]),
            (finders("get_source('m')"), vec![Core]),
            (finders("find_distributions()"), vec![External]),
            (finders("find_spec('m')"), vec![External]),
            (
                "import sys\nsys.path_hooks[1]('.')".to_owned(),
                vec![External, Zipimport],
            ),
            ("__spec__.loader.get_source('m')".to_owned(), vec![Core]),
            (
                "globals()['__loader__'].get_source('m')".to_owned(),
                vec![Core],
            ),
            ("globals()[input()].get_source('m')".to_owned(), vec![Core]),
            (
                "for value in globals().values(): value.get_source('m')".to_owned(),
                vec![Core],
            ),
            (
                "import other\nmatch other:\n  case object(__spec__=s): s.loader.get_source('m')"
                    .to_owned(),
                vec![Core],
            ),
            ("globals().get('x').get_source('m')".to_owned(), vec![]),
            (
                "import other\ngetattr(other, input()).get_source('m')".to_owned(),
                vec![Core],
            ),
            (
                "import other\nm = [other, 1][len(input())]\ngetattr(m, input()).get_source('m')"
                    .to_owned(),
                vec![Core],
            ),
        ] {
            assert_eq!(roots(&text, &[]), expected, "{text}");
        }
        // The globals of a text hold the builtins under `__builtins__`.
        let held = concat!(
            "d = {}\n",
            "exec('x = 1', d)\n",
            "for value in d['__builtins__'].values():\n",
            "    if type(value) is type and value.__name__ == 'BuiltinImporter':\n",
            "        print(value.is_package('sys'))\n",
        );
        let evaluated = [(TEXT, "x = 1")];
        assert_eq!(roots(held, &evaluated), [Core]);
        assert_eq!(roots("d = {}\nexec('x = 1', d)", &evaluated), []);
    }

    fn closed_demands(texts: &[(&str, &str)]) -> DemandDiscovery {
        demands_with_activation(texts, None)
    }

    fn demands_with_activation(
        texts: &[(&str, &str)],
        opaque: Option<&[SourceKey]>,
    ) -> DemandDiscovery {
        let callback = closed_callback();
        let policy = premise_policy(&callback);
        let passed = UnitPolicy {
            entry: UnitEntry::PassedGlobals,
            ..premise_policy(&callback)
        };
        let sources: Vec<_> = texts
            .iter()
            .map(|&(_, text)| Arc::new(ProgramSource::parse(text, TargetMinor::Py312).unwrap()))
            .collect();
        let modules: Vec<_> = texts
            .iter()
            .zip(&sources)
            .map(|(&(name, _), source)| ProgramModule {
                identity: match name {
                    TEXT => SourceIdentity::Text(TextId {
                        mode: TextMode::Exec,
                        digest: [0; 32],
                    }),
                    name => SourceIdentity::Module(name),
                },
                source,
                context: ModuleContext {
                    module_name: Some(name),
                    is_package: false,
                },
                policy: if name == TEXT { &passed } else { &policy },
                opaque_activation_sources: opaque,
            })
            .collect();
        // The build admits each text as a root of its own.
        let evaluated = (1..texts.len())
            .filter(|&index| texts[index].0 == TEXT)
            .map(ModuleId);
        let roots: Vec<_> = std::iter::once(ENTRY).chain(evaluated).collect();
        ProgramScanCache::default()
            .discover_demands(&modules, &roots)
            .unwrap()
    }

    /// The caller of a text can call what the text makes or imports, and no
    /// scan shows the call. Without that demand these imports have no provider.
    #[test]
    fn the_caller_of_a_text_holds_every_function_it_binds() {
        let body = "from library import held\ndef own(): import first\n";
        let reached = |name| {
            let texts = [
                (name, body),
                (
                    "library",
                    "def held(): import second\ndef idle(): import third\n",
                ),
                ("first", ""),
                ("second", ""),
                ("third", ""),
            ];
            let graph = demands_with_activation(&texts, Some(&[]));
            [2, 3, 4].map(|id| graph.modules.contains_key(&ModuleId(id)))
        };
        assert_eq!(reached("entry"), [false, false, false]);
        assert_eq!(reached(TEXT), [true, true, false]);
    }

    /// The build evaluates a function only when the pinned library holds it.
    /// Every other site is a row with the cause of its refusal.
    #[test]
    fn only_a_library_function_gives_a_computed_text() {
        use crate::closed_world::evaluated_text::MissCause;
        use crate::closed_world::program_texts::{ProgramTexts, TextSource};
        use crate::closed_world::transfer::SourceOrigin;

        let entry = "from library import build\nbuild('1 + 1')\n";
        let library = concat!(
            "import builtins\n",
            "def build(text):\n",
            "    eval(text, {})\n",
            "later = lambda text: eval(text, {})\n",
            "eval(later, {})\n",
            "eval('2', {})\n",
            "alias = exec\n",
            "builtins.exec('3', {})\n",
        );
        let rows = |origin| {
            let callback = closed_callback();
            let policy = premise_policy(&callback);
            let held = UnitPolicy {
                entry: UnitEntry::Module {
                    imported_as: None,
                    origin,
                },
                ..premise_policy(&callback)
            };
            let sources = [entry, library]
                .map(|text| Arc::new(ProgramSource::parse(text, TargetMinor::Py312).unwrap()));
            let names = ["entry", "library"];
            let modules: [_; 2] = std::array::from_fn(|index| ProgramModule {
                identity: SourceIdentity::Module(names[index]),
                source: &sources[index],
                context: ModuleContext {
                    module_name: Some(names[index]),
                    is_package: false,
                },
                policy: [&policy, &held][index],
                opaque_activation_sources: None,
            });
            let demand = ProgramScanCache::default()
                .discover_demands(&modules, &[ENTRY])
                .unwrap();
            let mut texts = ProgramTexts::default();
            texts.extend(&demand, |id| TextSource {
                identity: modules[id.0].identity,
                origin: modules[id.0].policy.entry.origin(),
                source: modules[id.0].source,
            });
            texts
                .sites()
                .iter()
                .map(|((_, site), row)| {
                    let texts: Vec<_> = row.texts.iter().filter_map(|t| t.as_utf8()).collect();
                    let causes: Vec<_> = row.misses.iter().map(|(_, miss)| miss.cause).collect();
                    (site.line, texts.join(","), causes)
                })
                .collect::<Vec<_>>()
        };
        let row = |line, text: &str, causes: &[MissCause]| (line, text.to_owned(), causes.to_vec());
        let shared = [
            row(4, "", &[MissCause::Lambda]),
            row(5, "", &[MissCause::ModuleBody]),
            row(6, "2", &[]),
            row(7, "", &[MissCause::Indirect]),
            row(8, "", &[MissCause::Indirect]),
        ];
        let mut library = vec![row(3, "1 + 1", &[])];
        library.extend(shared.clone());
        assert_eq!(rows(SourceOrigin::PinnedLibrary), library);
        let mut program = vec![row(3, "", &[MissCause::ProgramFunction])];
        program.extend(shared);
        assert_eq!(rows(SourceOrigin::Program), program);
    }

    #[test]
    fn decorator_activation_follows_the_function_argument() {
        let texts = [
            (
                "entry",
                concat!(
                    "def hold(fn):\n",
                    "    import applied\n",
                    "    def later(): return fn()\n",
                    "    return later\n",
                    "def invoke(fn):\n",
                    "    fn()\n",
                    "    return fn\n",
                    "@hold\n",
                    "def unused(): import dormant\n",
                    "@invoke\n",
                    "def immediate(): import called\n",
                ),
            ),
            ("applied", ""),
            ("dormant", ""),
            ("called", ""),
        ];
        let graph = demands_with_activation(&texts, Some(&[]));
        assert!(graph.modules.contains_key(&ModuleId(1)));
        assert!(!graph.modules.contains_key(&ModuleId(2)));
        assert!(graph.modules.contains_key(&ModuleId(3)));
        assert!(closed_demands(&texts).modules.contains_key(&ModuleId(2)));
    }

    #[test]
    fn callback_exposure_joins_the_local_and_selected_module_function() {
        for (body, extra, enters) in [
            ("return arg", "", false),
            ("arg()", "", true),
            ("return arg", "    if flag: target = unknown()\n", true),
            ("return arg", "    if flag: backend = unknown()\n", true),
        ] {
            let text = format!(
                "import provider\nbackend = None\ndef install(value):\n    global backend\n    backend = value\ninstall(provider)\ndef run():\n    global backend\n    if backend is not None:\n        target = backend.consume\n    else:\n        def target(arg): return arg\n{extra}    def delayed(): import reached\n    target(delayed)\nrun()\n"
            );
            let names = ["entry", "provider", "reached"];
            let sources = [text, format!("def consume(arg): {body}\n"), String::new()]
                .map(|code| Arc::new(ProgramSource::parse(&code, TargetMinor::Py312).unwrap()));
            let callback = CallbackWritable::from_spelled_premise(
                &sources[0].table().names,
                Some(&[]),
                None,
                Some(&["backend".into()]),
            )
            .without_initializer_writes()
            .with_frame_locals_writer(false);
            let closed = closed_callback().with_frame_locals_writer(false);
            let policies = [premise_policy(&callback), premise_policy(&closed)];
            let modules: Vec<_> = names
                .iter()
                .zip(&sources)
                .enumerate()
                .map(|(index, (&name, source))| ProgramModule {
                    identity: SourceIdentity::Module(name),
                    source,
                    context: ModuleContext {
                        module_name: Some(name),
                        is_package: false,
                    },
                    policy: &policies[usize::from(index != 0)],
                    opaque_activation_sources: Some(&[]),
                })
                .collect();
            let graph = ProgramScanCache::default()
                .discover_demands(&modules, &[ENTRY])
                .unwrap();
            assert_eq!(
                graph.modules.contains_key(&ModuleId(2)),
                enters,
                "{body}, {extra:?}"
            );
        }
    }

    #[test]
    fn module_dictionary_stores_do_not_call_unrelated_exports() {
        for (operation, reads) in [
            ("provider.__dict__.update(flag=True)", false),
            ("provider.__dict__['flag'] = True", false),
            ("provider.__dict__[key]()", true),
            ("provider.__dict__.pop('run')()", true),
        ] {
            let text = format!("import provider\nkey = 'run'\n{operation}\n");
            let reached = closed_demands(&[
                ("entry", &text),
                ("provider", "def run(): import observed\n"),
                ("observed", ""),
            ]);
            assert_eq!(
                reached.modules.contains_key(&ModuleId(2)),
                reads,
                "{operation}"
            );
        }
    }

    #[test]
    fn class_construction_distinguishes_base_hooks_from_ordinary_methods() {
        let reached = closed_demands(&[
            (
                "entry",
                concat!(
                    "class Base:\n",
                    "    def __init_subclass__(cls): import hook\n",
                    "    def unused(self): import dormant\n",
                    "class Descriptor:\n",
                    "    def __set_name__(self, owner, name): import installed\n",
                    "class Child(Base):\n",
                    "    field = Descriptor()\n",
                ),
            ),
            ("hook", ""),
            ("dormant", ""),
            ("installed", ""),
        ]);
        assert!(reached.modules.contains_key(&ModuleId(1)));
        assert!(!reached.modules.contains_key(&ModuleId(2)));
        assert!(reached.modules.contains_key(&ModuleId(3)));
    }

    #[test]
    fn tuple_classinfo_requires_every_instance_check_to_be_plain() {
        for (info, escapes) in [
            ("(A, (B,))", false),
            ("(A, (Custom,))", true),
            ("(A, *unknown)", true),
        ] {
            let text = format!(
                "class A:\n    pass\nclass B(A):\n    pass\n\
                 class Meta(type):\n    def __instancecheck__(cls, obj): return obj()\n\
                 class Custom(metaclass=Meta):\n    pass\n\
                 def subject(): import observed\n\
                 def probe(unknown): return isinstance(subject, {info})\n\
                 probe((Custom,))\n"
            );
            let answer = closed_demands(&[("app", &text), ("observed", "")]);
            assert_eq!(answer.modules.contains_key(&ModuleId(1)), escapes, "{info}");
        }
    }

    /// `classmethod(X)` holds `X`. Only a call through the wrapper, a class
    /// subscription or an opaque holder runs what it holds.
    #[test]
    fn a_descriptor_runs_the_class_it_holds_only_when_it_is_called() {
        let callback = closed_callback();
        let policy = UnitPolicy {
            native_class_preparation: true,
            ..premise_policy(&callback)
        };
        let owner = "class Owner:\n    item = classmethod(Held)\n    plain = staticmethod(Held)\n    \
                     __class_getitem__ = classmethod(Held)\n";
        let method = "class Owner:\n    def __class_getitem__(cls, item): import observed\n";
        for (body, usage, runs) in [
            (owner, "Owner()", false),
            (owner, "class Sub(Owner):\n    pass\nSub()", false),
            (owner, "Owner[int]", true),
            (owner, "class Sub(Owner):\n    pass\nSub[int]", true),
            (owner, "Owner.item()", true),
            (owner, "Owner().plain()", true),
            (owner, "import opaque\nopaque.call(Owner)", true),
            (method, "Owner()", false),
            (method, "Owner[int]", true),
        ] {
            let text = format!(
                "class Held:\n    def __new__(cls, *args): import observed\n{body}{usage}\n"
            );
            let sources = [text.as_str(), ""].map(|text| {
                Arc::new(ProgramSource::parse(text, TargetMinor::from_minor(12).unwrap()).unwrap())
            });
            let modules = [("app", 0), ("observed", 1)].map(|(name, index)| ProgramModule {
                identity: SourceIdentity::Module(name),
                source: &sources[index],
                context: ModuleContext {
                    module_name: Some(name),
                    is_package: false,
                },
                policy: &policy,
                opaque_activation_sources: None,
            });
            let answer = ProgramScanCache::default()
                .discover_demands(&modules, &[ModuleId(0)])
                .unwrap();
            assert_eq!(answer.modules.contains_key(&ModuleId(1)), runs, "{usage}");
        }
    }

    /// A callback in a class body cannot reach the body's dictionary unless
    /// code writes a frame's locals or the body hands its namespace out.
    #[test]
    fn a_callback_reaches_a_class_namespace_only_through_its_frame() {
        for (minor, call, writer, runs) in [
            (15, "hook.run()", false, false),
            (15, "hook.run()", true, true),
            (15, "hook.run(locals())", false, true),
            (15, "hook.run(vars())", false, true),
            (12, "hook.run()", false, true),
        ] {
            let callback = closed_callback().with_frame_locals_writer(writer);
            let policy = UnitPolicy {
                native_class_preparation: true,
                target_minor: minor,
                ..premise_policy(&callback)
            };
            let text = format!(
                "import hook\nclass Owner:\n    {call}\n    def method(self): import observed\n"
            );
            let sources = [text.as_str(), ""].map(|text| {
                Arc::new(
                    ProgramSource::parse(text, TargetMinor::from_minor(minor).unwrap()).unwrap(),
                )
            });
            let modules = [("app", 0), ("observed", 1)].map(|(name, index)| ProgramModule {
                identity: SourceIdentity::Module(name),
                source: &sources[index],
                context: ModuleContext {
                    module_name: Some(name),
                    is_package: false,
                },
                policy: &policy,
                opaque_activation_sources: None,
            });
            let answer = ProgramScanCache::default()
                .discover_demands(&modules, &[ModuleId(0)])
                .unwrap();
            assert_eq!(
                answer.modules.contains_key(&ModuleId(1)),
                runs,
                "{minor} {call} {writer}"
            );
        }
    }

    #[test]
    fn indirect_star_follows_package_provider_arrival_and_withdrawal() {
        let callback = closed_callback();
        let policy = premise_policy(&callback);
        for (operands, expected) in [
            ("fromlist=('*',)", true),
            ("fromlist=('*', other)", true),
            ("globals(), locals(), ('*',), 0", true),
            ("globals(), fromlist=('*', other)", true),
            ("fromlist=()", false),
        ] {
            let entry =
                format!("def use(load):\n    return load('pkg', {operands})\nuse(__import__)\n");
            let sources = [entry.as_str(), "__all__ = ['child']\n", ""]
                .map(|text| Arc::new(ProgramSource::parse(text, TargetMinor::Py312).unwrap()));
            let modules =
                [("entry", 0), ("pkg", 1), ("pkg.child", 2)].map(|(name, i)| ProgramModule {
                    identity: SourceIdentity::Module(name),
                    source: &sources[i],
                    context: ModuleContext {
                        module_name: Some(name),
                        is_package: i == 1,
                    },
                    policy: &policy,
                    opaque_activation_sources: None,
                });
            let mut cache = ProgramScanCache::default();
            let mut open = None;
            let mut evaluation = OwnerEvaluationCache::default();
            for count in [1, 2, 3, 2, 3] {
                let catalog = ProgramCatalog::new(&modules[..count]).unwrap();
                let answer = cache
                    .settle_open(&mut open, &catalog, &[ENTRY], &mut evaluation, None)
                    .unwrap()
                    .discovery();
                assert_eq!(
                    answer,
                    ProgramScanCache::default()
                        .discover_demands(&modules[..count], &[ENTRY])
                        .unwrap()
                );
                assert_eq!(
                    answer.modules.contains_key(&ModuleId(1)),
                    count >= 2,
                    "{entry}"
                );
                assert_eq!(
                    answer.modules.contains_key(&ModuleId(2)),
                    count == 3 && expected,
                    "{entry}"
                );
            }
        }
    }

    #[test]
    fn registry_projections_follow_writes_across_star_cycles_and_edits() {
        let callback = closed_callback();
        let policy = premise_policy(&callback);
        let sources = [
            "import sys, replacement\nsys.modules[input()] = replacement\nfrom facade import run\nrun()\n",
            "import sys, replacement\nsys.modules['other'] = replacement\nfrom facade import run\nrun()\n",
            "from bridge import *\n",
            "from facade import *\ndef run(): import ordinary\n",
            "def run(): import redirected\n",
            "",
        ].map(|s| Arc::new(ProgramSource::parse(s, TargetMinor::Py312).unwrap()));
        let mut cache = ProgramScanCache::default();
        let mut open = None;
        let mut evaluation = OwnerEvaluationCache::default();
        for entry in [0, 1, 0] {
            let modules = [
                ("entry", entry),
                ("facade", 2),
                ("bridge", 3),
                ("replacement", 4),
                ("ordinary", 5),
                ("redirected", 5),
                ("sys", 5),
            ]
            .map(|(name, id)| ProgramModule {
                identity: SourceIdentity::Module(name),
                source: &sources[id],
                context: ModuleContext {
                    module_name: Some(name),
                    is_package: false,
                },
                policy: &policy,
                opaque_activation_sources: None,
            });
            // Admit the provider after subscribing the importer, then change
            // and restore the writer. The live solve must equal a fresh one.
            let partial = ProgramCatalog::new(&modules[..3]).unwrap();
            cache
                .settle_open(&mut open, &partial, &[ENTRY], &mut evaluation, None)
                .unwrap();
            let solves = cache.settled.solves;
            let catalog = ProgramCatalog::new(&modules).unwrap();
            let answer = cache
                .settle_open(&mut open, &catalog, &[ENTRY], &mut evaluation, None)
                .unwrap()
                .discovery();
            assert_eq!(cache.settled.solves, solves);
            assert_eq!(
                answer,
                ProgramScanCache::default()
                    .discover_demands(&modules, &[ENTRY])
                    .unwrap()
            );
            assert!(answer.modules.contains_key(&ModuleId(4)));
            assert_eq!(answer.modules.contains_key(&ModuleId(5)), entry == 0);
        }
    }

    #[test]
    fn program_demand_executes_reexported_string_calls_under_current_roots() {
        let target = TargetMinor::from_minor(12).unwrap();
        let definitions = [
            "from bridge import select\nselect('first')\n",
            "from bridge import select\nselect('second')\n",
            "from provider import select\n",
            "def select(name):\n    return __import__(name)\n",
            "",
            "",
            "from bridge import select\n",
        ];
        let sources = definitions.map(|text| Arc::new(ProgramSource::parse(text, target).unwrap()));
        let callback = closed_callback();
        let policy = premise_policy(&callback);
        let mut cache = ProgramScanCache::default();
        for (entry, roots, expected, new_scans) in [
            (0, vec![ModuleId(0)], Some(ModuleId(4)), 2),
            (0, vec![ModuleId(0)], Some(ModuleId(4)), 0),
            (0, vec![ModuleId(1)], Some(ModuleId(5)), 1),
            (6, vec![ModuleId(0)], None, 0),
            (0, vec![ModuleId(0)], Some(ModuleId(4)), 0),
        ] {
            let modules = [
                ("app", entry),
                ("other", 1),
                ("bridge", 2),
                ("provider", 3),
                ("first", 4),
                ("second", 5),
            ]
            .map(|(name, source)| ProgramModule {
                identity: SourceIdentity::Module(name),
                source: &sources[source],
                context: ModuleContext {
                    module_name: Some(name),
                    is_package: false,
                },
                policy: &policy,
                opaque_activation_sources: None,
            });
            let before = cache.demands.evaluations;
            let result = cache.discover_demands(&modules, &roots).unwrap();
            assert_eq!(cache.demands.evaluations - before, new_scans);
            assert_eq!(
                result,
                ProgramScanCache::default()
                    .discover_demands(&modules, &roots)
                    .unwrap()
            );
            for leaf in [ModuleId(4), ModuleId(5)] {
                assert_eq!(
                    result.modules.contains_key(&leaf),
                    expected == Some(leaf),
                    "{:?}",
                    result.modules[&ModuleId(3)].demanded
                );
            }
            if let Some(leaf) = expected {
                assert!(
                    result.modules[&ModuleId(3)]
                        .demanded
                        .keys()
                        .any(|k| k.arguments
                            == [(
                                0,
                                Box::from(if leaf == ModuleId(4) {
                                    "first"
                                } else {
                                    "second"
                                })
                            )])
                );
            }
        }
    }

    #[test]
    fn edit_reuses_reached_transfers_across_partial_catalogs_and_writer_changes() {
        let parse = |text| Arc::new(ProgramSource::parse(text, TargetMinor::Py312).unwrap());
        let provider = parse(
            "def load(name):\n    return __import__(name)\ndef inactive():\n    return unrelated_slot\n",
        );
        let effect = parse("");
        let callback = closed_callback();
        let narrow = premise_policy(&callback);
        // Only the dormant body reads this slot. An unrestricted writer
        // can also change the reached owner's import lookup.
        let slot = provider.table().names.find("unrelated_slot").unwrap();
        let unrelated = CallbackWritable::from_premise(Some(&[slot]), None, Some(&[]))
            .without_initializer_writes();
        let bounded = premise_policy(&unrelated);
        let wide = premise_policy(&ANY_CALLBACK_WITHOUT_STORES);
        let mut prior = ProviderSequence::default();
        for (text, reuse, reached) in [
            (
                "from provider import load\nload('first')\nprint(1)\n",
                false,
                true,
            ),
            (
                "from provider import load\nload('first')\nprint(1)\nprint(2)\n",
                true,
                true,
            ),
            ("from provider import load\nload('second')\n", false, false),
        ] {
            let entry = parse(text);
            let mut cache = ProgramScanCache::default();
            let mut evaluation = OwnerEvaluationCache::default();
            let mut sequence = ProviderSequence::start(&mut cache);
            for (count, policy, effect_reached) in [
                (1, &narrow, None),
                (3, &narrow, Some(reached)),
                (3, &bounded, Some(reached)),
                (3, &wide, None),
            ] {
                let modules = [
                    ("entry", &entry, &narrow),
                    ("provider", &provider, policy),
                    ("first", &effect, &narrow),
                ]
                .map(|(name, source, policy)| ProgramModule {
                    identity: SourceIdentity::Module(name),
                    source,
                    context: ModuleContext {
                        module_name: Some(name),
                        is_package: false,
                    },
                    policy,
                    opaque_activation_sources: Some(&[]),
                });
                let before = cache.demands.evaluations;
                let catalog = ProgramCatalog::new(&modules[..count]).unwrap();
                let action = sequence
                    .advance(&mut cache, &catalog, &[ENTRY], &mut evaluation, &prior)
                    .unwrap();
                let fresh = ProgramScanCache::default()
                    .settle(&catalog, &[ENTRY])
                    .unwrap();
                match action {
                    CatalogAction::Settled(answer) => {
                        assert!(fresh.pending_providers().next().is_none());
                        assert_eq!(answer.demand(), fresh.demand());
                    }
                    CatalogAction::Resolve(queries) => {
                        let row = |q: PendingProvider<'_>| {
                            (q.importer, q.name.to_owned(), q.reached_by_import)
                        };
                        assert!(
                            queries
                                .pending()
                                .map(row)
                                .eq(fresh.pending_providers().map(row))
                        );
                    }
                }
                let fresh = fresh.demand();
                if std::ptr::eq(policy, &bounded) {
                    assert_eq!(cache.demands.evaluations, before);
                }
                if let Some(reached) = effect_reached {
                    assert_eq!(fresh.modules.contains_key(&ModuleId(2)), reached);
                }
            }
            assert_eq!(cache.demands.evaluations == 0, reuse);
            assert_eq!(cache.settled.solves == 0, reuse);
            prior = sequence.finish(&mut cache);
        }
    }

    #[test]
    fn one_revision_propagates_an_import_sink_through_its_callers() {
        let texts = [
            ("entry", "from forwarding import run\nrun('first')\n"),
            (
                "sibling",
                "from forwarding import run\nrun(text='second')\n",
            ),
            (
                "forwarding",
                "from provider import load\ndef run(text):\n    return load(text)\n",
            ),
            ("provider", "def load(name):\n    return __import__(name)\n"),
            ("first", ""),
            ("second", ""),
        ];
        let revisions = texts
            .map(|(_, text)| Arc::new(ProgramSource::parse(text, TargetMinor::Py312).unwrap()));
        let callback = closed_callback();
        let policy = premise_policy(&callback);
        let modules = std::array::from_fn::<_, 6, _>(|i| ProgramModule {
            identity: SourceIdentity::Module(texts[i].0),
            source: &revisions[i],
            context: ModuleContext {
                module_name: Some(texts[i].0),
                is_package: false,
            },
            policy: &policy,
            opaque_activation_sources: None,
        });
        let catalog = ProgramCatalog::new(&modules).unwrap();
        let mut cache = ProgramScanCache::default();
        for (root, expected, evaluations) in [(0, 4, 4), (0, 4, 0), (1, 5, 2), (0, 4, 0)] {
            let old = cache.demands.evaluations;
            let solved = cache
                .discover_catalog_demands(&catalog, &[ModuleId(root)])
                .unwrap();
            assert_eq!(cache.demands.evaluations - old, evaluations);
            assert!(solved.modules.contains_key(&ModuleId(expected)));
            assert!(
                !solved
                    .modules
                    .contains_key(&ModuleId(if expected == 4 { 5 } else { 4 }))
            );
            for module in [ModuleId(2), ModuleId(3)] {
                assert!(
                    solved.modules[&module]
                        .demanded
                        .keys()
                        .any(|owner| owner.arguments == [(0, texts[expected].0.into())])
                );
            }
            assert_eq!(
                solved,
                ProgramScanCache::default()
                    .discover_catalog_demands(&catalog, &[ModuleId(root)])
                    .unwrap()
            );
        }
        let mut alternate_scope = premise_policy(&callback);
        alternate_scope.target_sys_platform = Some("win32");
        let mut mixed = modules;
        mixed[1].policy = &alternate_scope;
        assert_eq!(
            ProgramCatalog::new(&mixed).err(),
            Some(ProgramInputError::MixedTargets(ModuleId(1)))
        );
    }

    #[test]
    fn native_actual_to_formal_only_enters_the_callback_of_the_current_entry() {
        let texts = [
            (
                "entry",
                "from wrapper import invoke\ndef choose():\n    import first\ninvoke(choose)\n",
            ),
            (
                "sibling",
                "from wrapper import invoke\ndef choose():\n    import second\ninvoke(choose)\n",
            ),
            ("wrapper", "def invoke(action):\n    action()\n"),
            ("first", ""),
            ("second", ""),
        ];
        let sources = texts
            .map(|(_, text)| Arc::new(ProgramSource::parse(text, TargetMinor::Py312).unwrap()));
        let callback = closed_callback();
        let policy = premise_policy(&callback);
        let modules = std::array::from_fn::<_, 5, _>(|i| ProgramModule {
            identity: SourceIdentity::Module(texts[i].0),
            source: &sources[i],
            context: ModuleContext {
                module_name: Some(texts[i].0),
                is_package: false,
            },
            policy: &policy,
            opaque_activation_sources: None,
        });
        let catalog = ProgramCatalog::new(&modules).unwrap();
        let mut cache = ProgramScanCache::default();
        for (root, leaf, absent) in [(0, 3, 4), (1, 4, 3), (0, 3, 4)] {
            let graph = cache
                .discover_catalog_demands(&catalog, &[ModuleId(root)])
                .unwrap();
            assert!(graph.modules.contains_key(&ModuleId(leaf)));
            assert!(!graph.modules.contains_key(&ModuleId(absent)));
            assert!(
                graph.modules[&ModuleId(root)]
                    .demanded
                    .keys()
                    .any(|body| body.source.line == 2)
            );
            assert_eq!(
                graph,
                ProgramScanCache::default()
                    .discover_catalog_demands(&catalog, &[ModuleId(root)])
                    .unwrap()
            );
        }
    }

    #[test]
    fn settled_binary_outputs_share_only_current_source_and_catalog_observations() {
        let a = Arc::new(ProgramSource::parse("import optional\n", TargetMinor::Py312).unwrap());
        let unchanged = Arc::new(ProgramSource::parse("x = 1\n", TargetMinor::Py312).unwrap());
        let changed = Arc::new(ProgramSource::parse("x = 2\n", TargetMinor::Py312).unwrap());
        let cb = closed_callback();
        let policy = premise_policy(&cb);
        let input = |name: &'static str, source| ProgramModule {
            identity: SourceIdentity::Module(name),
            source,
            context: ModuleContext {
                module_name: Some(name),
                is_package: false,
            },
            policy: &policy,
            opaque_activation_sources: None,
        };
        let mut session = ProgramScanCache::default();
        let one = [input("a", &a), input("b", &unchanged)];
        let revision = ProgramCatalog::new(&one).unwrap();
        let a1 = session.settle(&revision, &[ModuleId(0)]).unwrap();
        let b1 = session.settle(&revision, &[ModuleId(1)]).unwrap();
        assert!(Arc::ptr_eq(
            &a1,
            &session
                .settle(&revision, &[ModuleId(0), ModuleId(0)])
                .unwrap()
        ));
        assert_eq!(
            a1.source(ModuleId(0)).unwrap().identity().module(),
            Some("a")
        );
        assert!(std::ptr::eq(
            a1.source(ModuleId(0)).unwrap().source(),
            Arc::as_ptr(&a)
        ));
        assert_eq!(
            a1.demand().modules[&ModuleId(0)]
                .initializer
                .candidates()
                .next(),
            Some(("optional", SourceAdmission::RequiresResolver))
        );
        let unrelated = [
            input("a", &a),
            input("b", &unchanged),
            input("unrelated", &unchanged),
        ];
        let revision = ProgramCatalog::new(&unrelated).unwrap();
        assert!(Arc::ptr_eq(
            &a1,
            &session.settle(&revision, &[ModuleId(0)]).unwrap()
        ));
        assert!(Arc::ptr_eq(
            &b1,
            &session.settle(&revision, &[ModuleId(1)]).unwrap()
        ));
        let edit = [input("a", &a), input("b", &changed)];
        let revision = ProgramCatalog::new(&edit).unwrap();
        assert!(Arc::ptr_eq(
            &a1,
            &session.settle(&revision, &[ModuleId(0)]).unwrap()
        ));
        assert!(!Arc::ptr_eq(
            &b1,
            &session.settle(&revision, &[ModuleId(1)]).unwrap()
        ));
        let three = [
            input("a", &a),
            input("b", &changed),
            input("optional", &unchanged),
        ];
        let revision = ProgramCatalog::new(&three).unwrap();
        let a2 = session.settle(&revision, &[ModuleId(0)]).unwrap();
        assert!(!Arc::ptr_eq(&a1, &a2));
        assert_eq!(
            a2.demand().modules[&ModuleId(0)]
                .initializer
                .candidates()
                .next(),
            Some(("optional", SourceAdmission::Admitted(ModuleId(2))))
        );
        let shadow = [
            input("a", &a),
            input("b", &changed),
            input("optional", &changed),
        ];
        let revision = ProgramCatalog::new(&shadow).unwrap();
        let shadowed = session.settle(&revision, &[ModuleId(0)]).unwrap();
        assert!(!Arc::ptr_eq(&a2, &shadowed));
        assert!(std::ptr::eq(
            shadowed.source(ModuleId(2)).unwrap().source(),
            Arc::as_ptr(&changed)
        ));
        assert_eq!(
            shadowed.demand(),
            &ProgramScanCache::default()
                .discover_catalog_demands(&revision, &[ModuleId(0)])
                .unwrap()
        );
        let reordered = [
            input("a", &a),
            input("optional", &changed),
            input("b", &changed),
        ];
        let revision = ProgramCatalog::new(&reordered).unwrap();
        let rebound = session.settle(&revision, &[ModuleId(0)]).unwrap();
        assert!(!Arc::ptr_eq(&shadowed, &rebound));
        assert_eq!(
            rebound.demand().modules[&ModuleId(0)]
                .initializer
                .candidates()
                .next(),
            Some(("optional", SourceAdmission::Admitted(ModuleId(1))))
        );
        let revision = ProgramCatalog::new(&one).unwrap();
        let restored = session.settle(&revision, &[ModuleId(0)]).unwrap();
        assert_eq!(a1.demand(), restored.demand());
        assert_eq!(
            restored.demand(),
            &ProgramScanCache::default()
                .discover_catalog_demands(&revision, &[ModuleId(0)])
                .unwrap()
        );
        assert_eq!(
            a2.source(ModuleId(2)).unwrap().identity().module(),
            Some("optional")
        );
        assert!(restored.source(ModuleId(2)).is_none());
    }

    #[test]
    fn settled_provider_replay_cuts_off_equal_owner_answers_and_withdraws_changed_effects() {
        let target = TargetMinor::Py312;
        let parse = |text| Arc::new(ProgramSource::parse(text, target).unwrap());
        let entry = parse("from bridge import dispatch\ndispatch()\n");
        let bridge = parse("from provider import dispatch\n");
        let effect = parse("");
        let original = parse("def dispatch():\n    if 1:\n        import effect\n    return 1\n");
        let equal = parse("def dispatch():\n    if 1:\n        import effect\n    return 2\n");
        let withdrawn = parse("def dispatch():\n    if 0:\n        import effect\n    return 2\n");
        let callback = closed_callback();
        let policy = premise_policy(&callback);
        let mut cache = ProgramScanCache::default();
        let mut previous: Option<Arc<SettledProgram>> = None;
        for (source, reached_effect, solves) in [
            (&original, true, 1),
            (&equal, true, 1),
            (&withdrawn, false, 2),
            (&original, true, 3),
        ] {
            let modules = [
                ("entry", &entry),
                ("bridge", &bridge),
                ("provider", source),
                ("effect", &effect),
            ]
            .map(|(name, source)| ProgramModule {
                identity: SourceIdentity::Module(name),
                source,
                context: ModuleContext {
                    module_name: Some(name),
                    is_package: false,
                },
                policy: &policy,
                opaque_activation_sources: None,
            });
            let catalog = ProgramCatalog::new(&modules).unwrap();
            let retained = cache.settle(&catalog, &[ENTRY]).unwrap();
            let fresh = ProgramScanCache::default()
                .discover_catalog_demands(&catalog, &[ENTRY])
                .unwrap();
            assert_eq!(retained.demand(), &fresh);
            assert_eq!(cache.settled.solves, solves);
            assert_eq!(
                retained.demand().modules.contains_key(&ModuleId(3)),
                reached_effect
            );
            assert!(!retained.demand().modules[&ModuleId(2)].demanded.is_empty());
            assert!(std::ptr::eq(
                retained.source(ModuleId(2)).unwrap().source(),
                Arc::as_ptr(source)
            ));
            if Arc::ptr_eq(source, &equal) {
                assert!(std::ptr::eq(
                    retained.demand(),
                    previous.as_ref().unwrap().demand()
                ));
            }
            previous = Some(retained);
        }
    }

    #[test]
    fn deferred_batch_uses_each_owners_arguments_and_checks_shape_and_revision() {
        let text = concat!(
            "def pick(*, dialect):\n",
            "    return __import__(dialect)\n",
            "class Group:\n",
            "    import class_dependency\n",
            "def fixed():\n",
            "    import fixed_dependency\n",
        );
        let revision = Arc::new(ProgramSource::parse(text, TargetMinor::Py312).unwrap());
        let owners: Vec<_> = revision
            .table()
            .scopes
            .scopes
            .iter()
            .skip(1)
            .map(|scope| revision.tree.source_key(scope.node))
            .collect();
        let callback = closed_callback();
        let policy = premise_policy(&callback);
        let module = ProgramModule {
            identity: SourceIdentity::Module("entry"),
            source: &revision,
            context: ModuleContext {
                module_name: None,
                is_package: false,
            },
            policy: &policy,
            opaque_activation_sources: None,
        };
        let query = |owner, arguments| OwnerQuery {
            owner,
            arguments,
            opaque_activation_sources: None,
        };
        let spark = [(0, Box::from("spark"))];
        let duck = [(0, Box::from("duckdb"))];
        let results = module
            .scan_owners(&[
                query(owners[0], &spark),
                query(owners[0], &[]),
                query(owners[2], &[]),
                query(owners[0], &duck),
                query(owners[2], &[]),
                query(owners[0], &[]),
            ])
            .unwrap();
        assert_eq!(results[0].imports, ["spark"]);
        assert!(results[1].imports.is_empty());
        assert_eq!(results[2].imports, ["fixed_dependency"]);
        assert_eq!(results[3].imports, ["duckdb"]);
        assert_eq!(results[4].imports, ["fixed_dependency"]);
        assert_eq!(results[1], results[5]);
        let invalid = [(1, Box::from("bad"))];
        assert_eq!(
            module.scan_owners(&[query(owners[0], &invalid)]),
            Err(OwnerQueryError::InvalidArgumentSlot {
                owner: owners[0],
                slot: 1
            })
        );
        assert_eq!(
            module.scan_owners(&[query(owners[1], &spark)]),
            Err(OwnerQueryError::UnsupportedOwner(owners[1]))
        );
        let stale = SourceKey {
            line: 100,
            ..owners[0]
        };
        assert_eq!(
            module.scan_owners(&[query(stale, &[])]),
            Err(OwnerQueryError::UnknownOwner(stale))
        );
        assert!(matches!(
            ProgramSource::parse("def f():\n    nonlocal missing\n", TargetMinor::Py312),
            Err(ProgramSourceRefusal::SymbolTable(_))
        ));
    }

    #[test]
    fn resident_queries_release_withdrawn_revisions_and_refuse_a_mismatched_target() {
        let callback = closed_callback();
        let mut policy = premise_policy(&callback);
        let mut cache = ProgramScanCache::default();
        let revision =
            Arc::new(ProgramSource::parse("import old_provider\n", TargetMinor::Py312).unwrap());
        let observer = Arc::downgrade(&revision);
        let run = |cache: &mut ProgramScanCache,
                   revision: &Arc<ProgramSource>,
                   policy: &UnitPolicy<'_>| {
            let name = String::from("entry");
            let modules = [ProgramModule {
                identity: SourceIdentity::Module(&name),
                source: revision,
                context: ModuleContext {
                    module_name: Some(&name),
                    is_package: false,
                },
                policy,
                opaque_activation_sources: None,
            }];
            cache.discover(&modules, &[ENTRY])
        };
        assert_eq!(
            run(&mut cache, &revision, &policy).unwrap()[&ENTRY]
                .initializer
                .scan()
                .imports,
            ["old_provider"]
        );
        assert_eq!(
            run(&mut cache, &revision, &policy).unwrap()[&ENTRY]
                .initializer
                .scan()
                .imports,
            ["old_provider"]
        );
        assert_eq!(cache.evaluations, 1);
        drop(revision);
        assert!(observer.upgrade().is_none());

        let replacement =
            Arc::new(ProgramSource::parse("import new_provider\n", TargetMinor::Py314).unwrap());
        assert_eq!(
            run(&mut cache, &replacement, &policy).unwrap_err(),
            ProgramInputError::TargetMismatch {
                module: ENTRY,
                source: TargetMinor::Py314,
                policy_minor: 12
            },
        );
        assert_eq!(cache.evaluations, 1);
        policy.target_minor = 14;
        assert_eq!(
            run(&mut cache, &replacement, &policy).unwrap()[&ENTRY]
                .initializer
                .scan()
                .imports,
            ["new_provider"]
        );
        assert!(cache.discover(&[], &[]).unwrap().is_empty());
        assert!(cache.modules.is_empty());
    }

    #[test]
    fn cached_locals_requalify_uninterned_provider_members() {
        use crate::symbol::LocalSymbol;

        let source = [
            ("entry", "from provider import missing\nmissing()\n"),
            ("provider", "pass\n"),
        ];
        let target = TargetMinor::from_minor(12).unwrap();
        let revisions =
            source.map(|(_, text)| Arc::new(ProgramSource::parse(text, target).unwrap()));
        assert!(
            revisions[1]
                .table()
                .names
                .find(&Box::<str>::from("missing"))
                .is_none()
        );
        let names: Vec<_> = (0..revisions[1].table().names.len())
            .map(|index| LocalSymbol::from_index(u32::try_from(index).unwrap()))
            .collect();
        let whole = closed_callback();
        let view = CallbackWritable::from_premise(Some(&[]), Some(&names), Some(&[]))
            .without_initializer_writes();
        assert!(
            names
                .iter()
                .all(|&name| whole.admits(name) == view.admits(name))
        );

        let replacement = Arc::new(ProgramSource::parse(source[1].1, target).unwrap());
        let mut cache = ProgramScanCache::default();
        for callback in [&whole, &view, &whole] {
            let policies = [premise_policy(&whole), premise_policy(callback)];
            let modules = [0, 1].map(|index| ProgramModule {
                identity: SourceIdentity::Module(source[index].0),
                source: &revisions[index],
                context: ModuleContext {
                    module_name: Some(source[index].0),
                    is_package: false,
                },
                policy: &policies[index],
                opaque_activation_sources: None,
            });
            let cached = cache.discover(&modules, &[ENTRY]).unwrap();
            assert_eq!(cached, discover_program(&modules, &[ENTRY]).unwrap());
            assert_eq!(cache.evaluations, 2);
        }
        // Same admitted sources, new catalog indices: never cache an
        // admission or a ModuleId with the unit's source-owned facts.
        let policy = premise_policy(&whole);
        for (provider, evaluations) in [(&revisions[1], 2), (&replacement, 3)] {
            let mut modules = [1, 0].map(|index| ProgramModule {
                identity: SourceIdentity::Module(source[index].0),
                source: &revisions[index],
                context: ModuleContext {
                    module_name: Some(source[index].0),
                    is_package: false,
                },
                policy: &policy,
                opaque_activation_sources: None,
            });
            modules[0].source = provider;
            let entry = ModuleId(1);
            let cached = cache.discover(&modules, &[entry]).unwrap();
            assert_eq!(cached, discover_program(&modules, &[entry]).unwrap());
            assert_eq!(cache.evaluations, evaluations);
        }
    }

    #[test]
    fn selected_intrinsic_normal_result_preserves_handler_and_requalifies_on_profile_change() {
        use molt_python_identity::{IdentityMask, PythonIdentity};

        let text = concat!(
            "import neutral\n",
            "from _intrinsics import require_intrinsic\n",
            "probe = require_intrinsic('molt_importlib_zip_archive_path')\n",
            "try:\n",
            "    if probe('example.zip') is not None:\n",
            "        import archive_provider\n",
            "except Exception:\n",
            "    import handled_provider\n",
        );
        let revision = Arc::new(ProgramSource::parse(text, TargetMinor::Py312).unwrap());
        let neutral = Arc::new(ProgramSource::parse("value = 1\n", TargetMinor::Py312).unwrap());
        let callback = closed_callback();
        let mut cache = ProgramScanCache::default();
        for (mask, archive, evaluations) in [
            (IdentityMask::EMPTY, true, 2),
            (
                PythonIdentity::INTRINSIC_IMPORTLIB_ZIP_ARCHIVE_PATH.mask(),
                false,
                3,
            ),
            (IdentityMask::EMPTY, true, 3),
        ] {
            let mut policy = premise_policy(&callback);
            policy.normal_none_intrinsics = mask;
            let modules = [
                ProgramModule {
                    identity: SourceIdentity::Module("entry"),
                    source: &revision,
                    context: ModuleContext {
                        module_name: Some("entry"),
                        is_package: false,
                    },
                    policy: &policy,
                    opaque_activation_sources: None,
                },
                ProgramModule {
                    identity: SourceIdentity::Module("neutral"),
                    source: &neutral,
                    context: ModuleContext {
                        module_name: Some("neutral"),
                        is_package: false,
                    },
                    policy: &policy,
                    opaque_activation_sources: None,
                },
            ];
            let catalog = ProgramCatalog::new(&modules).unwrap();
            let retained = cache.settle(&catalog, &[ENTRY]).unwrap();
            let fresh = ProgramScanCache::default()
                .settle(&catalog, &[ENTRY])
                .unwrap();
            assert_eq!(retained.demand(), fresh.demand());
            assert_eq!(cache.evaluations, evaluations);
            let imports = &retained.demand().modules[&ENTRY].initializer.scan.imports;
            assert_eq!(
                imports.iter().any(|name| name == "archive_provider"),
                archive
            );
            assert!(imports.iter().any(|name| name == "handled_provider"));
        }
    }

    #[test]
    fn cached_scans_reject_changed_consumed_callback_reads() {
        let revision = Arc::new(
            ProgramSource::parse(
                "__spec__\ncallback()\nfrom . import x\n",
                TargetMinor::Py312,
            )
            .unwrap(),
        );
        let table = revision.table();
        let spec = table.names.find("__spec__").unwrap();
        let whole = closed_callback();
        let changed = CallbackWritable::from_premise(Some(&[spec]), None, Some(&[]))
            .without_initializer_writes();
        let mut cache = ProgramScanCache::default();
        for (callback, evaluations, runtime) in [
            (&whole, 1, false),
            (&whole, 1, false),
            (&changed, 2, true),
            (&changed, 2, true),
        ] {
            let policy = premise_policy(callback);
            let modules = [ProgramModule {
                identity: SourceIdentity::Module("p.m"),
                source: &revision,
                context: ModuleContext {
                    module_name: Some("p.m"),
                    is_package: false,
                },
                policy: &policy,
                opaque_activation_sources: None,
            }];
            let cached = cache.discover(&modules, &[ENTRY]).unwrap();
            assert_eq!(cached, discover_program(&modules, &[ENTRY]).unwrap());
            assert_eq!(cache.evaluations, evaluations);
            let [site] = cached[&ENTRY].initializer.scan().sites.as_slice() else {
                panic!("expected one relative import");
            };
            assert_eq!(site.plan.requires_runtime_execution, runtime);
        }
    }

    #[test]
    fn cached_exports_distinguish_foreign_and_own_writes() {
        use crate::closed_world::scan::{ExportUncertainty, SourceAllExports};

        let source =
            "def change():\n    global __all__\n    __all__ = ['other']\n__all__ = ['entry']\n";
        let revision = Arc::new(ProgramSource::parse(source, TargetMinor::Py312).unwrap());
        let table = revision.table();
        let export = table.names.find("__all__").unwrap();
        let own = CallbackWritable::from_premise(Some(&[]), None, Some(&[export]))
            .without_initializer_writes();
        let foreign = CallbackWritable::from_premise(Some(&[export]), None, Some(&[export]))
            .without_initializer_writes();
        assert_eq!(own.admits(export), foreign.admits(export));
        let known = SourceAllExports::Known([Box::<str>::from("entry")].into());
        let unknown = SourceAllExports::Unknown(ExportUncertainty::ForeignWrite);

        let mut cache = ProgramScanCache::default();
        for (callback, expected, evaluations) in [
            (&own, &known, 1),
            (&own, &known, 1),
            (&foreign, &unknown, 2),
            (&foreign, &unknown, 2),
            (&own, &known, 2),
        ] {
            let policy = premise_policy(callback);
            let modules = [ProgramModule {
                identity: SourceIdentity::Module("provider"),
                source: &revision,
                context: ModuleContext {
                    module_name: Some("provider"),
                    is_package: false,
                },
                policy: &policy,
                opaque_activation_sources: None,
            }];
            let cached = cache.discover(&modules, &[ENTRY]).unwrap();
            assert_eq!(cached, discover_program(&modules, &[ENTRY]).unwrap());
            assert_eq!(&cached[&ENTRY].initializer.scan().all_exports, expected);
            assert_eq!(cache.evaluations, evaluations);
        }
    }

    #[test]
    fn captured_import_uses_the_binding_at_call_time() {
        let source = "target = 'early'\ndef activate():\n    __import__(target)\ntarget = 'actual'\nactivate()\ntarget = 'late'\n";
        let reached = run_program_fixture_with_callback(
            &[
                ("entry", source),
                ("early", ""),
                ("actual", ""),
                ("late", ""),
            ],
            &[ENTRY],
            &[],
            &CallbackWritable::ALL,
        )
        .unwrap();
        assert_eq!(
            reached.keys().copied().collect::<Vec<_>>(),
            [ENTRY, ModuleId(2)]
        );
        let module = &reached[&ENTRY];
        let [call] = module.initializer.scan().local_calls.as_slice() else {
            panic!("expected one exact local call");
        };
        assert!(module.owners.is_empty());
        let activation = &module.contextual_calls[&call.site];
        assert_eq!(activation.definition, call.definition);
        assert_eq!(
            activation.unit.candidates().collect::<Vec<_>>(),
            [("actual", SourceAdmission::Admitted(ModuleId(2)))]
        );
        let [site] = activation.unit.scan().sites.as_slice() else {
            panic!("expected one import site");
        };
        assert_eq!(site.request.as_ref().unwrap().name, "actual");
        assert!(activation.unit.scan().partitions.is_empty());
    }

    #[test]
    fn open_capture_or_reentrant_importer_keeps_a_runtime_site() {
        for (source, callback) in [
            (
                "target = acquire()\ndef activate():\n    __import__(target)\nactivate()\n",
                closed_callback(),
            ),
            (
                "target = 'candidate'\ndef activate():\n    callback()\n    __import__(target)\nactivate()\n",
                CallbackWritable::ALL.clone(),
            ),
        ] {
            let reached = run_program_fixture_with_callback(
                &[("entry", source), ("candidate", "")],
                &[ENTRY],
                &[],
                &callback,
            )
            .unwrap();
            assert_eq!(reached.keys().copied().collect::<Vec<_>>(), [ENTRY]);
            let module = &reached[&ENTRY];
            let [call] = module.initializer.scan().local_calls.as_slice() else {
                panic!("expected one exact initializer edge");
            };
            let [site] = module.contextual_calls[&call.site]
                .unit
                .scan()
                .sites
                .as_slice()
            else {
                panic!("expected the unresolved import site");
            };
            assert!(site.request.is_none());
            assert!(site.plan.requires_runtime && site.plan.requires_runtime_execution);
        }
    }

    #[test]
    fn a_keyword_writer_selects_only_its_bound_positional_source_unless_packed() {
        let target = TargetMinor::from_minor(15).unwrap();
        let sources = [
            concat!(
                "from helper import relay\n",
                "relay(relay, relay)\n",
                "relay(*input())\n",
                // Same arity, but only the second keyword double-binds a slot.
                "relay(relay, right=relay)\n",
                "relay(relay, left=relay)\n",
                // Same binding as line 2. Both sites must reach the writer.
                "relay(None, input())\n",
            ),
            "def put(*, dst): dst.value = 1\ndef relay(left, right): put(dst=right)\n",
        ]
        .map(|text| Arc::new(ProgramSource::parse(text, target).unwrap()));
        let callback = closed_callback();
        let policy = UnitPolicy {
            target_minor: target.minor(),
            ..premise_policy(&callback)
        };
        let modules = [("app", 0), ("helper", 1)].map(|(name, index)| ProgramModule {
            identity: SourceIdentity::Module(name),
            source: &sources[index],
            context: ModuleContext {
                module_name: Some(name),
                is_package: false,
            },
            policy: &policy,
            opaque_activation_sources: None,
        });
        let result = ProgramScanCache::default()
            .discover_demands(&modules, &[ModuleId(0)])
            .unwrap();
        assert!(
            result
                .member_write_operands
                .iter()
                .any(|((module, site, position), keys)| {
                    *module == ModuleId(0)
                        && site.line == 2
                        && *position == 1
                        && *keys == BTreeSet::from([Some("value".into())])
                })
        );
        let selected = result
            .member_write_operands
            .keys()
            .filter(|(module, _, _)| *module == ModuleId(0))
            .map(|(_, site, position)| (site.line, *position))
            .collect::<BTreeSet<_>>();
        assert_eq!(
            selected,
            BTreeSet::from([(2, 1), (3, 0), (5, 0), (5, 1), (6, 1)])
        );
    }

    #[test]
    fn mapping_store_keeps_the_namespace_owner_through_two_calls() {
        let target = TargetMinor::from_minor(15).unwrap();
        let sources = [
            concat!(
                "from helper import relay\n",
                "def owner(): return 0\n",
                "def update(key):\n",
                "    relay(getattr(owner, key))\n",
                "relay(globals())\n",
                "update(input())\n",
            ),
            "def put(d): d['len'] = None\ndef relay(d): put(d)\n",
        ]
        .map(|text| Arc::new(ProgramSource::parse(text, target).unwrap()));
        let callback = closed_callback();
        let policy = UnitPolicy {
            target_minor: target.minor(),
            ..premise_policy(&callback)
        };
        let modules = [("app", 0), ("helper", 1)].map(|(name, index)| ProgramModule {
            identity: SourceIdentity::Module(name),
            source: &sources[index],
            context: ModuleContext {
                module_name: Some(name),
                is_package: false,
            },
            policy: &policy,
            opaque_activation_sources: None,
        });
        let result = ProgramScanCache::default()
            .discover_demands(&modules, &[ModuleId(0)])
            .unwrap();
        let targets = result
            .mapping_writes
            .iter()
            .filter(|w| {
                w.writer == ModuleId(1)
                    && w.site.line == 1
                    && w.key
                        .as_ref()
                        .is_some_and(|key| key.names.iter().map(|name| &**name).eq(["len"]))
            })
            .map(|w| (w.target, w.acquisition.0, w.acquisition.1.line, w.exposure))
            .collect::<BTreeSet<_>>();
        assert_eq!(
            targets,
            BTreeSet::from([
                (MappingOwner::Globals(ModuleId(0)), ModuleId(0), 5, None),
                (MappingOwner::Builtins, ModuleId(0), 4, None)
            ])
        );
    }

    /// SQLGlot's dialect loading: a literal reaches `import_module` only
    /// through calls dispatched by member name, a `classmethod` read through
    /// a class, and `classmethod`s of a metaclass whose namespace facts
    /// cannot name their members.
    #[test]
    fn member_dispatch_carries_a_literal_to_a_metaclass_import() {
        let target = TargetMinor::from_minor(12).unwrap();
        let dialect = concat!(
            "import importlib\n",
            "NAMES = ['spark', 'duckdb', 'sqlite']\n",
            "class _Dialect(type):\n",
            "    @classmethod\n",
            "    def _try_load(cls, key):\n",
            "        if key in NAMES:\n",
            "            importlib.import_module(f'plugins.{key}')\n",
            "    @classmethod\n",
            "    def get(cls, key):\n",
            "        cls._try_load(key)\n",
            "class Dialect(metaclass=_Dialect):\n",
            "    @classmethod\n",
            "    def get_or_raise(cls, dialect):\n",
            "        name, *settings = dialect.split(',')\n",
            "        return cls.get(name.strip())\n",
            "class Expression:\n",
            "    def sql(self, dialect=None):\n",
            "        return Dialect.get_or_raise(dialect)\n",
            "def build():\n",
            "    return Expression()\n",
        );
        let texts = [
            "from dialect import build\nbuild().sql(dialect=' spark ,opts')\nbuild().sql('sqlite')\n",
            dialect,
            "",
            "",
            "",
            "",
        ];
        let sources = texts.map(|text| Arc::new(ProgramSource::parse(text, target).unwrap()));
        let callback = closed_callback();
        let policy = premise_policy(&callback);
        let modules = [
            ("app", 0),
            ("dialect", 1),
            ("plugins", 2),
            ("plugins.spark", 3),
            ("plugins.duckdb", 4),
            ("plugins.sqlite", 5),
        ]
        .map(|(name, index)| ProgramModule {
            identity: SourceIdentity::Module(name),
            source: &sources[index],
            context: ModuleContext {
                module_name: Some(name),
                is_package: name == "plugins",
            },
            policy: &policy,
            opaque_activation_sources: None,
        });
        let result = ProgramScanCache::default()
            .discover_demands(&modules, &[ModuleId(0)])
            .unwrap();
        assert!(result.modules.contains_key(&ModuleId(3)));
        assert!(!result.modules.contains_key(&ModuleId(4)));
        assert!(result.modules.contains_key(&ModuleId(5)));
    }

    #[test]
    fn relative_import_retains_runtime_package_resolution() {
        let source = "target = 'captured'\ndef activate():\n    from . import sibling\n    return target\nactivate()\n";
        let reached = run_program_fixture_with_callback(
            &[("package.entry", source), ("package.sibling", "")],
            &[ENTRY],
            &[],
            &closed_callback(),
        )
        .unwrap();
        // The lexical package's sibling enters as a witness of the run-time
        // resolution.
        assert_eq!(
            reached.keys().copied().collect::<Vec<_>>(),
            [ENTRY, ModuleId(1)]
        );
        let activation = reached[&ENTRY].contextual_calls.values().next().unwrap();
        let [site] = activation.unit.scan().sites.as_slice() else {
            panic!("expected the relative statement site");
        };
        assert_eq!(site.request.as_ref().unwrap().level, 1);
        assert_eq!(site.plan.errors, [ImportError::UnknownPackage]);
        assert!(site.plan.requires_runtime);
    }

    #[test]
    fn import_module_resolves_from_its_explicit_package() {
        for (call, expected, errors, runtime) in [
            (
                "'.sibling', 'package'",
                Some("package.sibling"),
                &[][..],
                false,
            ),
            (
                "'..sibling', 'package.nested'",
                Some("package.sibling"),
                &[][..],
                false,
            ),
            ("'.', 'package'", Some("package"), &[][..], false),
            (
                "'package.sibling', None",
                Some("package.sibling"),
                &[][..],
                false,
            ),
            (
                "'..sibling', 'package'",
                None,
                &[ImportError::BeyondTop][..],
                false,
            ),
            ("'.sibling', ''", None, &[ImportError::NoParent][..], false),
            (
                "'.sibling', 7",
                None,
                &[ImportError::InvalidPackage][..],
                false,
            ),
            (
                "'.sibling', external",
                None,
                &[ImportError::UnknownPackage][..],
                true,
            ),
        ] {
            let source =
                format!("from importlib import import_module\nresult = import_module({call})\n");
            let reached = run_program_fixture_with_callback(
                &[
                    ("entry", &source),
                    ("importlib", ""),
                    ("package", ""),
                    ("package.sibling", ""),
                    ("package.nested", ""),
                ],
                &[ENTRY],
                &[],
                &closed_callback(),
            )
            .unwrap();
            let scan = reached[&ENTRY].initializer.scan();
            let site = scan
                .sites
                .iter()
                .find(|site| site.source.line == 2)
                .unwrap();
            let expected: Vec<_> = expected.into_iter().collect();
            assert_eq!(site.plan.modules, expected, "{call}");
            assert_eq!(site.plan.errors, errors, "{call}");
            assert_eq!(site.plan.requires_runtime, runtime, "{call}");
            assert_eq!(
                scan.imports
                    .iter()
                    .map(String::as_str)
                    .filter(|name| name.starts_with("package"))
                    .collect::<Vec<_>>(),
                expected,
                "{call}"
            );
            assert_eq!(
                reached.contains_key(&ModuleId(3)),
                expected.contains(&"package.sibling"),
                "{call}"
            );
            assert!(!reached.contains_key(&ModuleId(4)), "{call}");
        }
    }

    #[test]
    fn initializer_never_specializes_across_unmodeled_callbacks() {
        for source in [
            // A truth conversion can rebind the initializer callee.
            "def activate():\n    import stale\nif flag:\n    activate()\n",
            // The discarded Boolean operation may dispatch `flag.__bool__`.
            "def activate():\n    import stale\nnot flag\nactivate()\n",
            // Dropping the named binding can run the displaced object's finalizer.
            "victim = acquire()\ndef activate():\n    import stale\ndel victim\nactivate()\n",
            // A callback may install a shadowed value before the def's store.
            "import callback\ndef activate():\n    import stale\nactivate()\n",
            // The clobber on the exceptional edge may change the callee.
            // Both normal truth outcomes break. A raising truth callback
            // reaches the handler directly from the branch.
            "while True:\n    def activate():\n        import stale\n    try:\n        if flag:\n            break\n        else:\n            break\n        break\n    except:\n        activate()\n        break\n",
            "def activate():\n    import stale\ntry:\n    callback()\nexcept:\n    activate()\n",
        ] {
            let reached = run_program_fixture_with_callback(
                &[("entry", source), ("stale", "")],
                &[ENTRY],
                &[],
                &CallbackWritable::ALL,
            )
            .unwrap();
            let module = &reached[&ENTRY];
            assert!(module.initializer.scan().local_calls.is_empty(), "{source}");
            assert!(module.owners.is_empty(), "{source}");
            assert!(module.contextual_calls.is_empty(), "{source}");
            assert!(!reached.contains_key(&ModuleId(1)), "{source}");
        }

        for source in [
            "target = 'stale'\ndef activate():\n    if flag:\n        __import__(target)\nactivate()\n",
            "target = 'stale'\ndef activate():\n    victim = acquire()\n    del victim\n    __import__(target)\nactivate()\n",
        ] {
            let reached = run_program_fixture_with_callback(
                &[("entry", source), ("stale", "")],
                &[ENTRY],
                &[],
                &CallbackWritable::ALL,
            )
            .unwrap();
            let module = &reached[&ENTRY];
            assert_eq!(module.initializer.scan().local_calls.len(), 1, "{source}");
            assert!(module.contextual_calls.is_empty(), "{source}");
            assert!(!reached.contains_key(&ModuleId(1)), "{source}");
        }
    }

    #[test]
    fn contextual_scans_isolate_the_same_owner_and_its_eager_class() {
        let source = concat!(
            "choice = option is None\n",
            "def activate():\n",
            "    class Reader:\n",
            "        __import__(target)\n",
            "if choice:\n",
            "    target = 'left'\n",
            "    activate()\n",
            "else:\n",
            "    target = 'right'\n",
            "    activate()\n",
        );
        let callback = closed_callback();
        let tree = tree_of(source, 12);
        let table = module_table(&tree, TargetMinor::from_minor(12).unwrap());
        let context = ModuleContext {
            module_name: Some("entry"),
            is_package: false,
        };
        let policy = UnitPolicy {
            callback: &callback,
            canonical_imports: true,
            noncanonical_imports: &[],
            callback_member_writes: Default::default(),
            entry_invalid_members: Default::default(),
            normal_none_intrinsics: Default::default(),
            foreign_writes_builtins: false,
            target_minor: 12,
            target_sys_platform: None,
            entry: UnitEntry::MODULE,
            native_class_preparation: false,
            activation_arguments: &[],
            code_rebinding: CodeRebinding::Closed,
        };
        let mut evaluation = ModuleEvaluation::new(&tree, &table, &policy);
        let scan = |evaluation: &mut ModuleEvaluation<'_>, unit| {
            scan_unit(&tree, &table, evaluation, &context, unit, None)
        };
        let initial = scan(&mut evaluation, ScanUnit::Module).unwrap();
        let [left, right] = initial.local_calls.as_slice() else {
            panic!("expected both mutually exclusive initializer sites");
        };
        assert_eq!(left.definition, right.definition);
        let owner = ScanUnit::Owner(left.definition);
        let baseline = scan(&mut evaluation, owner).unwrap();
        assert!(baseline.imports.is_empty());
        assert_eq!(baseline.partitions.len(), 1);
        for (call, name) in [(left, "left"), (right, "right")] {
            let activated = evaluation
                .with_initializer_activation(call.site, call.definition, |evaluation| {
                    scan(evaluation, owner)
                })
                .unwrap();
            assert_eq!(activated.imports, [name]);
            assert!(activated.partitions.is_empty());
            assert_eq!(scan(&mut evaluation, owner).unwrap(), baseline);
        }
        let reached = run_program_fixture_with_callback(
            &[("entry", source), ("left", ""), ("right", "")],
            &[ENTRY],
            &[],
            &callback,
        )
        .unwrap();
        assert_eq!(reached[&ENTRY].contextual_calls.len(), 2);
        assert_eq!(
            reached.keys().copied().collect::<Vec<_>>(),
            [ENTRY, ModuleId(1), ModuleId(2)]
        );
    }
}
