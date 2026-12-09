use molt_ir::deterministic_hash::{HashMap, HashSet};
use molt_ir::tir::names::{TirNameId, TirNameInterner};

use crate::tir::blocks::BlockId;
use crate::tir::function::TirFunction;
use crate::tir::op_kinds_generated::{
    SimpleIrVarFieldRole, opcode_canonical_kind_table, simpleir_var_field_role_table,
};
use crate::tir::values::ValueId;

/// One allocation authority for SimpleIR value and storage transports.
/// Authored stream spellings are provenance, not SSA identity: moving a
/// definition must never overwrite a different, still-live ValueId.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SimpleValueNames {
    value_names: HashMap<ValueId, String>,
    source_names: HashMap<ValueId, String>,
    ambiguous_source_names: HashSet<String>,
    local_slots: HashMap<TirNameId, String>,
    block_arg_slots: HashMap<BlockId, Vec<String>>,
}

impl SimpleValueNames {
    pub fn for_function(func: &TirFunction) -> Self {
        let mut names = Self::default();
        let mut occupied = HashSet::default();
        let mut values = Vec::new();
        let mut slots = Vec::new();
        let mut blocks: Vec<_> = func.block_ids().collect();
        blocks.sort_unstable_by_key(|id| id.0);

        // ABI parameter names are fixed. Mutable locals of the same spelling
        // receive separate storage below; no entry snapshot or copy shim is
        // needed to keep the incoming parameter value alive across a rebind.
        if let Some(entry) = func.get_block(func.entry_block) {
            for (index, arg) in entry.args.iter().enumerate() {
                if let Some(name) = func.param_names.get(index) {
                    assert!(
                        occupied.insert(name.clone()),
                        "duplicate ABI parameter name: {name}"
                    );
                    names.value_names.insert(arg.id, name.clone());
                    names.source_names.insert(arg.id, name.clone());
                }
            }
        }
        let empty = func.names().find("");
        let none = func.names().find("none");
        for bid in &blocks {
            let block = func.block(*bid);
            values.extend(block.args.iter().map(|arg| arg.id));
            for op in &block.ops {
                values.extend(op.results.iter().copied());
                for (index, &result) in op.results.iter().enumerate() {
                    let source = op.simple_ir_result_name(index).or_else(|| {
                        (op.results.len() == 1)
                            .then(|| op.simple_ir_out())
                            .flatten()
                    });
                    if let Some(name) = source
                        && source != empty
                        && source != none
                    {
                        names
                            .source_names
                            .insert(result, func.names().resolve(name).to_owned());
                    }
                }
                let kind = op.origin.or_else(|| opcode_canonical_kind_table(op.opcode));
                if kind.is_some_and(|kind| {
                    simpleir_var_field_role_table(kind) == SimpleIrVarFieldRole::Definition
                }) && let Some(var) = op.simple_ir_var()
                {
                    slots.push(var.name);
                }
            }
        }
        values.sort_unstable_by_key(|id| id.0);
        values.dedup();

        // Reserve authored spellings before minting any suffix, so allocation
        // cannot steal a later producer's requested name. Source metadata is
        // kept separately even when its emitted value name must change.
        let mut reserved = occupied.clone();
        reserved.extend(names.source_names.values().cloned());
        slots.sort_unstable_by_key(|&slot| func.names().resolve(slot));
        slots.dedup();
        reserved.extend(
            slots
                .iter()
                .map(|&slot| func.names().resolve(slot).to_owned()),
        );
        let mut source_owners = HashMap::default();
        for (&value, source) in &names.source_names {
            if source_owners.insert(source, value).is_some() {
                names.ambiguous_source_names.insert(source.clone());
            }
        }
        for slot in slots {
            let authored = func.names().resolve(slot);
            let transport = if occupied.insert(authored.to_owned()) {
                authored.to_owned()
            } else {
                Self::allocate_fresh(&format!("_slot_{authored}"), &mut reserved)
            };
            occupied.insert(transport.clone());
            names.local_slots.insert(slot, transport);
        }
        for bid in blocks {
            let count = func.block(bid).args.len();
            let mut slots = Vec::with_capacity(count);
            for index in 0..count {
                let preferred = Self::canonical_block_arg_slot(bid, index);
                let transport = if reserved.insert(preferred.clone()) {
                    preferred
                } else {
                    Self::allocate_fresh(&preferred, &mut reserved)
                };
                occupied.insert(transport.clone());
                slots.push(transport);
            }
            names.block_arg_slots.insert(bid, slots);
        }
        for id in values {
            if names.value_names.contains_key(&id) {
                continue;
            }
            let transport = match names.source_names.get(&id) {
                Some(source) if occupied.insert(source.clone()) => source.clone(),
                _ => {
                    let canonical = Self::canonical_value_name(id);
                    if reserved.insert(canonical.clone()) {
                        canonical
                    } else {
                        Self::allocate_fresh(&canonical, &mut reserved)
                    }
                }
            };
            occupied.insert(transport.clone());
            reserved.insert(transport.clone());
            names.value_names.insert(id, transport);
        }
        names
    }

    fn allocate_fresh(base: &str, reserved: &mut HashSet<String>) -> String {
        for suffix in 0u64.. {
            let candidate = format!("{base}_c{suffix}");
            if reserved.insert(candidate.clone()) {
                return candidate;
            }
        }
        unreachable!("SimpleIR name space exhausted")
    }

    pub fn value_name(&self, id: ValueId) -> String {
        self.value_names
            .get(&id)
            .cloned()
            .unwrap_or_else(|| Self::canonical_value_name(id))
    }

    /// Authored input-stream identity, never a synthesized transport name.
    /// Consumers projecting facts back to that input must reject ambiguous
    /// source names rather than select one of their distinct SSA definitions.
    pub fn source_value_name(&self, id: ValueId) -> Option<&str> {
        self.source_names.get(&id).map(String::as_str)
    }

    pub fn ambiguous_source_names(&self) -> impl Iterator<Item = &str> {
        self.ambiguous_source_names.iter().map(String::as_str)
    }

    pub fn source_name_is_ambiguous(&self, name: &str) -> bool {
        self.ambiguous_source_names.contains(name)
    }

    /// The input stream's name when known, otherwise a synthetic value name.
    /// This is only a fact-projection key; code emission uses value_name.
    pub fn source_or_value_name(&self, id: ValueId) -> String {
        self.source_value_name(id)
            .map(str::to_string)
            .unwrap_or_else(|| self.value_name(id))
    }

    pub fn local_slot(&self, source: TirNameId, names: &TirNameInterner) -> String {
        self.local_slots
            .get(&source)
            .cloned()
            .unwrap_or_else(|| names.resolve(source).to_owned())
    }

    #[cfg(test)]
    pub(super) fn for_block_arg_slots(block_arg_slots: HashMap<BlockId, Vec<String>>) -> Self {
        Self {
            block_arg_slots,
            ..Self::default()
        }
    }

    pub fn block_arg_slot(&self, block: BlockId, index: usize) -> String {
        self.block_arg_slots(block)[index].clone()
    }

    pub fn block_arg_slots(&self, block: BlockId) -> &[String] {
        self.block_arg_slots
            .get(&block)
            .unwrap_or_else(|| panic!("missing block-argument slots for {block}"))
    }

    pub fn canonical_value_name(id: ValueId) -> String {
        format!("_v{}", id.0)
    }

    pub fn canonical_block_arg_slot(block: BlockId, index: usize) -> String {
        format!("_bb{}_arg{}", block.0, index)
    }
}
