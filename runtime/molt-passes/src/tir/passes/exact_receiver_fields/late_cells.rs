//! Grow an owned module cell block only when an exact method call consumes
//! the maker's live object. Reusable objects and documents without the
//! matching module initializer cannot change its layout.
use super::{BlockId, Maker, ValueId};
use crate::tir::function::{TirFunction, TirModule};
use crate::tir::ops::{AttrValue, OpCode, TirOp};
use crate::tir::types::TirType;
use molt_ir::deterministic_hash::{HashMap, HashSet};
use molt_ir::ir::{GlobalSlotRef, ModuleRegistryIR};
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_ir::tir::names::TirNameId;
use molt_ir::{FunctionId, ModuleId};
use std::collections::{BTreeMap, BTreeSet};

struct Bind {
    row: ModuleId,
    body: usize,
    block: BlockId,
    result: ValueId,
    function_cells: u32,
    words: u32,
    added: u32,
}

#[derive(Default)]
pub(in crate::tir::passes) struct CellRequests<'a> {
    registry: Option<&'a mut ModuleRegistryIR>,
    binds: HashMap<TirNameId, Bind>,
    external: BTreeSet<usize>,
    slots: BTreeMap<(ModuleId, usize, BlockId, ValueId), u32>,
}

impl<'a> CellRequests<'a> {
    pub(in crate::tir::passes) fn new(
        module: &TirModule,
        registry: Option<&'a mut ModuleRegistryIR>,
        external: &HashSet<String>,
        candidates: &super::ExactMembers,
    ) -> Self {
        let Some(registry) = registry else {
            return Self::default();
        };
        let candidate_names: HashSet<_> = candidates.late_modules().collect();
        if candidate_names.is_empty() {
            return Self::default();
        }
        let owners: HashMap<_, _> = module
            .functions
            .iter()
            .enumerate()
            .map(|(index, f)| (f.name.as_str(), index))
            .collect();
        let mut binds = HashMap::default();
        for (row, entry) in registry.rows_with_ids() {
            let Some(name) = candidates.names().find(&entry.name) else {
                continue;
            };
            if !candidate_names.contains(&name) {
                continue;
            }
            let (Some(words), Some(init)) = (entry.static_cells, entry.init_symbol.as_deref())
            else {
                continue;
            };
            if !external.contains(init)
                && let Some(&body) = owners.get(init)
                && let Some((block, result, function_cells)) =
                    binding(&module.functions[body], &entry.name, words)
            {
                binds.insert(
                    name,
                    Bind {
                        row,
                        body,
                        block,
                        result,
                        words,
                        function_cells,
                        added: 0,
                    },
                );
            }
        }
        Self {
            registry: Some(registry),
            binds,
            external: external
                .iter()
                .filter_map(|name| owners.get(name.as_str()).copied())
                .collect(),
            slots: BTreeMap::new(),
        }
    }

    pub(in crate::tir::passes) fn exclude_cloned_owners(&mut self, origins: &[usize]) {
        // A clone can execute in place of its origin. The maker and bind must
        // have one emitted body that every construction actually executes.
        if self.binds.is_empty() {
            return;
        }
        self.external.extend(origins.iter().copied());
        self.binds
            .retain(|_, bind| !self.external.contains(&bind.body));
    }

    pub(super) fn request(&mut self, maker: &Maker) -> Option<GlobalSlotRef<&str>> {
        if self.external.contains(&maker.body) {
            return None;
        }
        let registry = self.registry.as_deref()?;
        let bind = self.binds.get_mut(&maker.module)?;
        let module = bind.row;
        let site = (module, maker.body, maker.block, maker.value);
        let index = match self.slots.entry(site) {
            std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::btree_map::Entry::Vacant(e) => {
                let index = bind.words.checked_add(bind.added)?;
                index.checked_add(1)?;
                bind.added += 1;
                e.insert(index)
            }
        };
        Some(GlobalSlotRef {
            module: registry.row(module).name.as_str(),
            index: *index,
            cell: true,
            init_once: true,
        })
    }

    pub(in crate::tir::passes) fn publish(
        self,
        module: &mut TirModule,
        changed: &mut BTreeSet<FunctionId>,
    ) {
        let Some(registry) = self.registry else {
            return;
        };
        for ((owner, body, block, value), index) in self.slots {
            let f = &mut module.functions[body];
            // A failing maker or initialization transfers at the
            // initialization's check without publishing its result. Both new
            // operations run on that check's normal continuation.
            let (check_block, check) = super::publication_check(f, value)
                .expect("admitted maker keeps its checked initialization");
            let creation = f
                .block(block)
                .ops
                .iter()
                .find(|op| op.results == [value])
                .expect("admitted maker remains in its block")
                .clone();
            let base = f.fresh_value();
            f.value_types.insert(base, TirType::I64);
            let owner = &registry.row(owner).name;
            let module_name = f.intern_name(owner);
            let mut address = TirOp::new(OpCode::StaticCellBase, vec![], vec![base]);
            address.set_name(Some(module_name));
            address.inherit_source_from(&creation);
            let mut store = TirOp::new(OpCode::StaticCellSet, vec![base, value], vec![]);
            store.set_global_slot(Some(GlobalSlotRef {
                module: module_name,
                index,
                cell: true,
                init_once: true,
            }));
            store.inherit_source_from(&creation);
            let ops = &mut f.block_mut(check_block).ops;
            ops.splice(check + 1..check + 1, [address, store]);
            changed.insert(module.ids[body]);
        }
        for bind in self.binds.into_values().filter(|bind| bind.added > 0) {
            let f = &mut module.functions[bind.body];
            let count = f.fresh_value();
            f.value_types.insert(count, TirType::I64);
            let ops = &mut f.block_mut(bind.block).ops;
            let at = ops
                .iter()
                .position(|op| op.results == [bind.result])
                .expect("admitted cell bind remains in its block");
            // The previous constant may have other uses after CSE.
            let mut length = TirOp::new(OpCode::ConstInt, vec![], vec![count]);
            length.attrs.insert(
                "value".into(),
                AttrValue::Int(i64::from(bind.function_cells + bind.added)),
            );
            length.inherit_source_from(&ops[at]);
            ops[at].operands[3] = count;
            ops.insert(at, length);
            registry.set_static_cell_count(bind.row, bind.words + bind.added);
            changed.insert(module.ids[bind.body]);
        }
    }
}

/// Locate the call that binds this very module's static block. A count with
/// any other producer, or a second bind in this initializer, leaves it closed.
fn binding(f: &TirFunction, owner: &str, words: u32) -> Option<(BlockId, ValueId, u32)> {
    let owner = f.names().find(owner)?;
    let mut calls = f
        .block_entries()
        .flat_map(|(id, b)| b.ops.iter().map(move |op| (id, op)))
        .filter(|(_, op)| op.runtime == Some(RuntimeFn::StaticCellsBind));
    let (block, call) = calls.next()?;
    let ([_, base, _, count], [result]) = (&call.operands[..], &call.results[..]) else {
        return None;
    };
    if calls.next().is_some() {
        return None;
    }
    let mut module_base = false;
    let mut function_cells = None;
    for op in f.blocks().flat_map(|b| &b.ops) {
        if op.results == [*base] && op.opcode == OpCode::StaticCellBase {
            module_base = op.name_id() == Some(owner);
        }
        if op.results == [*count]
            && op.opcode == OpCode::ConstInt
            && let Some(AttrValue::Int(value)) = op.attrs.get("value")
        {
            function_cells = u32::try_from(*value).ok().filter(|n| *n <= words);
        }
    }
    module_base.then_some((block, *result, function_cells?))
}
