//! Bind fixed positional calls of an actual captured function object.

use molt_ir::backend_environment::{BackendEnv, BackendEnvironment};
use molt_ir::call_binding::{BindingRefusal, ParameterSource, PythonSignature, bind_static_call};
use molt_ir::deterministic_hash::HashMap;
use molt_ir::ir::ParameterCustody;
use molt_ir::tir::blocks::BlockId;
use molt_ir::tir::function::TirFunction;
use molt_ir::tir::names::{TirNameId, TirNameInterner};
use molt_ir::tir::ops::{OpCode, TirOp};
use molt_ir::tir::values::ValueId;
use molt_ir::{FunctionId, FunctionSet, OpKind};
use std::fmt::Write as _;

use super::expand;
use crate::tir::passes::value_identity::{build_forwarding_map, forwarded_python_value_source};

struct Binding {
    caller: usize,
    block: BlockId,
    index: usize,
    target: FunctionId,
    sources: Vec<ParameterSource>,
    entry: Vec<ParameterCustody>,
    /// Operations after the call, through its observation, each arm copies.
    observed: usize,
}

/// A value that is one known Python function: a read of an init-dominated
/// module cell holding it, or the closure-free `func_new` that made it. The
/// `func_new` result needs no slot fact: SSA identity is the proof.
fn published_function(op: &TirOp) -> Option<(ValueId, (FunctionId, &PythonSignature<TirNameId>))> {
    let made = op.opcode == OpCode::Copy && op.origin == Some(OpKind::FuncNew);
    let read = matches!(op.opcode, OpCode::ModuleGetGlobal | OpCode::StaticCellLoad)
        && op
            .global_slot()
            .is_some_and(|slot| slot.cell && slot.init_once);
    if !made && !read {
        return None;
    }
    let [value] = op.results.as_slice() else {
        return None;
    };
    Some((*value, (op.callee?, op.python_signature()?)))
}

enum Refusal {
    Variadic,
    EntryShape,
    Arguments(BindingRefusal),
    Custody,
    Observation(super::expand::ObservationShape),
}

impl Refusal {
    fn describe(self, names: &TirNameInterner) -> String {
        match self {
            Self::Variadic => "the compiled entry packs variadic arguments".into(),
            Self::EntryShape => "the physical entry has a closure or different arity".into(),
            Self::Arguments(why) => why.describe(names),
            Self::Custody => "the physical entry and supplied values have different custody".into(),
            Self::Observation(shape) => shape.describe().into(),
        }
    }
}

fn fixed_entry(
    call: &TirOp,
    supplied: usize,
    signature: &PythonSignature<TirNameId>,
    entry: &TirFunction,
) -> Result<(Vec<ParameterSource>, Vec<ParameterCustody>), Refusal> {
    if signature.var_keyword || signature.var_positional {
        return Err(Refusal::Variadic);
    }
    if entry.has_closure_parameter() || entry.param_types.len() != signature.parameter_count() {
        return Err(Refusal::EntryShape);
    }
    let sources = bind_static_call(signature, supplied, &[]).map_err(Refusal::Arguments)?;
    let custody: Vec<_> = (0..signature.parameter_count())
        .map(|position| entry.parameter_custody(position))
        .collect();
    let admitted = sources
        .iter()
        .zip(&custody)
        .all(|(source, expected)| match source {
            ParameterSource::Supplied(index) => call.operand_custody(index + 1) == *expected,
            ParameterSource::PositionalDefault(_) | ParameterSource::KeywordOnlyDefault(_) => true,
            ParameterSource::VarPositional(_) | ParameterSource::VarKeyword(_) => false,
        });
    if !admitted {
        return Err(Refusal::Custody);
    }
    Ok((sources, custody))
}

pub fn bind_captured_calls(
    environment: &BackendEnvironment,
    rows: &mut [(bool, TirFunction)],
) -> FunctionSet {
    let mut report = (environment.enabled(BackendEnv::MOLT_INLINE_STATS)).then(String::new);
    let mut planned = Vec::new();
    for (caller, (external, body)) in rows.iter().enumerate() {
        if *external {
            continue;
        }
        let publications: HashMap<_, _> = body
            .blocks()
            .flat_map(|b| &b.ops)
            .filter_map(published_function)
            .collect();
        if publications.is_empty() && report.is_none() {
            continue;
        }
        let forwards = build_forwarding_map(body, forwarded_python_value_source);
        // Block splits allocate SSA and block IDs in document order.
        let mut blocks: Vec<_> = body.block_entries().collect();
        blocks.sort_unstable_by_key(|(id, _)| *id);
        for (block_id, block) in blocks {
            // Later calls split first, leaving each earlier selection at its
            // original instruction index.
            for (index, op) in block.ops.iter().enumerate().rev() {
                if op.opcode != OpCode::Call
                    || !matches!(op.origin, Some(OpKind::CallFunc | OpKind::CallGuarded))
                    || op.proven_target()
                    || op.results.len() != 1
                {
                    continue;
                }
                let Some((callable, supplied)) = op.operands.split_first() else {
                    continue;
                };
                let line = || {
                    op.source_site()
                        .map_or_else(|| "?".into(), |site| site.line.to_string())
                };
                let root = forwards.get(callable).unwrap_or(callable);
                let Some((target, signature)) = publications.get(root) else {
                    if let Some(diagnostics) = &mut report {
                        writeln!(diagnostics,
                            "{} line {}: positional call stays generic: the callable is neither an init-dominated Python function publication nor a closure-free func_new",
                            body.name, line()).expect("write to string");
                    }
                    continue;
                };
                if op.origin == Some(OpKind::CallGuarded) && op.callee != Some(*target) {
                    if let Some(diagnostics) = &mut report {
                        writeln!(
                            diagnostics,
                            "{} line {}: guarded call stays generic: the publication differs from the guard",
                            body.name,
                            line()
                        )
                        .expect("write to string");
                    }
                    continue;
                }
                let admitted = fixed_entry(op, supplied.len(), signature, &rows[target.index()].1)
                    .and_then(|(sources, entry)| {
                        // Defaults expand the call into two arms; each arm
                        // needs its own copy of the call's observation.
                        let observed = if sources
                            .iter()
                            .all(|s| matches!(s, ParameterSource::Supplied(_)))
                        {
                            0
                        } else {
                            super::expand::observation_prefix(body, block_id, index)
                                .map_err(Refusal::Observation)?
                        };
                        Ok((sources, entry, observed))
                    });
                let (sources, entry, observed) = match admitted {
                    Ok(bound) => bound,
                    Err(why) => {
                        if let Some(diagnostics) = &mut report {
                            let line = line();
                            writeln!(
                                diagnostics,
                                "{} line {line}: captured {} stays generic: {}",
                                body.name,
                                rows[target.index()].1.name,
                                why.describe(body.names())
                            )
                            .expect("write to string");
                        }
                        continue;
                    }
                };
                if let Some(diagnostics) = &mut report {
                    let line = line();
                    let defaults = sources
                        .iter()
                        .filter(|source| !matches!(source, ParameterSource::Supplied(_)))
                        .count();
                    let metadata = if defaults == 0 {
                        ""
                    } else {
                        ". The defaults tuple can be replaced and the keyword defaults dict can be mutated in place"
                    };
                    writeln!(
                        diagnostics,
                        "{} line {line}: captured {} binds {defaults} live default(s){metadata}",
                        body.name,
                        rows[target.index()].1.name
                    )
                    .expect("write to string");
                }
                planned.push(Binding {
                    caller,
                    block: block_id,
                    index,
                    target: *target,
                    sources,
                    entry,
                    observed,
                });
            }
        }
    }
    if let Some(report) = report.filter(|text| !text.is_empty()) {
        eprint!("{report}");
        let _ = environment
            .debug_artifacts()
            .append("tir/call_binding.txt", report);
    }
    let mut written = FunctionSet::default();
    for Binding {
        caller,
        block,
        index,
        target,
        sources,
        entry,
        observed,
    } in planned
    {
        let body = &mut rows[caller].1;
        written.insert(FunctionId::from_index(caller));
        if sources
            .iter()
            .all(|s| matches!(s, ParameterSource::Supplied(_)))
        {
            let call = &mut body.get_block_mut(block).expect("selected block").ops[index];
            call.callee = Some(target);
            call.origin = Some(OpKind::CallGuarded);
            call.set_proven_target(true);
            call.set_runtime_candidate(None);
        } else {
            expand::expand(body, block, index, target, &sources, &entry, observed);
        }
    }
    written
}
