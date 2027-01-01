use std::sync::Arc;

use crate::deterministic_hash::HashMap;

use super::blocks::{BlockId, LoopBreakKind, LoopRole, TirBlock};
use super::names::{TirNameId, TirNameInterner, TirNameRemap};
use super::op_kinds_generated::{
    opcode_is_exception_handler_region_table, opcode_is_lowered_state_machine_body_table,
};
use super::types::TirType;
use super::values::{TirValue, ValueId};
use crate::ir::{ExecutionContextPolicy, FunctionReturnAbi, ParameterCustody};

mod block_retention;
mod block_store;
use block_store::BlockStore;
pub(super) use block_store::OrderedBlocks;

/// Spill area and final byte size of a suspended activation's frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct StatefulFrameLayout {
    /// Byte offset at which the split starts storing spilled values.
    pub spill_base: i64,
    /// Byte size read by task constructors before calling the poll.
    pub frame_size: i64,
}

/// Whether the terminal drop plan owns this body's reference-count
/// operations. A body enters TIR `Unplaced`, or `Placed` when its wire states
/// `drop_inserted`. The terminal drop phase admits only an `Unplaced` body
/// and moves it to `Placed` once (design 20).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleasePlacement {
    #[default]
    Unplaced,
    Placed,
}

/// Lifetime placement owned by a function. The exception-region pass can run
/// independently before full placement, and each stage runs at most once.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct DropPlacement {
    /// Whether the terminal plan owns all reference-count operations here.
    pub releases: ReleasePlacement,
    /// The raise and handler regions already own their local drops.
    pub exception_regions: bool,
}

impl DropPlacement {
    pub fn is_empty(&self) -> bool {
        !self.is_placed() && !self.exception_regions
    }

    /// The terminal plan owns all reference-count operations in this body.
    pub fn is_placed(&self) -> bool {
        self.releases == ReleasePlacement::Placed
    }
}

/// Placement status for frame homes with and without owning references.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct FrameHomePlacement {
    pub owned: bool,
    pub unowned: bool,
}

impl FrameHomePlacement {
    pub fn is_empty(&self) -> bool {
        !self.owned && !self.unowned
    }
}

/// A function in TIR: a collection of basic blocks in SSA form.
///
/// Rollback rule ([`TirFunction::restore`]): every field except `declines`
/// states a fact about the body, so a rollback reverts it with the body, and
/// a pass that writes one counts the write in its stats (drop insertion
/// counts `drop_placement` as a fact change), so a run that writes it never
/// nets zero. `declines` alone observes the run, not the body: a rollback
/// keeps it, and recording one is not a change.
#[derive(Debug, Clone, PartialEq)]
pub struct TirFunction {
    pub name: String,
    pub(super) names: Arc<TirNameInterner>,
    /// Frozen callable ABI; type refinement and body optimization preserve it.
    pub return_abi: FunctionReturnAbi,
    /// Target-neutral execution-context ABI preserved through cached TIR and
    /// every SimpleIR relift.
    pub execution_context: ExecutionContextPolicy,
    /// How much machine code the body is worth, carried from its `FunctionIR`
    /// through cached TIR and every relift.
    pub code_temperature: crate::ir::CodeTemperature,
    /// Python code or C-module glue (HF-1035).
    pub execution_kind: crate::ir::ExecutionKind,
    /// Original parameter names, aligned 1:1 with `param_types` and the entry
    /// block arguments. These are preserved through the TIR round-trip so
    /// backends do not have to recover parameter identity from synthetic
    /// `load_param` temporaries.
    pub param_names: Vec<String>,
    /// Parameter types (mapped 1:1 to entry block arguments).
    pub param_types: Vec<TirType>,
    /// The exact scalar type each parameter holds on every entry, one per
    /// parameter (`DynBox` where nothing is proven), or empty for a body any
    /// caller may enter. Only the type flow gives a specialized clone these
    /// facts, and only proven call sites whose arguments have these types
    /// enter it (design 78, sections 3.3 and 3.7). An annotation admits
    /// subclasses, so it never produces one.
    pub exact_param_types: Vec<TirType>,
    /// Return type of this function.
    pub return_type: TirType,
    /// Contiguous blocks with stable function-local identities.
    pub(super) blocks: BlockStore,
    /// The entry block of this function.
    pub entry_block: BlockId,
    /// Counter for allocating fresh ValueIds.
    pub next_value: u32,
    /// Counter for allocating fresh BlockIds.
    pub next_block: u32,
    pub stateful_frame_layout: Option<StatefulFrameLayout>,
    pub drop_placement: DropPlacement,
    pub frame_home_placement: FrameHomePlacement,
    pub(super) codegen_partition: bool,
    pub(super) entries_resolved: bool,
    pub(super) frame_locals_exposed: bool,
    pub(super) parameter_custody: Box<[ParameterCustody]>,
    /// Source file for diagnostics and fact-graph locations.
    pub source_file: Option<String>,
    /// Canonical refined type facts for SSA values that are not block
    /// arguments. Block arguments still carry their type on `TirValue`; this
    /// map mirrors those entries so passes have one function-owned query
    /// surface for every `ValueId`.
    pub value_types: HashMap<ValueId, TirType>,
    /// Set to `true` during lift when the function contains TryStart/TryEnd
    /// or StateBlockStart/StateBlockEnd ops.  When true, aggressive
    /// optimization passes (DCE, SCCP, type refinement, type guard hoist)
    /// must be conservative around exception regions to preserve correctness.
    pub has_exception_handling: bool,
    /// Mapping from TIR BlockId.0 → original SimpleIR label value.
    /// Populated during forward conversion (SimpleIR → TIR) so the
    /// back-conversion can emit labels with the original IDs that ops like
    /// `check_exception`, `jump`, and `br_if` reference via `state_blocks`.
    pub label_id_map: crate::deterministic_hash::HashMap<u32, i64>,
    /// Structural loop roles for blocks — records which blocks are loop
    /// headers (`loop_start`) or loop ends (`loop_end`) so the back-conversion
    /// can re-emit these markers for downstream backends (Cranelift, WASM).
    pub loop_roles: HashMap<BlockId, LoopRole>,
    /// Mapping from loop header block -> matching loop-end block from the
    /// original structured SimpleIR.
    pub loop_pairs: HashMap<BlockId, BlockId>,
    /// Mapping from loop header block -> original loop-break polarity.
    pub loop_break_kinds: HashMap<BlockId, LoopBreakKind>,
    /// Mapping from loop header block -> CFG block that owns the original
    /// `loop_break_if_*` test in SimpleIR. This lets later lowering reuse the
    /// real loop condition block instead of rediscovering it heuristically.
    pub loop_cond_blocks: HashMap<BlockId, BlockId>,
    /// Why readers left proven facts unused here (`decline`): one store.
    pub declines: super::decline::Declines,
}

impl TirFunction {
    /// Roll the body back to `snapshot`, an earlier clone of this function,
    /// and keep every decline recorded since. A decline observes a refusal;
    /// undoing a rewrite does not undo the refusal. The store only grows, so
    /// the current store holds the snapshot's.
    pub fn restore(&mut self, snapshot: TirFunction) {
        let declines = std::mem::take(&mut self.declines);
        *self = snapshot;
        self.declines = declines;
    }

    pub fn names(&self) -> &TirNameInterner {
        &self.names
    }

    pub fn shared_names(&self) -> Arc<TirNameInterner> {
        Arc::clone(&self.names)
    }

    /// Extend the spelling table for this body, retaining the indices already
    /// assigned to its operations.
    pub fn names_mut(&mut self) -> &mut TirNameInterner {
        Arc::make_mut(&mut self.names)
    }

    pub fn intern_name(&mut self, name: &str) -> TirNameId {
        if let Some(names) = Arc::get_mut(&mut self.names) {
            return names.intern(name);
        }
        // A lookup hit must not detach an entire module for one body.
        if let Some(id) = self.names.find(name) {
            return id;
        }
        self.names_mut().intern(name)
    }

    /// Attach a construction pool to a new body before inserting its blocks.
    pub fn with_name_table(mut self, names: TirNameInterner) -> Self {
        assert!(self.names.is_empty(), "body already has a name table");
        self.names = Arc::new(names);
        self
    }

    /// Prepare one relocation table for a body from another name pool.
    pub fn import_names(&mut self, source: &Self) -> Option<TirNameRemap> {
        TirNameRemap::between(&source.names, &mut self.names)
    }

    /// Iterate over the function's blocks. Sort by `BlockId` when order matters.
    pub fn blocks(&self) -> impl Iterator<Item = &TirBlock> + Clone {
        self.blocks.rows.iter()
    }

    /// Stack places belong to the activation, including across link and finish.
    /// The instruction result identifies the place, not its current payload.
    pub fn activation_places(&self) -> impl Iterator<Item = ValueId> + '_ {
        self.blocks()
            .flat_map(|block| &block.ops)
            .filter(|op| op.reserves_activation_place())
            .flat_map(|op| op.results.iter().copied())
    }

    pub fn blocks_mut(&mut self) -> impl Iterator<Item = &mut TirBlock> {
        self.blocks.rows.iter_mut()
    }

    /// Edit blocks with access to the function name for diagnostics.
    pub fn blocks_mut_with_name(&mut self) -> (&str, impl Iterator<Item = &mut TirBlock>) {
        (&self.name, self.blocks.rows.iter_mut())
    }

    pub fn block_ids(&self) -> impl Iterator<Item = BlockId> {
        self.blocks.ids()
    }

    /// Snapshot ids in canonical order before a rewrite assigns fresh
    /// identities. Physical order can change after an unrelated removal.
    pub fn ordered_block_ids(&self) -> Vec<BlockId> {
        self.blocks.ordered_ids()
    }

    pub(super) fn ordered_blocks(&self) -> OrderedBlocks<'_> {
        self.blocks.ordered()
    }

    pub fn block_entries(&self) -> impl Iterator<Item = (BlockId, &TirBlock)> {
        self.blocks.entries()
    }

    pub fn block_entries_mut_with_names(
        &mut self,
    ) -> (
        &TirNameInterner,
        impl Iterator<Item = (BlockId, &mut TirBlock)>,
    ) {
        (&self.names, self.blocks.entries_mut())
    }

    pub fn block_entries_mut(&mut self) -> impl Iterator<Item = (BlockId, &mut TirBlock)> {
        self.blocks.entries_mut()
    }

    pub fn block_count(&self) -> usize {
        self.blocks.rows.len()
    }

    pub fn get_block(&self, id: BlockId) -> Option<&TirBlock> {
        self.blocks.get(id)
    }

    pub fn get_block_mut(&mut self, id: BlockId) -> Option<&mut TirBlock> {
        self.blocks.get_mut(id)
    }

    #[track_caller]
    pub fn block(&self, id: BlockId) -> &TirBlock {
        let Some(block) = self.get_block(id) else {
            panic!("missing TIR block {id:?} in {}", self.name);
        };
        block
    }

    pub fn block_mut(&mut self, id: BlockId) -> &mut TirBlock {
        self.get_block_mut(id)
            .unwrap_or_else(|| panic!("missing TIR block {id:?}"))
    }

    /// Edit a block and the function's value type facts together.
    pub fn get_block_mut_with_value_types(
        &mut self,
        id: BlockId,
    ) -> Option<(&mut TirBlock, &mut HashMap<ValueId, TirType>)> {
        let block = self.blocks.get_mut(id)?;
        Some((block, &mut self.value_types))
    }

    /// Entry arguments paired with their declared and proven parameter types.
    pub fn entry_arguments_with_types_mut(
        &mut self,
    ) -> impl Iterator<Item = (&mut TirValue, &TirType, Option<&TirType>)> {
        let exact_types = &self.exact_param_types;
        self.blocks
            .get_mut(self.entry_block)
            .into_iter()
            .flat_map(|block| &mut block.args)
            .zip(&self.param_types)
            .enumerate()
            .map(move |(index, (argument, declared))| (argument, declared, exact_types.get(index)))
    }

    pub fn contains_block(&self, id: BlockId) -> bool {
        self.get_block(id).is_some()
    }

    pub fn insert_block(&mut self, block: TirBlock) -> Option<TirBlock> {
        self.blocks.insert(block)
    }

    pub fn remove_block(&mut self, id: BlockId) -> Option<TirBlock> {
        self.blocks.remove(id)
    }

    pub fn clear_blocks(&mut self) {
        self.blocks.clear();
    }

    /// Replace the block set with an iterator owned by the caller.
    pub fn replace_blocks(&mut self, blocks: impl IntoIterator<Item = TirBlock>) {
        self.blocks = BlockStore::from(blocks.into_iter().collect::<Vec<_>>());
    }

    pub fn get_or_insert_block_with(
        &mut self,
        id: BlockId,
        make_block: impl FnOnce() -> TirBlock,
    ) -> &mut TirBlock {
        self.blocks.get_or_insert_with(id, make_block)
    }

    /// Number of operations the backend walks, including one terminator per block.
    pub fn operation_count(&self) -> usize {
        self.blocks
            .rows
            .iter()
            .map(|block| block.ops.len() + 1)
            .sum()
    }

    pub fn is_codegen_partition(&self) -> bool {
        self.codegen_partition
    }

    pub fn set_codegen_partition(&mut self, partition: bool) {
        self.codegen_partition = partition;
    }

    /// Whether only resolved call sites enter this body.
    pub fn entries_resolved(&self) -> bool {
        self.entries_resolved
    }

    /// Whether an observer can rebind locals or close the suspended activation.
    pub fn frame_locals_exposed(&self) -> bool {
        self.frame_locals_exposed
    }

    pub fn set_frame_locals_exposed(&mut self, exposed: bool) {
        self.frame_locals_exposed = exposed;
    }

    /// Custody of the parameter at `position` of the declared signature, for a
    /// body and an extern declaration alike. Empty means every parameter borrows.
    pub fn parameter_custody(&self, position: usize) -> ParameterCustody {
        if self.parameter_custody.is_empty() {
            ParameterCustody::Borrowed
        } else {
            self.parameter_custody[position]
        }
    }

    /// The canonical declared vector, empty for a fully borrowed signature.
    pub fn parameter_custody_for_signature(&self) -> &[ParameterCustody] {
        &self.parameter_custody
    }

    pub fn set_parameter_custody(&mut self, custody: &[ParameterCustody]) {
        assert!(
            custody.is_empty() || custody.len() == self.param_types.len(),
            "{}: parameter custody must name every parameter",
            self.name
        );
        self.parameter_custody = if custody.contains(&ParameterCustody::Transferred) {
            custody.into()
        } else {
            Default::default()
        };
    }

    /// Create a new function with a single empty entry block.
    pub fn new(
        name: String,
        param_types: Vec<TirType>,
        return_type: TirType,
        return_abi: FunctionReturnAbi,
    ) -> Self {
        use super::blocks::Terminator;

        let entry_id = BlockId(0);
        let mut next_value = 0u32;

        // Create block arguments for the entry block matching param types.
        let args: Vec<TirValue> = param_types
            .iter()
            .map(|ty| {
                let id = ValueId(next_value);
                next_value += 1;
                TirValue { id, ty: ty.clone() }
            })
            .collect();

        let entry = TirBlock {
            id: entry_id,
            args,
            ops: Vec::new(),
            terminator: Terminator::Unreachable,
        };

        let param_names = (0..param_types.len())
            .map(|idx| format!("p{idx}"))
            .collect();
        let mut function = Self::empty(name, param_names, param_types, return_type, return_abi);
        function
            .value_types
            .extend(entry.args.iter().map(|arg| (arg.id, arg.ty.clone())));
        function.insert_block(entry);
        function.next_value = next_value;
        function.next_block = 1;
        function
    }

    /// Assemble a lifted body with the signature and parameter labels from its source.
    pub fn from_ssa(
        source: &crate::FunctionIR,
        ssa: super::ssa::SsaOutput,
        entry: BlockId,
        param_types: Vec<TirType>,
    ) -> Self {
        let mut function = Self::empty(
            source.name.clone(),
            source.params.clone(),
            param_types,
            TirType::DynBox,
            source.return_abi,
        );
        function.execution_context = source.execution_context;
        function.code_temperature = source.code_temperature;
        function.execution_kind = source.execution_kind;
        function.source_file = source
            .source_file
            .as_ref()
            .filter(|path| !path.is_empty())
            .cloned();
        function.codegen_partition = source.codegen_partition;
        function.entries_resolved = source.entries_resolved;
        function.frame_locals_exposed = source.frame_locals_exposed;
        function.set_parameter_custody(&source.parameter_custody);
        function.entry_block = entry;
        function.next_value = ssa.next_value;
        function.value_types = ssa.types;
        function.names = Arc::new(ssa.names);
        function.has_exception_handling =
            ssa.blocks.iter().flat_map(|block| &block.ops).any(|op| {
                super::op_kinds_generated::opcode_sets_exception_handling_table(op.opcode)
            });
        function.replace_blocks(ssa.blocks);
        function.next_block = function.block_count() as u32;
        function
    }

    fn empty(
        name: String,
        param_names: Vec<String>,
        param_types: Vec<TirType>,
        return_type: TirType,
        return_abi: FunctionReturnAbi,
    ) -> Self {
        Self {
            name,
            names: Arc::default(),
            return_abi,
            execution_context: ExecutionContextPolicy::None,
            code_temperature: Default::default(),
            execution_kind: Default::default(),
            param_names,
            param_types,
            exact_param_types: Vec::new(),
            return_type,
            blocks: BlockStore::default(),
            entry_block: BlockId(0),
            next_value: 0,
            next_block: 0,
            stateful_frame_layout: None,
            drop_placement: DropPlacement::default(),
            frame_home_placement: FrameHomePlacement::default(),
            codegen_partition: false,
            entries_resolved: false,
            frame_locals_exposed: false,
            parameter_custody: Box::default(),
            source_file: None,
            value_types: HashMap::default(),
            has_exception_handling: false,
            label_id_map: HashMap::default(),
            loop_roles: HashMap::default(),
            loop_pairs: HashMap::default(),
            loop_break_kinds: HashMap::default(),
            loop_cond_blocks: HashMap::default(),
            declines: super::decline::Declines::default(),
        }
    }

    /// Allocate a fresh ValueId.
    pub fn fresh_value(&mut self) -> ValueId {
        let id = ValueId(self.next_value);
        self.next_value += 1;
        id
    }

    /// Allocate a fresh BlockId.
    pub fn fresh_block(&mut self) -> BlockId {
        let id = BlockId(self.next_block);
        self.next_block = self
            .next_block
            .checked_add(1)
            .expect("TIR block ids exhausted");
        id
    }

    /// Move the structural loop boundaries that describe a block's original
    /// terminator to the fresh block that now executes it. Loop headers and
    /// incoming labels still name the entry side of the split.
    pub fn move_loop_terminator(&mut self, from: BlockId, to: BlockId) {
        for boundary in self
            .loop_cond_blocks
            .values_mut()
            .chain(self.loop_pairs.values_mut())
        {
            if *boundary == from {
                *boundary = to;
            }
        }
        self.move_loop_end(from, to);
    }

    /// Move terminators from original blocks to distinct fresh continuations
    /// after a batch of splits. The map contains only the final destination
    /// for each original block, so loop metadata needs one traversal.
    pub fn remap_loop_terminators(&mut self, moved: &HashMap<BlockId, BlockId>) {
        if moved.is_empty() {
            return;
        }
        for boundary in self
            .loop_cond_blocks
            .values_mut()
            .chain(self.loop_pairs.values_mut())
        {
            if let Some(&target) = moved.get(boundary) {
                *boundary = target;
            }
        }
        for (&from, &to) in moved {
            self.move_loop_end(from, to);
        }
    }

    fn move_loop_end(&mut self, from: BlockId, to: BlockId) {
        if self.loop_roles.get(&from) == Some(&LoopRole::LoopEnd) {
            self.loop_roles.remove(&from);
            self.loop_roles.insert(to, LoopRole::LoopEnd);
        }
    }

    /// True iff the function contains real exception **handler** regions —
    /// `TryStart`/`TryEnd` (a `try`/`except`) or `StateBlockStart`/
    /// `StateBlockEnd` (a generator/async state region).
    ///
    /// This is deliberately narrower than the [`has_exception_handling`] flag,
    /// which is *also* set by [`CheckException`](super::ops::OpCode::CheckException)
    /// observation ops. A `CheckException` in a function with no handler merely
    /// propagates a pending exception to the function's exception EXIT (a
    /// return-with-pending); it is not a handler. After the frontend's universal
    /// exception-observation change (`ab323ec10`) virtually every real function
    /// carries `CheckException`, so `has_exception_handling` is almost always
    /// true — too coarse for passes whose only hazard is a true handler region.
    ///
    /// Passes that are unsafe **only** around handler regions (the TIR inliner:
    /// splicing across a `try` boundary needs handler-label remapping that this
    /// arc does not perform) gate on this predicate. Passes that must stay
    /// conservative around *any* exception edge (e.g. the augmented-CFG
    /// predecessor consumers) keep using `has_exception_handling`.
    ///
    /// [`has_exception_handling`]: TirFunction::has_exception_handling
    pub fn has_exception_handlers(&self) -> bool {
        self.blocks.rows.iter().any(|block| {
            block
                .ops
                .iter()
                .any(|op| opcode_is_exception_handler_region_table(op.opcode))
        })
    }

    /// Whether physical parameter zero receives the function's captured tuple.
    pub fn has_closure_parameter(&self) -> bool {
        self.param_names
            .first()
            .is_some_and(|name| name == crate::MOLT_CLOSURE_PARAM_NAME)
    }

    /// True for a coroutine/generator poll activation with saved-state dispatch.
    /// Resume edges belong to the CFG. Persistence belongs to explicit frame
    /// stores/loads; terminal DropInsertion exposes suspension as ordinary
    /// returns and releases invocation-local owners through the shared analysis.
    pub fn has_state_machine(&self) -> bool {
        use super::blocks::Terminator;
        self.blocks.rows.iter().any(|block| {
            // The `state_switch` dispatch is now a first-class `StateDispatch`
            // terminator (not a body op), so detect it there; the suspend ops
            // (`StateYield`/`StateTransition`/`Chan*Yield`) remain body ops.
            // AllocTask only constructs a generator/coroutine and is not
            // evidence that the containing function itself is re-entrant.
            matches!(block.terminator, Terminator::StateDispatch { .. })
                || block
                    .ops
                    .iter()
                    .any(|op| opcode_is_lowered_state_machine_body_table(op.opcode))
        })
    }
}

/// What a fact about every caller, writer or observer of a module can rest on.
/// The caller of the module pipeline states it there, and the pipeline sets it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleReach {
    /// The module and its extern rows are all the code of the program.
    Program,
    /// Any program can link the module, so its bodies are not all the code.
    Open,
}

/// A module: a collection of TIR functions.
///
/// `table` is the function table of the document the module came from,
/// bodies and extern rows alike; `ids[i]` is the row of `functions[i]`
/// (HF-847 slice 1). Call edges name callees by those ids.
#[derive(Debug, Clone)]
pub struct TirModule {
    pub reach: ModuleReach,
    names: Arc<TirNameInterner>,
    pub name: String,
    pub functions: Vec<TirFunction>,
    pub table: crate::FunctionTable,
    pub ids: Vec<crate::FunctionId>,
}

impl TirModule {
    /// A module whose table is exactly its bodies, in order: `functions[i]`
    /// is row `i`. A document with extern rows uses [`Self::from_document`].
    pub fn with_own_table(name: impl Into<String>, mut functions: Vec<TirFunction>) -> Self {
        let table = crate::FunctionTable::from_rows(functions.iter().map(|function| {
            (
                function.name.as_str(),
                crate::function_table::FunctionRowKind::Body,
            )
        }));
        let ids = (0..functions.len())
            .map(crate::FunctionId::from_index)
            .collect();
        Self {
            reach: ModuleReach::Program,
            names: Self::merge_names(&mut functions),
            name: name.into(),
            functions,
            table,
            ids,
        }
    }

    /// A module over `table` holding the bodies `functions`, each with its row.
    pub fn from_document(
        name: impl Into<String>,
        table: crate::FunctionTable,
        functions: Vec<(crate::FunctionId, TirFunction)>,
    ) -> Self {
        let (ids, mut functions): (Vec<_>, Vec<_>) = functions.into_iter().unzip();
        Self {
            reach: ModuleReach::Program,
            names: Self::merge_names(&mut functions),
            name: name.into(),
            functions,
            table,
            ids,
        }
    }

    pub fn names(&self) -> &TirNameInterner {
        &self.names
    }

    pub fn shared_names(&self) -> Arc<TirNameInterner> {
        Arc::clone(&self.names)
    }

    /// Merge locally extended name tables before module-wide name comparisons.
    pub fn reconcile_names(&mut self) {
        self.names = Self::merge_names(&mut self.functions);
    }

    fn merge_names(functions: &mut [TirFunction]) -> Arc<TirNameInterner> {
        if let Some(first) = functions.first()
            && functions
                .iter()
                .all(|body| Arc::ptr_eq(&first.names, &body.names))
        {
            return Arc::clone(&first.names);
        }

        let mut names = TirNameInterner::default();
        let mut relocations = HashMap::default();
        for body in functions.iter_mut().filter(|body| !body.names.is_empty()) {
            let remap = relocations
                .entry(Arc::as_ptr(&body.names))
                .or_insert_with(|| names.import(&body.names));
            for op in body.blocks_mut().flat_map(|block| &mut block.ops) {
                op.remap_names(remap);
            }
        }
        let names = Arc::new(names);
        for body in functions {
            body.names = Arc::clone(&names);
        }
        names
    }

    /// Row -> body index, for the rows that have a body in this module.
    pub fn body_index(&self) -> Vec<Option<usize>> {
        let mut index = vec![None; self.table.len()];
        for (position, id) in self.ids.iter().enumerate() {
            index[id.index()] = Some(position);
        }
        index
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tir::blocks::{BlockId, Terminator};
    use crate::tir::ops::TirOp;
    use crate::tir::types::TirType;
    use crate::tir::values::ValueId;

    #[test]
    fn name_identity_survives_hits_and_prefix_imports_but_not_reordering() {
        let make = || {
            TirFunction::new(
                "body".into(),
                vec![],
                TirType::None,
                crate::FunctionReturnAbi::Void,
            )
        };
        let mut original = make();
        let a = original.intern_name("a");
        let b = original.intern_name("b");
        let mut copy = original.clone();
        assert_eq!(copy.intern_name("a"), a);
        assert!(Arc::ptr_eq(&copy.names, &original.names));
        copy.intern_name("c");
        assert_ne!(copy, original);
        assert!(original.names().find("c").is_none());
        let extended = copy.shared_names();
        assert!(copy.import_names(&original).is_none());
        assert!(Arc::ptr_eq(&extended, &copy.names));

        let mut shorter = original.clone();
        assert!(shorter.import_names(&copy).is_none());
        assert!(Arc::ptr_eq(&extended, &shorter.names));
        assert_eq!(shorter.names().resolve(b), "b");
        let mut other = make();
        let other_b = other.intern_name("b");
        let other_a = other.intern_name("a");
        assert_ne!(original, other);
        let map = original.import_names(&other).expect("different indices");
        assert_eq!(map.resolve(other_a), a);
        assert_eq!(map.resolve(other_b), b);

        let mut independent = make();
        independent.intern_name("a");
        independent.intern_name("b");
        assert_eq!(independent, original);
        assert!(independent.import_names(&original).is_none());
    }

    #[test]
    fn function_new_creates_entry_block_with_params() {
        let func = TirFunction::new(
            "add".into(),
            vec![TirType::I64, TirType::I64],
            TirType::I64,
            crate::FunctionReturnAbi::Value,
        );

        assert_eq!(func.name, "add");
        assert_eq!(func.entry_block, BlockId(0));
        assert_eq!(func.next_value, 2);
        assert_eq!(func.next_block, 1);

        let entry = func.block(func.entry_block);
        assert_eq!(entry.args.len(), 2);
        assert_eq!(entry.args[0].ty, TirType::I64);
        assert_eq!(entry.args[1].id, ValueId(1));
    }

    #[test]
    fn function_fresh_ids_increment() {
        let mut func = TirFunction::new(
            "f".into(),
            vec![],
            TirType::None,
            crate::FunctionReturnAbi::Void,
        );
        let v0 = func.fresh_value();
        let v1 = func.fresh_value();
        assert_eq!(v0, ValueId(0));
        assert_eq!(v1, ValueId(1));

        let b1 = func.fresh_block();
        let b2 = func.fresh_block();
        assert_eq!(b1, BlockId(1));
        assert_eq!(b2, BlockId(2));
    }

    #[test]
    fn function_with_multiple_blocks() {
        let mut func = TirFunction::new(
            "branch_example".into(),
            vec![TirType::Bool],
            TirType::I64,
            crate::FunctionReturnAbi::Value,
        );

        // Create two successor blocks.
        let then_id = func.fresh_block();
        let else_id = func.fresh_block();

        let ret_val_then = func.fresh_value();
        let ret_val_else = func.fresh_value();

        let then_block = TirBlock {
            id: then_id,
            args: vec![],
            ops: vec![TirOp::const_int(1, ret_val_then)],
            terminator: Terminator::Return {
                values: vec![ret_val_then],
            },
        };

        let else_block = TirBlock {
            id: else_id,
            args: vec![],
            ops: vec![TirOp::const_int(0, ret_val_else)],
            terminator: Terminator::Return {
                values: vec![ret_val_else],
            },
        };

        // Patch entry block terminator to branch.
        let cond = ValueId(0); // first param
        func.block_mut(func.entry_block).terminator = Terminator::CondBranch {
            cond,
            then_block: then_id,
            then_args: vec![],
            else_block: else_id,
            else_args: vec![],
        };

        func.insert_block(then_block);
        func.insert_block(else_block);

        assert_eq!(func.block_count(), 3);
        assert!(func.contains_block(then_id));
        assert!(func.contains_block(else_id));
    }

    #[test]
    fn module_holds_functions() {
        let f1 = TirFunction::new(
            "a".into(),
            vec![],
            TirType::None,
            crate::FunctionReturnAbi::Void,
        );
        let f2 = TirFunction::new(
            "b".into(),
            vec![TirType::I64],
            TirType::I64,
            crate::FunctionReturnAbi::Value,
        );
        let module = TirModule::with_own_table("test_module", vec![f1, f2]);
        assert_eq!(module.name, "test_module");
        assert_eq!(module.functions.len(), 2);
        assert_eq!(module.table.len(), 2);
        for id in module.table.ids() {
            assert!(module.table.defines(id));
            assert_eq!(module.ids[id.index()], id);
            assert_eq!(module.table.symbol(id), module.functions[id.index()].name);
        }
    }
}
