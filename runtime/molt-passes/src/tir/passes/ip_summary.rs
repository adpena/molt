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

use molt_ir::deterministic_hash::HashMap;
use molt_ir::{FunctionId, FunctionSet, FunctionTable};

use super::super::call_graph::{CallGraph, LocalCalls};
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

/// Facts determined by an individual optimized body. The allocation answer
/// either has a local blocker or depends on the listed callees in this module.
/// The names bind again in each document, independently of its row order.
#[derive(Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct LocalFunctionSummary {
    pub(in crate::tir) calls: LocalCalls,
    op_count: usize,
    return_type: TirType,
    noncapturing_parameters: Box<[bool]>,
    allocation_dependencies: Option<Vec<String>>,
}

impl LocalFunctionSummary {
    pub fn of_body(func: &TirFunction, table: &FunctionTable) -> Self {
        let mut callees = Vec::new();
        let admits_no_alloc = allocates_nothing(func, |callee| {
            callees.push(table.symbol(callee).to_owned());
            true
        });
        callees.sort_unstable();
        callees.dedup();
        Self {
            calls: LocalCalls::scan(func),
            op_count: spliced_op_count(func),
            return_type: func.return_type.clone(),
            noncapturing_parameters: super::escape_analysis::noncapturing_parameters(func)
                .into_boxed_slice(),
            allocation_dependencies: admits_no_alloc.then_some(callees),
        }
    }

    /// Reject stale coordinates before exposing a retained graph contribution.
    pub fn valid_call_positions(&self, body: &TirFunction) -> bool {
        self.calls.valid_for(body)
    }

    fn bind(self, is_leaf: bool, no_alloc_callee: impl Fn(&str) -> bool) -> FunctionSummary {
        let no_alloc = self
            .allocation_dependencies
            .is_some_and(|callees| callees.iter().all(|callee| no_alloc_callee(callee)));
        FunctionSummary {
            is_leaf,
            op_count: self.op_count,
            return_type: self.return_type,
            noncapturing_parameters: self.noncapturing_parameters,
            no_alloc,
        }
    }
}

/// Whether `func` allocates nothing itself, given which callees allocate
/// nothing (module docs).
fn allocates_nothing(
    func: &TirFunction,
    mut no_alloc_callee: impl FnMut(FunctionId) -> bool,
) -> bool {
    use crate::tir::ops::OpCode;
    let exact = crate::tir::type_refine::extract_exact_scalar_map(func);
    let mut forwards = false;
    for op in func.blocks().flat_map(|block| &block.ops) {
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
    func.blocks().flat_map(|block| &block.ops).all(|op| {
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
    func.blocks()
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
        Self::compute_with_local(module, call_graph, |_, _| None)
    }

    /// Rebind any available local facts, then solve current callee answers in
    /// the same SCC order as a compile with no retained facts.
    pub(in crate::tir) fn compute_with_local(
        module: &TirModule,
        call_graph: &CallGraph,
        mut local_summary: impl FnMut(FunctionId, &TirFunction) -> Option<LocalFunctionSummary>,
    ) -> ModuleSummaries {
        let mut summaries: Vec<Option<FunctionSummary>> = vec![None; module.table.len()];
        let mut ids_by_symbol = None;
        let body_index = module.body_index();
        let body = |id: FunctionId| {
            body_index
                .get(id.index())
                .copied()
                .flatten()
                .map(|index| &module.functions[index])
        };
        // Publish a component only after every member has been solved.
        // Therefore an intra-component callee has no answer yet, including
        // self recursion. No membership search or per-component vectors.
        let mut fresh = Vec::new();
        for component in call_graph.bottom_up_order() {
            for &id in component {
                let Some(func) = body(id) else { continue };
                let callee_allocates_nothing = |callee: FunctionId| {
                    summaries
                        .get(callee.index())
                        .and_then(Option::as_ref)
                        .is_some_and(|summary| summary.no_alloc)
                };
                let is_leaf = !call_graph.makes_any_call(id);
                if let Some(local) = local_summary(id, func) {
                    let ids = ids_by_symbol.get_or_insert_with(|| {
                        module
                            .table
                            .ids()
                            .map(|id| (module.table.symbol(id), id))
                            .collect::<HashMap<_, _>>()
                    });
                    let summary = local.bind(is_leaf, |symbol| {
                        ids.get(symbol)
                            .copied()
                            .is_some_and(callee_allocates_nothing)
                    });
                    fresh.push((id, summary));
                    continue;
                }
                fresh.push((
                    id,
                    FunctionSummary {
                        is_leaf,
                        op_count: spliced_op_count(func),
                        return_type: func.return_type.clone(),
                        noncapturing_parameters: super::escape_analysis::noncapturing_parameters(
                            func,
                        )
                        .into_boxed_slice(),
                        no_alloc: allocates_nothing(func, callee_allocates_nothing),
                    },
                ));
            }
            for (id, summary) in fresh.drain(..) {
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
    use crate::tir::ops::{OpCode, TirOp};
    use crate::tir::types::TirType;

    fn func_calling(
        name: &str,
        ret: TirType,
        callees: &[molt_ir::FunctionId],
        extra_ops: usize,
    ) -> TirFunction {
        let mut func =
            TirFunction::new(name.into(), vec![], ret, molt_ir::FunctionReturnAbi::Value);
        let entry = func.entry_block;
        // Allocate value ids for the extra ConstNone ops up front (mutable
        // borrow of `func` for fresh_value must not overlap the block borrow).
        let extra_vals: Vec<_> = (0..extra_ops).map(|_| func.fresh_value()).collect();
        let block = func.block_mut(entry);
        for callee in callees {
            block
                .ops
                .push(TirOp::new(OpCode::Call, vec![], vec![]).with_callee(*callee));
        }
        for v in extra_vals {
            block
                .ops
                .push(TirOp::new(OpCode::ConstNone, vec![], vec![v]));
        }
        block.terminator = Terminator::Return { values: vec![] };
        func
    }

    fn module(funcs: Vec<TirFunction>) -> TirModule {
        TirModule::with_own_table("m", funcs)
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
                func_calling("a", TirType::I64, &[molt_ir::FunctionId(1)], 2),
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
            c.block_mut(entry)
                .ops
                .push(TirOp::new(OpCode::BuildList, vec![], vec![list]));
            vec![
                func_calling("a", TirType::None, &[molt_ir::FunctionId(1)], 1),
                func_calling("b", TirType::None, &[], 2),
                c,
                func_calling("d", TirType::None, &[molt_ir::FunctionId(2)], 0),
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
    fn retained_caller_facts_rebind_and_read_a_changed_provider() {
        let caller = |provider| func_calling("a", TirType::None, &[provider], 0);
        let provider = || func_calling("b", TirType::None, &[], 0);
        let outer = |callee| func_calling("c", TirType::None, &[callee], 0);
        let original = module(vec![
            caller(molt_ir::FunctionId(1)),
            provider(),
            outer(molt_ir::FunctionId(0)),
        ]);
        let retained_callers = || {
            original
                .functions
                .iter()
                .filter(|func| func.name != "b")
                .map(|func| {
                    (
                        func.name.clone(),
                        LocalFunctionSummary::of_body(func, &original.table),
                    )
                })
                .collect::<HashMap<_, _>>()
        };
        let summaries = ModuleSummaries::compute(&original, &CallGraph::build(&original));
        assert!(
            summaries
                .summaries
                .iter()
                .flatten()
                .all(|summary| summary.no_alloc)
        );

        let mut allocating = provider();
        let list = allocating.fresh_value();
        allocating
            .block_mut(allocating.entry_block)
            .ops
            .push(TirOp::new(OpCode::BuildList, vec![], vec![list]));
        let recursive = func_calling("b", TirType::None, &[molt_ir::FunctionId(1)], 0);
        let equal_answer = func_calling("b", TirType::None, &[], 1);
        for (provider, no_alloc) in [
            (allocating, false),
            (recursive, false),
            (equal_answer, true),
        ] {
            let mut local = retained_callers();
            // The provider and both callers get new document-local IDs.
            let edited = module(vec![
                outer(molt_ir::FunctionId(1)),
                caller(molt_ir::FunctionId(2)),
                provider,
            ]);
            let graph = CallGraph::build(&edited);
            let replayed = ModuleSummaries::compute_with_local(&edited, &graph, |_, func| {
                local.remove(&func.name)
            });
            assert!(local.is_empty());
            assert_eq!(
                replayed.summaries,
                ModuleSummaries::compute(&edited, &graph).summaries
            );
            assert!(
                replayed
                    .summaries
                    .iter()
                    .flatten()
                    .all(|summary| summary.no_alloc == no_alloc)
            );
        }
    }

    #[test]
    fn leaf_functions_matches_call_graph() {
        let funcs = || {
            vec![
                func_calling("a", TirType::None, &[molt_ir::FunctionId(1)], 0),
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
                func_calling("a", TirType::None, &[molt_ir::FunctionId(1)], 0),
                func_calling("b", TirType::None, &[molt_ir::FunctionId(2)], 0),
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
        let func = crate::tir::lower_from_simple::lower_to_tir(&Default::default(), &ir);
        let total: usize = func.blocks().map(|block| block.ops.len()).sum();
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
