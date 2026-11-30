//! Bottom-up **interprocedural function summaries** (Tier-0 substrate **S4**).
//!
//! A [`FunctionSummary`] is the compact, callee-side fact the interprocedural
//! tier reads at each call site: is the callee a leaf, how big is it (the inline
//! cost input), and what type does it return (the IPSCCP / return-type
//! backpropagation seed).
//!
//! This is the minimal, sound summary set S4 needs to stand up the module phase
//! and replace the native leaf scan. The richer slots the IPO tier will add
//! (does-not-capture-param[i] for IP-escape E3, is-pure for CSE/LICM of user
//! calls) extend [`FunctionSummary`] when those arcs land; they are intentionally
//! *not* fabricated here, because an unsound `is_pure=true` would miscompile.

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
    /// Collect body-local facts by function row. These facts do not depend
    /// on a callee summary, so this query does not request SCC order.
    pub fn compute(module: &TirModule, call_graph: &CallGraph) -> ModuleSummaries {
        let mut summaries = vec![None; module.table.len()];
        for (&id, func) in module.ids.iter().zip(&module.functions) {
            summaries[id.index()] = Some(FunctionSummary {
                is_leaf: !call_graph.makes_any_call(id),
                op_count: spliced_op_count(func),
                return_type: func.return_type.clone(),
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
