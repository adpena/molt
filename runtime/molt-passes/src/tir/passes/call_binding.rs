//! Compile-time argument binding of keyword calls and captured function objects (HF-670).
//!
//! A source call with named keywords crosses the wire as one `call_keywords`:
//! its callee, its positional values, its keyword values (all evaluated in
//! source order) and its [`KeywordNames`]. When the program proves the
//! callee (`proven_target`: integration's InitOnce proof today, any later TIR
//! proof that resolves a callee), this module binds the arguments against the
//! callee's signature ([`bind_static_call`]) and rewrites the call into the
//! ordinary proven positional `call_guarded`: operands permuted into the
//! callee's entry order, custody permuted with them. A callee's `*args`
//! receives a fresh tuple of the surplus positional values and its
//! `**kwargs` a fresh dict of the unmatched keywords, both built right
//! before the call with literal keys, as CPython builds them per call.
//! Every later consumer (type flow, call graph, inliner, the late stage's
//! direct entry, every backend) sees a positional call; no name is compared
//! at run time.
//!
//! The signature comes with the proof: integration copies the callee's
//! `func_new` signature onto the call it proves, so a callee compiled in
//! another document binds as well. A call proved without one reads the
//! signature of a `func_new` in this document.
//!
//! A call this module cannot bind keeps its keyword form and its proof flag
//! is cleared: the backend lowers it through the runtime's vector entry,
//! which binds as CPython does and raises CPython's `TypeError` where CPython
//! does. Each such refusal is a build diagnostic (`MOLT_INLINE_STATS=1`, the
//! module phase's report, and `tir/call_binding.txt`), never an error.
//! Captured positional calls use the same signature and parameter layout,
//! with live default probes and the original call on unresolved paths.

mod captured;
mod expand;
pub use captured::bind_captured_calls;

use molt_ir::FunctionId;
use molt_ir::OpKind;
use molt_ir::call_binding::{BindingRefusal, ParameterSource, PythonSignature, bind_static_call};
use molt_ir::deterministic_hash::{HashMap, HashSet};
use molt_ir::linkage_abi::FunctionSignatures;
use molt_ir::tir::names::{TirNameId, TirNameInterner};

use crate::ir::ParameterCustody;
use crate::tir::function::TirModule;
use crate::tir::ops::{AttrValue, OpCode, TirOp};
use crate::tir::values::ValueId;

/// What binding did across one module.
#[derive(Debug, Default)]
pub struct CallBindingReport {
    /// Every `call_keywords` the module held.
    pub keyword_calls: usize,
    /// Keyword calls rewritten into proven positional calls.
    pub bound: usize,
    /// Keyword calls whose callee no proof names; they take the vector entry.
    pub unproven: usize,
    /// Keyword calls still lowered through a `CallArgs` builder (a callee
    /// the frontend does not know as a function; HF-670 slice 4).
    pub builder_keyword_calls: usize,
    /// One line per proven keyword call left to the runtime, with why.
    pub refused: Vec<String>,
    /// Indices into `module.functions` of the bodies that changed.
    pub changed: Vec<usize>,
}

impl CallBindingReport {
    /// The one-line summary the module phase prints.
    pub fn summary(&self, module: &str) -> String {
        format!(
            "[call-binding] module '{module}': {} keyword call(s): {} bound, {} refused, {} unproven; {} builder keyword call(s)",
            self.keyword_calls,
            self.bound,
            self.refused.len(),
            self.unproven,
            self.builder_keyword_calls,
        )
    }
}

/// The parameter shape each function's `func_new` publishes in this module.
fn published_signatures(module: &TirModule) -> HashMap<FunctionId, PythonSignature<TirNameId>> {
    let mut signatures = HashMap::default();
    for function in &module.functions {
        for op in function.blocks().flat_map(|block| &block.ops) {
            if matches!(op.origin, Some(OpKind::FuncNew | OpKind::FuncNewClosure))
                && let (Some(callee), Some(signature)) = (op.callee, op.python_signature())
            {
                signatures.insert(callee, signature.clone());
            }
        }
    }
    signatures
}

/// The Python parameters of each callee's entry: a body's own parameters,
/// else its document linkage row (a callee compiled in another document).
struct EntryParameters<'a> {
    bodies: HashMap<FunctionId, usize>,
    linkage: Option<&'a FunctionSignatures>,
}

impl EntryParameters<'_> {
    fn of(&self, callee: FunctionId) -> Option<usize> {
        if let Some(&count) = self.bodies.get(&callee) {
            return Some(count);
        }
        let row = self.linkage?.get(callee.index())?;
        Some(row.arity - usize::from(row.has_closure))
    }
}

enum KeywordRefusal {
    UnsupportedCallablePrefix,
    UnlinkedCallee,
    MissingSignature,
    MissingEntry,
    Arity { entry: usize, signature: usize },
    Arguments(BindingRefusal),
    KeywordDefault(TirNameId),
    PositionalDefault,
    MissingObservation,
}

impl KeywordRefusal {
    fn describe(&self, names: &TirNameInterner) -> String {
        match self {
            Self::UnsupportedCallablePrefix => {
                "the callable prefix does not fit the guarded call entry".into()
            }
            Self::UnlinkedCallee => "the call names no compiled callee".into(),
            Self::MissingSignature => {
                "no signature reached the call (callee outside this document)".into()
            }
            Self::MissingEntry => "the callee's entry is outside this document's linkage".into(),
            Self::Arity { entry, signature } => {
                format!("the callee's entry takes {entry} parameters, its signature {signature}")
            }
            Self::Arguments(why) => why.describe(names),
            Self::KeywordDefault(name) => format!(
                "keyword-only parameter `{}` is left to its default",
                names.resolve(*name)
            ),
            Self::PositionalDefault => "a parameter is left to its positional default".into(),
            Self::MissingObservation => {
                "no exception check follows the call to observe a collected *args or **kwargs"
                    .into()
            }
        }
    }
}

struct BoundKeywordCall {
    callee_words: usize,
    positional: usize,
    sources: Vec<ParameterSource>,
}

/// Why a proven keyword call keeps its keyword form, or the source of each
/// parameter of the callee's entry, in entry order.
fn binding(
    op: &TirOp,
    signatures: &HashMap<FunctionId, PythonSignature<TirNameId>>,
    parameters: &EntryParameters<'_>,
) -> Result<BoundKeywordCall, KeywordRefusal> {
    let names = op
        .keyword_names()
        .expect("a call_keywords carries its names");
    let callee = op.callee.ok_or(KeywordRefusal::UnlinkedCallee)?;
    let signature = op
        .python_signature()
        .or_else(|| signatures.get(&callee))
        .ok_or(KeywordRefusal::MissingSignature)?;
    let entry = parameters.of(callee).ok_or(KeywordRefusal::MissingEntry)?;
    if entry != signature.parameter_count() {
        return Err(KeywordRefusal::Arity {
            entry,
            signature: signature.parameter_count(),
        });
    }
    let callee_words = op
        .keyword_call_callee_words()
        .ok_or(KeywordRefusal::UnsupportedCallablePrefix)?;
    if !matches!(op.operands.get(..callee_words), Some([_])) {
        // The guarded positional call takes one callable before its arguments.
        return Err(KeywordRefusal::UnsupportedCallablePrefix);
    }
    let supplied = op.operands.len() - callee_words;
    let positional = supplied - names.len();
    let sources =
        bind_static_call(signature, positional, &names.0).map_err(KeywordRefusal::Arguments)?;
    if let Some(index) = sources.iter().find_map(|source| match source {
        ParameterSource::KeywordOnlyDefault(index) => Some(*index),
        _ => None,
    }) {
        return Err(KeywordRefusal::KeywordDefault(
            signature.keyword_only[index],
        ));
    }
    if sources
        .iter()
        .any(|source| matches!(source, ParameterSource::PositionalDefault(_)))
    {
        return Err(KeywordRefusal::PositionalDefault);
    }
    Ok(BoundKeywordCall {
        callee_words,
        positional,
        sources,
    })
}

/// The pending-exception check that observes `call`'s own failure, when it
/// is the op right after the call: an operand-free check. A `*args` tuple
/// or `**kwargs` dict built before the call reports its failure through a
/// copy of it ([`binding_observation`]), so the error reaches the same
/// handler through the same kind of edge, as CPython's `CALL` raises a
/// binding failure at the call's own instruction.
fn call_observation(ops: &[TirOp], call: usize) -> Option<&TirOp> {
    ops.get(call + 1)
        .filter(|check| check.opcode == OpCode::CheckException && check.operands.is_empty())
}

/// The check for the collected arguments: the call's own check without its
/// async poll. CPython polls the eval breaker at the call's result, not
/// between building its arguments and entering it, so the copy adds no
/// poll point.
fn binding_observation(check: &TirOp) -> TirOp {
    let mut copy = check.clone();
    copy.clear_async_work_poll();
    copy
}

/// Rewrite `ops[call]`, a proven `call_keywords` whose entry parameters come
/// from `bound`, into the proven positional call. A `*args` or `**kwargs`
/// parameter receives a fresh tuple or dict built right before the call
/// (keys are `const_str` of the keyword names), followed by a copy of the
/// call's exception check. Returns the ops to splice in before the call.
fn rewrite_positional(
    ops: &mut [TirOp],
    call: usize,
    bound: &BoundKeywordCall,
    name_table: &TirNameInterner,
    mut fresh: impl FnMut() -> ValueId,
) -> Vec<TirOp> {
    let op = &ops[call];
    let names = op
        .keyword_names()
        .expect("a call_keywords carries its names");
    let callee_words = bound.callee_words;
    let custody = op.argument_custody();
    // A source call's entry adopts every Python argument or none
    // (`_function_binds_homes`): a collected argument follows the others.
    let adopted = custody.as_ref().map(|custody| {
        if custody[callee_words..].contains(&ParameterCustody::Transferred) {
            ParameterCustody::Transferred
        } else {
            ParameterCustody::Borrowed
        }
    });
    let (prefix, arguments) = op.operands.split_at(callee_words);
    let mut built: Vec<TirOp> = Vec::new();
    let mut operands = prefix.to_vec();
    let mut permuted = custody
        .as_ref()
        .map(|custody| custody[..callee_words].to_vec());
    for source in &bound.sources {
        let (operand, argument_custody) = match source {
            ParameterSource::Supplied(argument) => (
                arguments[*argument],
                custody
                    .as_ref()
                    .map(|custody| custody[callee_words + argument]),
            ),
            ParameterSource::VarPositional(range) => {
                let tuple = fresh();
                let mut build = TirOp::new(
                    OpCode::BuildTuple,
                    arguments[range.clone()].to_vec(),
                    vec![tuple],
                );
                build.inherit_source_from(op);
                built.push(build);
                (tuple, adopted)
            }
            ParameterSource::VarKeyword(extras) => {
                let mut pairs = Vec::with_capacity(extras.len() * 2);
                for &argument in extras {
                    let key = fresh();
                    let mut constant = TirOp::new(OpCode::ConstStr, vec![], vec![key]);
                    constant.inherit_source_from(op);
                    constant.attrs.insert(
                        "s_value".into(),
                        AttrValue::Str(
                            name_table
                                .resolve(names.0[argument - bound.positional])
                                .to_owned(),
                        ),
                    );
                    built.push(constant);
                    pairs.extend([key, arguments[argument]]);
                }
                let dict = fresh();
                let mut build = TirOp::new(OpCode::BuildDict, pairs, vec![dict]);
                build.inherit_source_from(op);
                built.push(build);
                (dict, adopted)
            }
            ParameterSource::PositionalDefault(_) | ParameterSource::KeywordOnlyDefault(_) => {
                unreachable!("keyword binding above refused any omitted default")
            }
        };
        operands.push(operand);
        if let (Some(permuted), Some(argument_custody)) = (permuted.as_mut(), argument_custody) {
            permuted.push(argument_custody);
        }
    }
    if !built.is_empty() {
        built.push(binding_observation(
            call_observation(ops, call).expect("binding checked the call's observation"),
        ));
    }
    let op = &mut ops[call];
    op.operands = operands;
    if let Some(permuted) = permuted {
        op.set_argument_custody(&permuted);
    }
    op.set_keyword_names(None);
    op.set_python_signature(None);
    op.origin = Some(OpKind::CallGuarded);
    built
}

/// Bind every proven keyword call whose callee's signature reaches it.
pub fn run(module: &mut TirModule, linkage: Option<&FunctionSignatures>) -> CallBindingReport {
    module.reconcile_names();
    let name_table = module.shared_names();
    let signatures = published_signatures(module);
    let parameters = EntryParameters {
        bodies: module
            .ids
            .iter()
            .zip(&module.functions)
            .map(|(&id, function)| {
                let closure = usize::from(function.has_closure_parameter());
                (id, function.param_types.len() - closure)
            })
            .collect(),
        linkage,
    };
    let mut report = CallBindingReport::default();
    for (index, function) in module.functions.iter_mut().enumerate() {
        let mut changed = false;
        let mut keyword_builders: HashSet<ValueId> = HashSet::default();
        let block_ids: Vec<_> = function
            .block_entries()
            .filter_map(|(id, block)| {
                block
                    .ops
                    .iter()
                    .any(|op| {
                        matches!(
                            op.origin,
                            Some(OpKind::CallKeywords | OpKind::CallargsPushKw)
                        )
                    })
                    .then_some(id)
            })
            .collect();
        for block_id in block_ids {
            let mut ops = std::mem::take(&mut function.block_mut(block_id).ops);
            let mut spliced = Vec::with_capacity(ops.len());
            for call in 0..ops.len() {
                let op = &ops[call];
                if op.origin == Some(OpKind::CallargsPushKw)
                    && let Some(&builder) = op.operands.first()
                {
                    keyword_builders.insert(builder);
                }
                if op.opcode == OpCode::Call && op.origin == Some(OpKind::CallKeywords) {
                    report.keyword_calls += 1;
                    if !op.proven_target() {
                        report.unproven += 1;
                    } else {
                        let bound = binding(op, &signatures, &parameters).and_then(|bound| {
                            let collects = bound.sources.iter().any(|source| {
                                matches!(
                                    source,
                                    ParameterSource::VarPositional(_)
                                        | ParameterSource::VarKeyword(_)
                                )
                            });
                            if collects && call_observation(&ops, call).is_none() {
                                Err(KeywordRefusal::MissingObservation)
                            } else {
                                Ok(bound)
                            }
                        });
                        changed = true;
                        match bound {
                            Ok(bound) => {
                                let built =
                                    rewrite_positional(&mut ops, call, &bound, &name_table, || {
                                        function.fresh_value()
                                    });
                                spliced.extend(built);
                                report.bound += 1;
                            }
                            Err(reason) => {
                                // The keyword form never enters a compiled
                                // entry directly; it keeps no proof a
                                // consumer could read.
                                let op = &mut ops[call];
                                op.set_proven_target(false);
                                op.set_python_signature(None);
                                let reason = reason.describe(&name_table);
                                report.refused.push(format!(
                                    "{} line {}: keyword call stays generic: {reason}",
                                    function.name,
                                    op.source_site().map_or_else(
                                        || "?".to_string(),
                                        |site| site.line.to_string()
                                    ),
                                ));
                            }
                        }
                    }
                }
                spliced.push(std::mem::replace(
                    &mut ops[call],
                    TirOp::new(OpCode::Copy, vec![], vec![]),
                ));
            }
            function.block_mut(block_id).ops = spliced;
        }
        report.builder_keyword_calls += keyword_builders.len();
        if changed {
            report.changed.push(index);
        }
    }
    report
}

#[cfg(test)]
mod tests;
