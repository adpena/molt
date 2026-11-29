//! Compile-time argument binding of keyword calls (HF-670).
//!
//! A source call with named keywords crosses the wire as one `call_keywords`:
//! its callee, its positional values, its keyword values (all evaluated in
//! source order) and its [`KeywordNames`]. When the program proves the
//! callee (`proven_target`: integration's InitOnce proof today, any later TIR
//! proof that resolves a callee), this module binds the arguments against the
//! signature the callee's `func_new` published ([`bind_static_call`]) and
//! rewrites the call into the ordinary proven positional `call_guarded`:
//! operands permuted into the callee's entry order, custody permuted with
//! them. Every later consumer (type flow, call graph, inliner, the late
//! stage's direct entry, every backend) sees a positional call; no name is
//! compared at run time.
//!
//! A call this module cannot bind keeps its keyword form and its proof flag
//! is cleared: the backend lowers it through the runtime's vector entry,
//! which binds as CPython does and raises CPython's `TypeError` where CPython
//! does. Each such refusal is a build diagnostic (`MOLT_INLINE_STATS=1`, the
//! module phase's report, and `tir/call_binding.txt`), never an error.

use molt_ir::FunctionId;
use molt_ir::OpKind;
use molt_ir::call_binding::{ParameterSource, PythonSignature, bind_static_call};
use molt_ir::deterministic_hash::HashMap;

use crate::tir::function::TirModule;
use crate::tir::ops::{OpCode, TirOp};

/// What binding did across one module.
#[derive(Debug, Default)]
pub struct CallBindingReport {
    /// Keyword calls rewritten into proven positional calls.
    pub bound: usize,
    /// One line per proven keyword call left to the runtime, with why.
    pub refused: Vec<String>,
    /// Indices into `module.functions` of the bodies that changed.
    pub changed: Vec<usize>,
}

/// The parameter shape each function's `func_new` publishes in this module.
fn published_signatures(module: &TirModule) -> HashMap<FunctionId, PythonSignature> {
    let mut signatures = HashMap::default();
    for function in &module.functions {
        for op in function.blocks.values().flat_map(|block| &block.ops) {
            if matches!(op.origin, Some(OpKind::FuncNew | OpKind::FuncNewClosure))
                && let (Some(callee), Some(signature)) = (op.callee, op.python_signature())
            {
                signatures.insert(callee, signature);
            }
        }
    }
    signatures
}

/// Why a proven keyword call keeps its keyword form, or the permutation of
/// its argument operands into the callee's entry order.
fn binding(
    op: &TirOp,
    signatures: &HashMap<FunctionId, PythonSignature>,
    parameters: &HashMap<FunctionId, usize>,
) -> Result<Vec<usize>, String> {
    let names = op
        .keyword_names()
        .expect("a call_keywords carries its names");
    let callee = op.callee.ok_or("the call names no compiled callee")?;
    let signature = signatures
        .get(&callee)
        .ok_or("the callee's func_new is outside this document")?;
    let entry = *parameters
        .get(&callee)
        .ok_or("the callee's body is outside this document")?;
    if entry != signature.parameter_count() {
        return Err(format!(
            "the callee's entry takes {entry} parameters, its signature {}",
            signature.parameter_count()
        ));
    }
    let supplied = op.operands.len() - 1;
    let positional = supplied - names.len();
    let sources =
        bind_static_call(signature, positional, &names).map_err(|refusal| refusal.describe())?;
    sources
        .into_iter()
        .map(|source| match source {
            ParameterSource::Supplied(argument) => Ok(argument),
            ParameterSource::PositionalDefault(_) => {
                Err("a parameter is left to its positional default".to_string())
            }
        })
        .collect()
}

/// Rewrite `op`, a proven `call_keywords`, into the proven positional call
/// whose argument `i` is the source argument `order[i]`.
fn rewrite_positional(op: &mut TirOp, order: &[usize]) {
    let custody = op.argument_custody();
    let callable = op.operands[0];
    let arguments = op.operands[1..].to_vec();
    op.operands = std::iter::once(callable)
        .chain(order.iter().map(|&argument| arguments[argument]))
        .collect();
    if let Some(custody) = custody {
        let permuted: Vec<_> = std::iter::once(custody[0])
            .chain(order.iter().map(|&argument| custody[1 + argument]))
            .collect();
        op.set_argument_custody(&permuted);
    }
    op.set_keyword_names(None);
    op.origin = Some(OpKind::CallGuarded);
}

/// Bind every proven keyword call whose callee's signature this module holds.
pub fn run(module: &mut TirModule) -> CallBindingReport {
    let signatures = published_signatures(module);
    let parameters: HashMap<FunctionId, usize> = module
        .ids
        .iter()
        .zip(&module.functions)
        .map(|(&id, function)| {
            let closure = usize::from(function.has_closure_parameter());
            (id, function.param_types.len() - closure)
        })
        .collect();
    let mut report = CallBindingReport::default();
    for (index, function) in module.functions.iter_mut().enumerate() {
        let mut changed = false;
        for block in function.blocks.values_mut() {
            for op in &mut block.ops {
                if op.opcode != OpCode::Call
                    || op.origin != Some(OpKind::CallKeywords)
                    || !op.proven_target()
                {
                    continue;
                }
                match binding(op, &signatures, &parameters) {
                    Ok(order) => {
                        rewrite_positional(op, &order);
                        report.bound += 1;
                        changed = true;
                    }
                    Err(reason) => {
                        // The keyword form never enters a compiled entry
                        // directly; it keeps no proof a consumer could read.
                        op.set_proven_target(false);
                        changed = true;
                        report.refused.push(format!(
                            "{} line {}: keyword call stays generic: {reason}",
                            function.name,
                            op.source_site()
                                .map_or_else(|| "?".to_string(), |site| site.line.to_string()),
                        ));
                    }
                }
            }
        }
        if changed {
            report.changed.push(index);
        }
    }
    report
}

#[cfg(test)]
mod tests;
