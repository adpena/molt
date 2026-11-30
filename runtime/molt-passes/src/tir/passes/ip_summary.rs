//! Bottom-up **interprocedural function summaries** (Tier-0 substrate **S4**).
//!
//! A [`FunctionSummary`] is the compact, callee-side fact the interprocedural
//! tier reads at each call site: is the callee a leaf, how big is it (the inline
//! cost input), and what type does it return (the IPSCCP / return-type
//! backpropagation seed).
//!
//! The escape summaries (design 79, fact 2) are computed here once per callee
//! and attached to each call site by `CallFacts`: which parameters the body
//! cannot retain, and whether it allocates nothing. `no_alloc` reads callee
//! summaries, so the module computes it bottom-up over the call graph's
//! strongly connected components; a call into its own component allocates as
//! far as the summary knows. Parameter capture needs no callee summary: a call
//! is a frame observer, which already captures every parameter.

use molt_ir::{FunctionId, FunctionSet};

use super::super::call_graph::CallGraph;
use super::super::function::{TirFunction, TirModule};
use super::super::types::TirType;

/// The interprocedural summary of a single function.
#[derive(Debug, Clone, PartialEq)]
pub struct FunctionSummary {
    /// True iff the function makes no call of any kind (the
    /// [`CallGraph::leaf_functions`] predicate). A leaf cannot recurse.
    pub is_leaf: bool,
    /// The number of TIR ops a splice moves into a caller ([`spliced_op_count`])
    /// — the size input a cost model
    /// (S2 [`crate::tir::target_info::TargetInfo::inline_budget`]) compares
    /// against the inline budget. Excludes terminators (which the inline cost
    /// model also excludes).
    pub op_count: usize,
    /// The function's declared return type. The IPSCCP / return-type
    /// backpropagation seed for call sites.
    pub return_type: TirType,
    /// Per physical parameter, whether the body cannot retain it
    /// (`escape_analysis::noncapturing_parameters`; empty: none proven).
    pub noncapturing_parameters: Box<[bool]>,
    /// The body performs no heap allocation: no allocation site, no runtime
    /// call, no operation that may run Python, no result that may own a
    /// new reference, and only calls to callees whose summaries say the same.
    pub no_alloc: bool,
}

/// Whether `func` allocates nothing itself, given which callees allocate
/// nothing (module docs).
fn allocates_nothing(func: &TirFunction, no_alloc_callee: impl Fn(FunctionId) -> bool) -> bool {
    use crate::tir::ops::OpCode;
    let exact = crate::tir::type_refine::extract_exact_scalar_map(func);
    let mut forwards = false;
    for op in func.blocks.values().flat_map(|block| &block.ops) {
        if crate::tir::op_kinds_generated::opcode_is_escape_alloc_site_table(op.opcode)
            || op.opcode == OpCode::CallRuntime
            || op.runtime.is_some()
        {
            return false;
        }
        if let Some(call) = crate::tir::call_targets::static_call(op) {
            if !no_alloc_callee(call.callee) {
                return false;
            }
            continue;
        }
        if op.is_async_work_poll()
            || super::effects::op_effects_with_types(op, &exact).may_call_python
        {
            return false;
        }
        forwards |= !op.results.is_empty();
    }
    if !forwards {
        return true;
    }
    // A result that may own a reference may be a new object.
    let repr = crate::representation_facts::analyze_representations(func);
    func.blocks.values().flat_map(|block| &block.ops).all(|op| {
        op.results.iter().all(|result| {
            repr.get(result)
                .is_some_and(|carrier| carrier.carrier_refcount_is_noop())
                || super::value_identity::no_heap_alias_source(op).is_some()
                || op.plain_typed_slot_load().is_some()
        })
    })
}

/// The ops of `func` a splice moves into its caller: every op except the
/// activation's own frame bookkeeping (its entry and exit markers and location
/// publications), which the observable splice drops because the inlined
/// activation owns no frame record (spliced_frames.md 4.5). A frameless
/// function has no such op, so its count is its op total.
pub(crate) fn spliced_op_count(func: &TirFunction) -> usize {
    func.blocks
        .values()
        .flat_map(|block| &block.ops)
        .filter(|op| !super::frame_elision::is_record_bookkeeping(op))
        .count()
}

/// All function summaries for a module, indexed by `FunctionId`.
#[derive(Debug, Clone, Default)]
pub struct ModuleSummaries {
    summaries: Vec<Option<FunctionSummary>>,
}

impl ModuleSummaries {
    /// Summarize every body, bottom-up over the call graph's strongly
    /// connected components (module docs).
    pub fn compute(module: &TirModule, call_graph: &CallGraph) -> ModuleSummaries {
        let mut summaries: Vec<Option<FunctionSummary>> = vec![None; module.table.len()];
        let body_index = module.body_index();
        let body = |id: FunctionId| {
            body_index
                .get(id.index())
                .copied()
                .flatten()
                .map(|index| &module.functions[index])
        };
        for component in call_graph.bottom_up_order() {
            let members: Vec<(FunctionId, &TirFunction)> = component
                .iter()
                .filter_map(|&id| body(id).map(|func| (id, func)))
                .collect();
            let mut fresh = Vec::with_capacity(members.len());
            for &(id, func) in &members {
                let no_alloc = allocates_nothing(func, |callee| {
                    !component.contains(&callee)
                        && summaries
                            .get(callee.index())
                            .and_then(Option::as_ref)
                            .is_some_and(|summary| summary.no_alloc)
                });
                fresh.push((
                    id,
                    FunctionSummary {
                        is_leaf: !call_graph.makes_any_call(id),
                        op_count: spliced_op_count(func),
                        return_type: func.return_type.clone(),
                        noncapturing_parameters: super::escape_analysis::noncapturing_parameters(
                            func,
                        )
                        .into_boxed_slice(),
                        no_alloc,
                    },
                ));
            }
            for (id, summary) in fresh {
                summaries[id.index()] = Some(summary);
            }
        }
        // A body the call graph does not order still gets its local facts.
        for (&id, func) in module.ids.iter().zip(&module.functions) {
            summaries[id.index()].get_or_insert_with(|| FunctionSummary {
                is_leaf: !call_graph.makes_any_call(id),
                op_count: spliced_op_count(func),
                return_type: func.return_type.clone(),
                noncapturing_parameters: super::escape_analysis::noncapturing_parameters(func)
                    .into_boxed_slice(),
                no_alloc: false,
            });
        }
        ModuleSummaries { summaries }
    }

    /// The summary of `id`, if the function has a body in the module.
    pub fn get(&self, id: FunctionId) -> Option<&FunctionSummary> {
        self.summaries.get(id.index())?.as_ref()
    }

    /// The set of leaf function names (those whose summary marks `is_leaf`).
    /// Equals [`CallGraph::leaf_functions`]; provided so a consumer holding the
    /// summaries does not need the call graph too.
    pub fn leaf_functions(&self) -> FunctionSet {
        let mut leaves = FunctionSet::with_capacity(self.summaries.len());
        for (index, summary) in self.summaries.iter().enumerate() {
            if summary.as_ref().is_some_and(|summary| summary.is_leaf) {
                leaves.insert(FunctionId::from_index(index));
            }
        }
        leaves
    }

    /// Number of summarized functions.
    pub fn len(&self) -> usize {
        self.summaries.iter().flatten().count()
    }

    /// True if no functions are summarized.
    pub fn is_empty(&self) -> bool {
        self.summaries.iter().all(Option::is_none)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tir::blocks::Terminator;
    use crate::tir::function::{TirFunction, TirModule};
    use crate::tir::ops::{AttrDict, AttrValue, Dialect, OpCode, TirOp};
    use crate::tir::types::TirType;

    fn func_calling(name: &str, ret: TirType, callees: &[&str], extra_ops: usize) -> TirFunction {
        let mut func =
            TirFunction::new(name.into(), vec![], ret, molt_ir::FunctionReturnAbi::Value);
        let entry = func.entry_block;
        // Allocate value ids for the extra ConstNone ops up front (mutable
        // borrow of `func` for fresh_value must not overlap the block borrow).
        let extra_vals: Vec<_> = (0..extra_ops).map(|_| func.fresh_value()).collect();
        let block = func.blocks.get_mut(&entry).unwrap();
        for callee in callees {
            let mut attrs = AttrDict::default();
            attrs.insert("s_value".into(), AttrValue::Str((*callee).to_string()));
            block.ops.push(TirOp {
                origin: None,
                runtime: None,
                callee: None,
                dialect: Dialect::Molt,
                opcode: OpCode::Call,
                operands: vec![],
                results: vec![],
                attrs,
                source_span: None,
            });
        }
        for v in extra_vals {
            block.ops.push(TirOp {
                origin: None,
                runtime: None,
                callee: None,
                dialect: Dialect::Molt,
                opcode: OpCode::ConstNone,
                operands: vec![],
                results: vec![v],
                attrs: AttrDict::default(),
                source_span: None,
            });
        }
        block.terminator = Terminator::Return { values: vec![] };
        func
    }

    fn module(funcs: Vec<TirFunction>) -> TirModule {
        TirModule::decode_spelled("m", funcs)
    }

    /// Functions are rows in declaration order: a=0, b=1, c=2.
    fn id(name: &str) -> molt_ir::FunctionId {
        molt_ir::FunctionId(u32::from(name.as_bytes()[0] - b'a'))
    }

    #[test]
    fn summary_marks_leaf_and_counts_ops_and_return_type() {
        // a (calls b, returns I64, 1 call + 2 ops = 3) → b (leaf, returns Str,
        // 3 ops). Build the module once and derive the call graph from it.
        let funcs = || {
            vec![
                func_calling("a", TirType::I64, &["b"], 2),
                func_calling("b", TirType::Str, &[], 3),
            ]
        };
        let cg = CallGraph::build(&module(funcs()));
        let m = module(funcs());
        let summaries = ModuleSummaries::compute(&m, &cg);

        let sa = summaries.get(id("a")).unwrap();
        assert!(!sa.is_leaf);
        assert_eq!(sa.return_type, TirType::I64);
        assert_eq!(sa.op_count, 3); // 1 Call + 2 ConstNone

        let sb = summaries.get(id("b")).unwrap();
        assert!(sb.is_leaf);
        assert_eq!(sb.return_type, TirType::Str);
        assert_eq!(sb.op_count, 3);
    }

    /// Design 79, fact 2: `no_alloc` flows bottom-up from callees; an
    /// allocation anywhere below makes every caller above allocate.
    #[test]
    fn no_alloc_flows_bottom_up_over_the_call_graph() {
        let funcs = || {
            let mut c = func_calling("c", TirType::None, &[], 0);
            let list = c.fresh_value();
            let entry = c.entry_block;
            c.blocks.get_mut(&entry).unwrap().ops.push(TirOp {
                origin: None,
                runtime: None,
                callee: None,
                dialect: Dialect::Molt,
                opcode: OpCode::BuildList,
                operands: vec![],
                results: vec![list],
                attrs: AttrDict::default(),
                source_span: None,
            });
            vec![
                func_calling("a", TirType::None, &["b"], 1),
                func_calling("b", TirType::None, &[], 2),
                c,
                func_calling("d", TirType::None, &["c"], 0),
            ]
        };
        let cg = CallGraph::build(&module(funcs()));
        let m = module(funcs());
        let summaries = ModuleSummaries::compute(&m, &cg);
        assert!(
            summaries.get(id("b")).unwrap().no_alloc,
            "constants allocate nothing"
        );
        assert!(
            summaries.get(id("a")).unwrap().no_alloc,
            "its callee allocates nothing"
        );
        assert!(
            !summaries.get(id("c")).unwrap().no_alloc,
            "it builds a list"
        );
        assert!(
            !summaries.get(id("d")).unwrap().no_alloc,
            "its callee allocates"
        );
    }

    #[test]
    fn leaf_functions_matches_call_graph() {
        let funcs = || {
            vec![
                func_calling("a", TirType::None, &["b"], 0),
                func_calling("b", TirType::None, &[], 0),
                func_calling("c", TirType::None, &[], 0),
            ]
        };
        let cg = CallGraph::build(&module(funcs()));
        let m = module(funcs());
        let summaries = ModuleSummaries::compute(&m, &cg);
        assert_eq!(summaries.leaf_functions(), cg.leaf_functions());
    }

    #[test]
    fn every_function_is_summarized() {
        let funcs = || {
            vec![
                func_calling("a", TirType::None, &["b"], 0),
                func_calling("b", TirType::None, &["c"], 0),
                func_calling("c", TirType::None, &[], 0),
            ]
        };
        let cg = CallGraph::build(&module(funcs()));
        let m = module(funcs());
        let summaries = ModuleSummaries::compute(&m, &cg);
        assert_eq!(summaries.len(), 3);
        assert!(summaries.get(id("a")).is_some());
        assert!(summaries.get(id("b")).is_some());
        assert!(summaries.get(id("c")).is_some());
    }

    #[test]
    fn empty_module_has_no_summaries() {
        let m = module(vec![]);
        let cg = CallGraph::build(&m);
        let summaries = ModuleSummaries::compute(&m, &cg);
        assert!(summaries.is_empty());
    }

    #[test]
    fn spliced_size_excludes_the_activation_frame_bookkeeping() {
        let ir: crate::ir::FunctionIR = serde_json::from_value(serde_json::json!({
            "return_abi": "value", "name": "framed", "execution_context": "local",
            "params": ["p"], "param_types": ["Any"], "ops": [
                {"kind":"trace_enter_slot","s_value":"framed","value":1},
                {"kind":"frame_home_store","value":0,"args":["p"],"out":"home"},
                {"kind":"frame_set_location","value":7},
                {"kind":"call","s_value":"inspect","args":["home"],"out":"r"},
                {"kind":"frame_set_location","value":4},
                {"kind":"trace_exit"},{"kind":"ret","args":["r"]}
            ]
        }))
        .unwrap();
        let func = crate::tir::lower_from_simple::lower_to_tir(&ir);
        let total: usize = func.blocks.values().map(|block| block.ops.len()).sum();
        // The entry and exit markers and both publications go with the
        // frame record; the home store and the call reach the caller.
        assert_eq!(spliced_op_count(&func), total - 4);
        let module = module(vec![func]);
        let summaries = ModuleSummaries::compute(&module, &CallGraph::build(&module));
        assert_eq!(
            summaries.get(molt_ir::FunctionId(0)).unwrap().op_count,
            total - 4
        );
    }
}
