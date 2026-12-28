//! Full TIR functions. Editable JSON and cache MessagePack share the typed
//! artifact, relocations, validation and deterministic ordering. The MLIR-like
//! diagnostic dump in printer.rs is intentionally lossy.

mod packed;

use crate::deterministic_hash::HashMap;

use serde::{Deserialize, Serialize};

use super::blocks::{BlockId, LoopBreakKind, LoopRole, Terminator, TirBlock};
use super::function::{OrderedBlocks, TirFunction};
use super::names::TirNameInterner;
use super::op_flags::TirOpFlags;
use super::op_routing::{ClassDefinition, OpRouting};
use super::ops::{Dialect, ExceptionFrameMetadata, OpCode, OpDefinitionFacts, OpPayload, TirOp};
use super::types::TirType;
use super::values::{TirValue, ValueId};
use crate::{ExecutionContextPolicy, FunctionReturnAbi};
use std::sync::Arc;

/// Wire-format identity shared by the function codec and prepared cache keys.
///
/// v50: operations use a presence mask and a typed sequence in the cache.
/// v44: qualified runtime acquisitions decode through the runtime ABI table.
/// v43: builtin exception identity has only its numeric tag.
/// v42: numeric immediates and source coordinates are typed; attribute maps were removed.
/// v41: program slots and frame admission use interned owners.
/// v40: runtime entries carry no parallel symbol or bound-method hint.
/// v39: calls and poll bodies keep their admitted target instead of a name.
/// v38: named operations carry only their interned name.
/// v37: frame and activation immediates are typed and retired fast-math attributes are refused.
/// v36: owned literal payloads and string-cell probes.
/// v35: typed field byte offsets.
/// v34: typed exception labels.
/// v33: integer and boolean constants use typed payloads.
/// v32: float immediates travel as typed IEEE bit payloads.
/// v31: method declarations and super owners are content-relocated class/name identities.
/// v30: call binding names are stored by content with typed signatures.
/// v29: global-slot facts use typed routing and name relocations.
/// v28: frame guards carry typed admission conditions.
/// v27: TIR rejects retired string type hints.
/// v26: tee-reader steps use a typed operation flag.
/// v25: method-site identities use typed routing.
/// v24: native symbol and ABI use typed routing on lowered operations.
/// v23: checked call and proven target markers are typed flags.
/// v22: operation custody uses the typed per-operand vector.
/// v21: exact result proofs carry their typed evidence.
/// v20: SimpleIR result transport names are stored by content.
/// v19: SimpleIR variable transport names are stored by content.
/// v18: independent boolean proofs use packed operation flags.
/// v17: frame-home placement has typed owned and unowned facts.
/// v16: terminal and exception-region drop placement are typed facts.
/// v15: stateful frame layout is a typed pair.
/// v14: function ABI and observer facts use typed fields.
/// v13: signed-wrap proof is carried in the typed operation flags.
/// v12: operations carry a typed flag word.
/// v11: routing fields use typed metadata.
/// v10: exception and frame facts use a typed record.
/// v9: names are separate typed handles.
/// v8: definition facts are stored as typed payloads.
/// v7: a specialized clone carries its exact parameter types (HF-847 slice 3);
/// v6 made callees relocations into `callee_symbols` (slice 1, I5).
pub const TIR_FUNCTION_CACHE_MAGIC: &[u8] = b"MOLT:TIRFUNC:v50\0";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TirFunctionArtifact {
    name: String,
    /// The symbols of the functions this body calls, in first-use order. An
    /// op names a callee by its index here, never by a document id, so the
    /// artifact does not depend on the order of the document it came from.
    callee_symbols: Vec<String>,
    return_abi: FunctionReturnAbi,
    execution_context: ExecutionContextPolicy,
    #[serde(default, skip_serializing_if = "crate::ir::CodeTemperature::is_hot")]
    code_temperature: crate::ir::CodeTemperature,
    #[serde(default, skip_serializing_if = "crate::ir::ExecutionKind::is_python")]
    execution_kind: crate::ir::ExecutionKind,
    param_names: Vec<String>,
    param_types: Vec<TirType>,
    exact_param_types: Vec<TirType>,
    return_type: TirType,
    blocks: Vec<(BlockId, TirBlockArtifact)>,
    entry_block: BlockId,
    next_value: u32,
    next_block: u32,
    #[serde(default)]
    stateful_frame_layout: Option<super::function::StatefulFrameLayout>,
    #[serde(default)]
    drop_placement: super::function::DropPlacement,
    #[serde(default)]
    frame_home_placement: super::function::FrameHomePlacement,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    codegen_partition: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    entries_resolved: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    frame_locals_exposed: bool,
    #[serde(default)]
    parameter_custody: Box<[crate::ir::ParameterCustody]>,
    source_file: Option<String>,
    value_types: Vec<(ValueId, TirType)>,
    has_exception_handling: bool,
    label_id_map: Vec<(u32, i64)>,
    loop_roles: Vec<(BlockId, LoopRole)>,
    loop_pairs: Vec<(BlockId, BlockId)>,
    loop_break_kinds: Vec<(BlockId, LoopBreakKind)>,
    loop_cond_blocks: Vec<(BlockId, BlockId)>,
    #[serde(default)]
    declines: super::decline::Declines,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TirBlockArtifact {
    id: BlockId,
    args: Vec<TirValue>,
    #[serde(with = "packed")]
    ops: Vec<TirOpArtifact>,
    terminator: Terminator,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TirOpArtifact {
    dialect: Dialect,
    opcode: OpCode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    origin: Option<crate::OpKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    runtime: Option<crate::runtime_fn_generated::RuntimeFn>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    callee: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    definition_facts: Option<Box<OpDefinitionFacts<String, String>>>,
    #[serde(default, skip_serializing_if = "TirOpFlags::is_empty")]
    flags: TirOpFlags,
    #[serde(default)]
    exact_result: Option<Box<super::ops::ExactResultProof>>,
    #[serde(default)]
    argument_custody: Box<[crate::ir::ParameterCustody]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    routing: Option<Box<OpRouting<String, String>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exception_frame: Option<Box<ExceptionFrameMetadata>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(default)]
    simple_ir_var: Option<super::ops::SimpleIrVar<String>>,
    #[serde(default)]
    simple_ir_out: Option<String>,
    #[serde(default)]
    simple_ir_results: Vec<Option<String>>,
    operands: Vec<ValueId>,
    results: Vec<ValueId>,
    #[serde(default, skip_serializing_if = "OpPayload::is_none")]
    payload: OpPayload,
    source_span: Option<(u32, u32)>,
    source_site: Option<super::ops::SourceSite>,
    source_op_index: Option<usize>,
}

#[derive(Serialize)]
struct TirFunctionArtifactRef<'a> {
    name: &'a str,
    callee_symbols: Vec<&'a str>,
    return_abi: FunctionReturnAbi,
    execution_context: ExecutionContextPolicy,
    #[serde(default, skip_serializing_if = "crate::ir::CodeTemperature::is_hot")]
    code_temperature: crate::ir::CodeTemperature,
    #[serde(default, skip_serializing_if = "crate::ir::ExecutionKind::is_python")]
    execution_kind: crate::ir::ExecutionKind,
    param_names: &'a [String],
    param_types: &'a [TirType],
    exact_param_types: &'a [TirType],
    return_type: &'a TirType,
    blocks: BlockRefs<'a>,
    entry_block: BlockId,
    next_value: u32,
    next_block: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    stateful_frame_layout: Option<super::function::StatefulFrameLayout>,
    #[serde(skip_serializing_if = "super::function::DropPlacement::is_empty")]
    drop_placement: super::function::DropPlacement,
    #[serde(skip_serializing_if = "super::function::FrameHomePlacement::is_empty")]
    frame_home_placement: super::function::FrameHomePlacement,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    codegen_partition: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    entries_resolved: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    frame_locals_exposed: bool,
    #[serde(skip_serializing_if = "<[crate::ir::ParameterCustody]>::is_empty")]
    parameter_custody: &'a [crate::ir::ParameterCustody],
    source_file: Option<&'a str>,
    value_types: Vec<(&'a ValueId, &'a TirType)>,
    has_exception_handling: bool,
    label_id_map: Vec<(&'a u32, &'a i64)>,
    loop_roles: Vec<(&'a BlockId, &'a LoopRole)>,
    loop_pairs: Vec<(&'a BlockId, &'a BlockId)>,
    loop_break_kinds: Vec<(&'a BlockId, &'a LoopBreakKind)>,
    loop_cond_blocks: Vec<(&'a BlockId, &'a BlockId)>,
    #[serde(skip_serializing_if = "super::decline::Declines::is_empty")]
    declines: &'a super::decline::Declines,
}

#[derive(Serialize)]
struct TirBlockArtifactRef<'a> {
    id: BlockId,
    args: &'a [TirValue],
    ops: OpRefs<'a>,
    terminator: &'a Terminator,
}

#[derive(Serialize)]
struct TirOpArtifactRef<'a> {
    dialect: Dialect,
    opcode: OpCode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    origin: Option<crate::OpKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    runtime: Option<crate::runtime_fn_generated::RuntimeFn>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    callee: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    definition_facts: Option<OpDefinitionFacts<&'a str, &'a str>>,
    #[serde(skip_serializing_if = "TirOpFlags::is_empty")]
    flags: TirOpFlags,
    #[serde(skip_serializing_if = "Option::is_none")]
    exact_result: Option<&'a super::ops::ExactResultProof>,
    #[serde(skip_serializing_if = "<[crate::ir::ParameterCustody]>::is_empty")]
    argument_custody: &'a [crate::ir::ParameterCustody],
    #[serde(skip_serializing_if = "Option::is_none")]
    routing: Option<OpRouting<&'a str, &'a str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    exception_frame: Option<&'a ExceptionFrameMetadata>,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    simple_ir_var: Option<super::ops::SimpleIrVar<&'a str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    simple_ir_out: Option<&'a str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    simple_ir_results: Vec<Option<&'a str>>,
    operands: &'a [ValueId],
    results: &'a [ValueId],
    #[serde(skip_serializing_if = "OpPayload::is_none")]
    payload: &'a OpPayload,
    source_span: Option<(u32, u32)>,
    source_site: Option<super::ops::SourceSite>,
    source_op_index: Option<usize>,
}

fn sorted_entry_refs<K: Ord, V>(map: &HashMap<K, V>) -> Vec<(&K, &V)> {
    let mut entries = map.iter().collect::<Vec<_>>();
    entries.sort_unstable_by_key(|(key, _)| *key);
    entries
}

fn keys_are_strictly_sorted<K: Ord, V>(entries: &[(K, V)]) -> bool {
    entries.windows(2).all(|window| window[0].0 < window[1].0)
}

impl TirFunctionArtifact {
    fn has_canonical_map_entries(&self) -> bool {
        keys_are_strictly_sorted(&self.blocks)
            && self.blocks.iter().all(|(key, block)| {
                *key == block.id
                    && key.0 < self.next_block
                    && block.args.iter().all(|arg| arg.id.0 < self.next_value)
                    && block.ops.iter().all(|op| {
                        op.results.iter().all(|id| id.0 < self.next_value)
                            && op.simple_ir_results.last() != Some(&None)
                            && (op.argument_custody.is_empty()
                                || (op.argument_custody.len() == op.operands.len()
                                    && op
                                        .argument_custody
                                        .contains(&crate::ir::ParameterCustody::Transferred)))
                    })
            })
            && (self.parameter_custody.is_empty()
                || (self.parameter_custody.len() == self.param_types.len()
                    && self
                        .parameter_custody
                        .contains(&crate::ir::ParameterCustody::Transferred)))
            && keys_are_strictly_sorted(&self.value_types)
            && keys_are_strictly_sorted(&self.label_id_map)
            && keys_are_strictly_sorted(&self.loop_roles)
            && keys_are_strictly_sorted(&self.loop_pairs)
            && keys_are_strictly_sorted(&self.loop_break_kinds)
            && keys_are_strictly_sorted(&self.loop_cond_blocks)
    }
}

/// Keep the canonical order and relocation table, without allocating a
/// second tree of operations just to serialize or hash a function.
struct BlockRefs<'a> {
    blocks: OrderedBlocks<'a>,
    names: &'a TirNameInterner,
    slots: HashMap<crate::FunctionId, u32>,
}

impl Serialize for BlockRefs<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(self.blocks.iter().map(|(id, block)| {
            (
                id,
                TirBlockArtifactRef {
                    id: block.id,
                    args: &block.args,
                    ops: OpRefs {
                        ops: &block.ops,
                        names: self.names,
                        slots: &self.slots,
                    },
                    terminator: &block.terminator,
                },
            )
        }))
    }
}

struct OpRefs<'a> {
    ops: &'a [TirOp],
    names: &'a TirNameInterner,
    slots: &'a HashMap<crate::FunctionId, u32>,
}

impl Serialize for OpRefs<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        let human = s.is_human_readable();
        let mut seq = s.serialize_seq(Some(self.ops.len()))?;
        for op in self.ops {
            let record = artifact_op_ref(op, self.names, self.slots);
            if human {
                seq.serialize_element(&record)?;
            } else {
                seq.serialize_element(&packed::Packed(&record))?;
            }
        }
        seq.end()
    }
}

fn artifact_op_ref<'a>(
    op: &'a TirOp,
    names: &'a TirNameInterner,
    slots: &HashMap<crate::FunctionId, u32>,
) -> TirOpArtifactRef<'a> {
    TirOpArtifactRef {
        dialect: op.dialect,
        opcode: op.opcode,
        origin: op.origin,
        runtime: op.runtime,
        callee: op.callee.map(|id| slots[&id]),
        definition_facts: op
            .definition_facts
            .as_deref()
            .map(|facts| facts.by_content(names)),
        flags: op.flags,
        exact_result: op.exact_result.as_deref(),
        argument_custody: op.argument_custody().unwrap_or_default(),
        routing: op
            .routing
            .as_deref()
            .map(|routing| routing.by_content(names)),
        exception_frame: op.exception_frame.as_deref(),
        name: op.name(names),
        simple_ir_var: op
            .simple_ir_var()
            .map(|var| var.map_name(|name| names.resolve(name))),
        simple_ir_out: op.simple_ir_out_spelling(names),
        simple_ir_results: op
            .simple_ir_result_names()
            .iter()
            .map(|name| name.map(|name| names.resolve(name)))
            .collect(),
        operands: &op.operands,
        results: &op.results,
        payload: &op.payload,
        source_span: op.source_span,
        source_site: op.source_site,
        source_op_index: op.source_op_index,
    }
}

impl<'a> TirFunctionArtifactRef<'a> {
    fn new(function: &'a TirFunction, table: &'a crate::FunctionTable) -> Self {
        let blocks = function.ordered_blocks();
        // The symbol list precedes the blocks on the wire. Number only
        // referenced callees, in their canonical first-use order.
        let mut slots = HashMap::default();
        let mut callee_symbols = Vec::new();
        for (_, block) in blocks.iter() {
            for id in block.ops.iter().filter_map(|op| op.callee) {
                slots.entry(id).or_insert_with(|| {
                    let slot =
                        u32::try_from(callee_symbols.len()).expect("callee relocations exceed u32");
                    callee_symbols.push(table.symbol(id));
                    slot
                });
            }
        }
        let blocks = BlockRefs {
            blocks,
            names: function.names(),
            slots,
        };
        Self {
            callee_symbols,
            name: &function.name,
            return_abi: function.return_abi,
            execution_context: function.execution_context,
            code_temperature: function.code_temperature,
            execution_kind: function.execution_kind,
            param_names: &function.param_names,
            param_types: &function.param_types,
            exact_param_types: &function.exact_param_types,
            return_type: &function.return_type,
            blocks,
            entry_block: function.entry_block,
            next_value: function.next_value,
            next_block: function.next_block,
            stateful_frame_layout: function.stateful_frame_layout,
            drop_placement: function.drop_placement,
            frame_home_placement: function.frame_home_placement,
            codegen_partition: function.is_codegen_partition(),
            entries_resolved: function.entries_resolved(),
            frame_locals_exposed: function.frame_locals_exposed(),
            parameter_custody: function.parameter_custody_for_signature(),
            source_file: function.source_file.as_deref(),
            value_types: sorted_entry_refs(&function.value_types),
            has_exception_handling: function.has_exception_handling,
            label_id_map: sorted_entry_refs(&function.label_id_map),
            loop_roles: sorted_entry_refs(&function.loop_roles),
            loop_pairs: sorted_entry_refs(&function.loop_pairs),
            loop_break_kinds: sorted_entry_refs(&function.loop_break_kinds),
            loop_cond_blocks: sorted_entry_refs(&function.loop_cond_blocks),
            declines: &function.declines,
        }
    }
}

impl TirOpArtifact {
    fn into_op(self, callees: &[crate::FunctionId], names: &mut TirNameInterner) -> Option<TirOp> {
        let op = self;
        Some(TirOp {
            dialect: op.dialect,
            opcode: op.opcode,
            origin: op.origin,
            runtime: op.runtime,
            callee: match op.callee {
                Some(slot) => Some(*callees.get(slot as usize)?),
                None => None,
            },
            definition_facts: op
                .definition_facts
                .map(|facts| Box::new(facts.intern(names))),
            flags: op.flags,
            exact_result: op.exact_result,
            argument_custody: op.argument_custody,
            routing: op.routing.map(|routing| {
                let class = routing
                    .class_definition
                    .as_deref()
                    .map(|symbol| ClassDefinition::intern(symbol, names));
                Box::new(routing.map_names(
                    |name| names.intern(name),
                    |_| class.expect("class definition was interned"),
                ))
            }),
            exception_frame: op.exception_frame,
            name: op.name.as_ref().map(|name| names.intern(name.as_str())),
            simple_ir_var: op
                .simple_ir_var
                .map(|var| var.map_name(|name| names.intern(&name))),
            simple_ir_out: op.simple_ir_out.map(|name| names.intern(&name)),
            simple_ir_results: op
                .simple_ir_results
                .into_iter()
                .map(|name| name.map(|name| names.intern(&name)))
                .collect(),
            operands: op.operands,
            results: op.results,
            payload: op.payload,
            source_span: op.source_span,
            source_site: op.source_site,
            source_op_index: op.source_op_index,
        })
    }
}

impl TirBlockArtifact {
    fn into_block(
        self,
        callees: &[crate::FunctionId],
        names: &mut TirNameInterner,
    ) -> Option<TirBlock> {
        Some(TirBlock {
            id: self.id,
            args: self.args,
            ops: self
                .ops
                .into_iter()
                .map(|op| op.into_op(callees, names))
                .collect::<Option<_>>()?,
            terminator: self.terminator,
        })
    }
}

impl TirFunctionArtifact {
    fn into_function(self, callees: &[crate::FunctionId]) -> Option<TirFunction> {
        let function = self;
        if !function.parameter_custody.is_empty() {
            crate::ir_schema::validate_custody_projection(
                &function.parameter_custody,
                function.param_types.len(),
                "cached TIR parameter custody",
            )
            .ok()?;
        }
        let mut names = TirNameInterner::default();
        Some(TirFunction {
            name: function.name,
            return_abi: function.return_abi,
            execution_context: function.execution_context,
            code_temperature: function.code_temperature,
            execution_kind: function.execution_kind,
            param_names: function.param_names,
            param_types: function.param_types,
            exact_param_types: function.exact_param_types,
            return_type: function.return_type,
            blocks: function
                .blocks
                .into_iter()
                .map(|(_, block)| block.into_block(callees, &mut names))
                .collect::<Option<Vec<_>>>()?
                .into(),
            names: Arc::new(names),
            entry_block: function.entry_block,
            next_value: function.next_value,
            next_block: function.next_block,
            stateful_frame_layout: function.stateful_frame_layout,
            drop_placement: function.drop_placement,
            frame_home_placement: function.frame_home_placement,
            codegen_partition: function.codegen_partition,
            entries_resolved: function.entries_resolved,
            frame_locals_exposed: function.frame_locals_exposed,
            parameter_custody: function.parameter_custody,
            source_file: function.source_file,
            value_types: function.value_types.into_iter().collect(),
            has_exception_handling: function.has_exception_handling,
            label_id_map: function.label_id_map.into_iter().collect(),
            loop_roles: function.loop_roles.into_iter().collect(),
            loop_pairs: function.loop_pairs.into_iter().collect(),
            loop_break_kinds: function.loop_break_kinds.into_iter().collect(),
            loop_cond_blocks: function.loop_cond_blocks.into_iter().collect(),
            declines: function.declines,
        })
    }
}

/// Serialize a complete [`TirFunction`] through a canonical key-sorted carrier.
/// Each callee is written as a relocation into the body's own symbol list
/// (I5): equal bodies encode to equal bytes whatever ids `table` assigns.
///
/// Requires: every callee id in `func` indexes `table`.
pub fn serialize_tir_function(
    func: &TirFunction,
    table: &crate::FunctionTable,
) -> Result<Vec<u8>, rmp_serde::encode::Error> {
    let mut out = Vec::with_capacity(TIR_FUNCTION_CACHE_MAGIC.len() + 1024);
    write_tir_function(func, table, &mut out)?;
    Ok(out)
}

/// Write the bytes [`serialize_tir_function`] returns to `out`, so a digest
/// of the wire needs no buffer.
pub fn write_tir_function(
    func: &TirFunction,
    table: &crate::FunctionTable,
    mut out: impl std::io::Write,
) -> Result<(), rmp_serde::encode::Error> {
    out.write_all(TIR_FUNCTION_CACHE_MAGIC)
        .map_err(|error| rmp_serde::encode::Error::Syntax(error.to_string()))?;
    let mut serializer = rmp_serde::Serializer::new(out).with_struct_map();
    TirFunctionArtifactRef::new(func, table).serialize(&mut serializer)
}

/// Deserialize a cached [`TirFunction`] written by
/// [`serialize_tir_function`]. Corrupt or differently-versioned artifacts miss,
/// and so does an artifact that calls a symbol `resolve` does not know: its
/// relocations cannot be bound in this document.
pub fn deserialize_tir_function(
    bytes: &[u8],
    resolve: &dyn Fn(&str) -> Option<crate::FunctionId>,
) -> Option<TirFunction> {
    let payload = bytes.strip_prefix(TIR_FUNCTION_CACHE_MAGIC)?;
    if payload.is_empty() {
        return None;
    }
    let mut reader = rmp_serde::Deserializer::new(payload);
    let artifact = TirFunctionArtifact::deserialize(&mut reader).ok()?;
    if !reader.get_ref().is_empty() {
        return None;
    }
    bind_function(artifact, resolve).ok()
}

/// Read terminal TIR from a declaration-only document. Every operand that
/// refers to a function is relocated against the complete row order, even
/// when its target is external. A consumed wire can be dropped immediately.
/// Clients own the destination and discard it on the first failed row.
pub fn read_terminal_functions(
    declarations: &[crate::FunctionIR],
    wires: Vec<Option<impl AsRef<[u8]>>>,
    mut accept: impl FnMut(crate::FunctionId, &crate::FunctionIR, Option<TirFunction>),
) -> Result<(), String> {
    if declarations.len() != wires.len() {
        return Err("terminal body row count differs from the declaration table".into());
    }
    let by_symbol = crate::function_table::function_ids_by_symbol(declarations);
    if by_symbol.len() != declarations.len() || declarations.iter().any(|row| !row.ops.is_empty()) {
        return Err("terminal declarations have source operations or duplicate symbols".into());
    }
    for (position, (declaration, wire)) in declarations.iter().zip(wires).enumerate() {
        let body = match (declaration.is_extern, wire) {
            (true, None) => None,
            (false, Some(bytes)) => Some(
                deserialize_tir_function(bytes.as_ref(), &|name| by_symbol.get(name).copied())
                    .filter(|body| {
                        body.name == declaration.name
                            && body.return_abi == declaration.return_abi
                            && body.param_names == declaration.params
                    })
                    .ok_or_else(|| format!("invalid terminal body for `{}`", declaration.name))?,
            ),
            _ => {
                return Err(format!(
                    "terminal body ownership differs for `{}`",
                    declaration.name
                ));
            }
        };
        accept(crate::FunctionId::from_index(position), declaration, body);
    }
    Ok(())
}

/// Lossless, editable text. The caller supplies the same symbol table as for
/// cache publication. Integer float bits survive JSON, even for NaNs and -0.
pub fn print_function_text(
    function: &TirFunction,
    table: &crate::FunctionTable,
) -> Result<String, serde_json::Error> {
    serde_json::to_string_pretty(&TirFunctionArtifactRef::new(function, table))
}

/// Resolve document-local calls and admit SSA before handing a body to a pass.
pub fn parse_function_text(
    text: &str,
    resolve: &dyn Fn(&str) -> Option<crate::FunctionId>,
) -> Result<TirFunction, String> {
    let artifact = serde_json::from_str(text).map_err(|error| format!("TIR text: {error}"))?;
    bind_function(artifact, resolve)
}

fn bind_function(
    artifact: TirFunctionArtifact,
    resolve: &dyn Fn(&str) -> Option<crate::FunctionId>,
) -> Result<TirFunction, String> {
    if !artifact.has_canonical_map_entries() {
        return Err("invalid TIR ordering, identity, allocation counter or custody".into());
    }
    let callees = artifact
        .callee_symbols
        .iter()
        .map(|symbol| resolve(symbol).ok_or_else(|| format!("unresolved callee {symbol:?}")))
        .collect::<Result<Vec<_>, _>>()?;
    let function = artifact
        .into_function(&callees)
        .ok_or("invalid TIR relocation or custody")?;
    super::verify::verify_function(&function).map_err(|errors| {
        errors
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    })?;
    Ok(function)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tir::ops::SimpleIrVar;

    fn serialize(function: &TirFunction) -> Result<Vec<u8>, rmp_serde::encode::Error> {
        serialize_tir_function(function, &crate::FunctionTable::default())
    }

    fn deserialize(bytes: &[u8]) -> Option<TirFunction> {
        deserialize_tir_function(bytes, &|_| None)
    }

    // Exercise the real binary reader. Check the unmodified round trip
    // through Value first so conversion cannot explain a rejection.
    fn reject_operation_edit(encoded: &[u8], edit: impl FnOnce(&mut Vec<serde_json::Value>)) {
        let mut artifact: serde_json::Value =
            rmp_serde::from_slice(encoded.strip_prefix(TIR_FUNCTION_CACHE_MAGIC).unwrap()).unwrap();
        let encode = |body: &serde_json::Value| {
            let mut bytes = TIR_FUNCTION_CACHE_MAGIC.to_vec();
            bytes.extend(rmp_serde::to_vec_named(body).unwrap());
            bytes
        };
        assert!(deserialize(&encode(&artifact)).is_some());
        edit(artifact["blocks"][0][1]["ops"][0].as_array_mut().unwrap());
        assert!(deserialize(&encode(&artifact)).is_none());
    }

    fn table(names: &[&str]) -> crate::FunctionTable {
        let functions = names
            .iter()
            .map(|name| crate::FunctionIR {
                module: None,
                name: (*name).into(),
                return_abi: FunctionReturnAbi::Void,
                params: vec![],
                ops: vec![],
                param_types: None,
                source_file: None,
                is_extern: false,
                execution_context: Default::default(),
                codegen_partition: false,
                frame_locals_exposed: false,
                entries_resolved: false,
                code_temperature: Default::default(),
                execution_kind: Default::default(),
                parameter_custody: vec![],
            })
            .collect::<Vec<_>>();
        crate::FunctionTable::of(&functions)
    }

    /// A specialized clone's proven entry types survive the cache (design 78,
    /// slice 3), and a body without them restores without them.
    #[test]
    fn exact_param_types_roundtrip() {
        let mut clone = TirFunction::new(
            "f__tf_id".into(),
            vec![TirType::DynBox, TirType::DynBox],
            TirType::DynBox,
            FunctionReturnAbi::Value,
        );
        clone.exact_param_types = vec![TirType::I64, TirType::DynBox];
        let restored = deserialize(&serialize(&clone).unwrap()).unwrap();
        assert_eq!(restored.exact_param_types, clone.exact_param_types);
        clone.exact_param_types.clear();
        let restored = deserialize(&serialize(&clone).unwrap()).unwrap();
        assert!(restored.exact_param_types.is_empty());
    }

    #[test]
    fn sparse_storage_keeps_relocation_order_and_entry_first_printing() {
        let mut f = TirFunction::new(
            "sparse".into(),
            vec![],
            TirType::None,
            FunctionReturnAbi::Void,
        );
        let first = BlockId(0);
        let last = BlockId(u32::MAX - 1);
        f.entry_block = last;
        f.next_block = u32::MAX;
        f.insert_block(TirBlock {
            id: last,
            args: vec![],
            ops: vec![],
            terminator: Terminator::Branch {
                target: first,
                args: vec![],
            },
        });
        for (key, callee) in [(last, 0), (first, 1)] {
            let result = f.fresh_value();
            f.block_mut(key).ops.push(
                TirOp::new(OpCode::Call, vec![], vec![result])
                    .with_origin(crate::OpKind::CallInternal)
                    .with_callee(crate::FunctionId(callee)),
            );
        }
        let mut reversed = f.clone();
        reversed.replace_blocks([f.block(last).clone(), f.block(first).clone()]);
        assert_eq!(reversed, f);
        let functions = table(&["high", "low"]);
        let wire = serialize_tir_function(&f, &functions).unwrap();
        for body in [&f, &reversed] {
            assert_eq!(serialize_tir_function(body, &functions).unwrap(), wire);
            let text = super::super::printer::print_function(body);
            assert!(
                text.find(&format!("^{last}:")).unwrap()
                    < text.find(&format!("^{first}:")).unwrap()
            );
        }
        let restored = deserialize_tir_function(&wire, &|symbol| match symbol {
            "low" => Some(crate::FunctionId(1)),
            "high" => Some(crate::FunctionId(0)),
            _ => None,
        })
        .unwrap();
        assert_eq!(restored, f);
        f.block_mut(last).id = first;
        let bad = serialize_tir_function(&f, &functions).unwrap();
        assert!(deserialize_tir_function(&bad, &|_| Some(crate::FunctionId(0))).is_none());
    }

    /// I5: a cached body does not depend on the order of the document it came
    /// from, and restore binds each callee to the current document's id.
    #[test]
    fn callees_relocate_by_symbol_across_documents() {
        let call = |callee: u32| {
            let mut function = TirFunction::new(
                "caller".into(),
                vec![],
                TirType::None,
                FunctionReturnAbi::Void,
            );
            let result = function.fresh_value();
            let entry = function.entry_block;
            function.block_mut(entry).ops.push(
                TirOp::new(OpCode::Call, vec![], vec![result])
                    .with_origin(crate::OpKind::CallInternal)
                    .with_callee(crate::FunctionId(callee)),
            );
            function
        };
        let first =
            serialize_tir_function(&call(2), &table(&["caller", "other", "helper"])).unwrap();
        let second = serialize_tir_function(&call(0), &table(&["helper", "caller"])).unwrap();
        assert_eq!(first, second);
        let source = table(&["caller", "other", "helper"]);
        let text = print_function_text(&call(2), &source).unwrap();
        assert!(parse_function_text(&text, &|_| None).is_err());
        let moved = parse_function_text(&text, &|symbol| {
            (symbol == "helper").then_some(crate::FunctionId(0))
        })
        .unwrap();
        assert_eq!(
            print_function_text(&moved, &table(&["helper", "caller"])).unwrap(),
            text
        );
        let probe = call(2);
        assert_eq!(
            super::super::verify::verify_function(&probe).map_err(|e| format!("{e:?}")),
            Ok(())
        );
        let restored = deserialize_tir_function(&first, &|symbol| {
            (symbol == "helper").then_some(crate::FunctionId(7))
        })
        .expect("relocations bind");
        let op = &restored.block(restored.entry_block).ops[0];
        assert_eq!(op.callee, Some(crate::FunctionId(7)));
        assert!(deserialize_tir_function(&first, &|_| None).is_none());
    }

    #[test]
    fn cached_runtime_acquisition_is_independent_of_python_names() {
        use crate::runtime_fn_generated::RuntimeFn;

        let mut function = TirFunction::new(
            "acquire".into(),
            vec![TirType::DynBox, TirType::DynBox],
            TirType::DynBox,
            FunctionReturnAbi::Value,
        );
        let entry = function.entry_block;
        let result = function.fresh_value();
        let block = function.block_mut(entry);
        let args = block.args.iter().map(|arg| arg.id).collect();
        block.ops.push(
            TirOp::new(OpCode::ModuleGetAttr, args, vec![result])
                .with_origin(crate::OpKind::ModuleGetAttr)
                .with_routing(OpRouting {
                    runtime_symbol: Some(RuntimeFn::Getframe),
                    ..OpRouting::EMPTY
                }),
        );
        block.terminator = Terminator::Return {
            values: vec![result],
        };

        let bytes = serialize(&function).unwrap();
        function.intern_name("unrelated");
        function.intern_name(RuntimeFn::Getframe.symbol());
        assert_eq!(serialize(&function).unwrap(), bytes);

        let restored = deserialize(&bytes).expect("runtime acquisition survives cache replay");
        let op = &restored.block(entry).ops[0];
        assert_eq!(op.routing().runtime_symbol, Some(RuntimeFn::Getframe));
        assert_eq!(op.runtime, None);
        assert!(
            restored
                .names()
                .find(RuntimeFn::Getframe.symbol())
                .is_none()
        );

        reject_operation_edit(&bytes, |op| {
            let routing = op
                .iter_mut()
                .find(|v| v.get("runtime_symbol").is_some())
                .unwrap();
            routing["runtime_symbol"] =
                serde_json::json!(format!("{}_missing", RuntimeFn::Getframe.symbol()));
        });
    }

    #[test]
    fn checked_invocation_restores_its_normal_point_and_distinct_unwind_payload() {
        use super::super::dominators::{checked_invocation, exception_label_to_block};
        use super::super::op_kinds_generated::ExceptionEdgeKind;
        let mut func = TirFunction::new(
            "caller".into(),
            vec![TirType::DynBox],
            TirType::DynBox,
            FunctionReturnAbi::Value,
        );
        let entry = func.entry_block;
        let fallback = func.block(entry).args[0].id;
        let word = func.fresh_value();
        let handler_arg = func.fresh_value();
        let copied = func.fresh_value();
        let handler = func.fresh_block();
        let mut call =
            TirOp::new(OpCode::Call, vec![], vec![word]).with_origin(crate::OpKind::CallInternal);
        call.callee = Some(crate::FunctionId(0));
        let mut check = TirOp::new(OpCode::CheckException, vec![fallback], vec![]);
        check.set_exception_label(Some(73));
        check.set_exception_edge_kind(ExceptionEdgeKind::Unwind);
        check.bind_checked_invocation(word);
        let body = func.block_mut(entry);
        body.ops = vec![
            call,
            TirOp::new(OpCode::RecursionRelease, vec![], vec![]),
            TirOp::new(OpCode::Copy, vec![fallback], vec![copied]),
            check,
        ];
        body.terminator = Terminator::Return { values: vec![word] };
        func.insert_block(TirBlock {
            id: handler,
            args: vec![TirValue {
                id: handler_arg,
                ty: TirType::DynBox,
            }],
            ops: vec![],
            terminator: Terminator::Return {
                values: vec![handler_arg],
            },
        });
        func.label_id_map.insert(handler.0, 73);
        let roundtrip = |func: &TirFunction| {
            let bytes = serialize_tir_function(func, &table(&["helper"])).unwrap();
            deserialize_tir_function(&bytes, &|_| Some(crate::FunctionId(8)))
        };
        let restored = roundtrip(&func).expect("the checked word is not a second handler argument");
        let body = restored.block(entry);
        let edge = checked_invocation(body, 3, &exception_label_to_block(&restored)).unwrap();
        assert_eq!(edge.physical, body.ops[0].results[0]);
        assert_eq!(edge.normal, (entry, body.ops.len()));
        assert_eq!(edge.exceptional, handler);
        assert_eq!(edge.payload, &[fallback]);

        let check = &mut func.block_mut(entry).ops[3];
        check.operands.swap(0, 1);
        assert!(
            roundtrip(&func).is_none(),
            "a dominating parameter is not the call's result"
        );
    }

    #[test]
    fn typed_origin_roundtrips_and_legacy_identity_channels_are_rejected() {
        let mut function = TirFunction::new(
            "origin".into(),
            vec![TirType::DynBox],
            TirType::DynBox,
            FunctionReturnAbi::Value,
        );
        let arg = function.block(function.entry_block).args[0].id;
        let result = ValueId(function.next_value);
        function.next_value += 1;
        let block = function.block_mut(function.entry_block);
        block.ops.push(
            TirOp::new(OpCode::Copy, vec![arg], vec![result]).with_origin(crate::OpKind::Len),
        );
        block.terminator = Terminator::Return {
            values: vec![result],
        };
        let encoded = serialize(&function).unwrap();
        let restored = deserialize(&encoded).expect("typed origin survives the cache");
        assert_eq!(
            restored.block(restored.entry_block).ops[0].origin,
            Some(crate::OpKind::Len)
        );
        for invalid in [
            serde_json::json!(2),
            serde_json::json!("future_unregistered_op"),
            serde_json::Value::Null,
        ] {
            reject_operation_edit(&encoded, |op| {
                assert_eq!(op[0], 1);
                op[5] = invalid;
            });
        }
        for index in [1, 2] {
            reject_operation_edit(&encoded, |op| op[index] = serde_json::json!(0));
        }
        reject_operation_edit(&encoded, |op| {
            op[0] = serde_json::json!(1u32 << 31);
        });
        reject_operation_edit(&encoded, |op| {
            op.pop();
        });
        reject_operation_edit(&encoded, |op| op.push(serde_json::Value::Null));
        let mut trailing = encoded.clone();
        trailing.push(0);
        assert!(deserialize(&trailing).is_none());
        let mut old_version = b"MOLT:TIRFUNC:v49\0".to_vec();
        old_version.extend_from_slice(&encoded[TIR_FUNCTION_CACHE_MAGIC.len()..]);
        assert!(deserialize(&old_version).is_none());

        let text = print_function_text(&function, &Default::default()).unwrap();
        let parsed = parse_function_text(&text, &|_| None).unwrap();
        assert_eq!(serialize(&parsed).unwrap(), encoded);
        let mut artifact: serde_json::Value = serde_json::from_str(&text).unwrap();
        artifact["blocks"][0][1]["ops"][0]["attrs"] = serde_json::json!([["s_value", "len"]]);
        assert!(parse_function_text(&artifact.to_string(), &|_| None).is_err());
        let mut poisoned_cache = TIR_FUNCTION_CACHE_MAGIC.to_vec();
        poisoned_cache.extend(rmp_serde::to_vec_named(&artifact).unwrap());
        assert!(deserialize(&poisoned_cache).is_none());
    }

    #[test]
    fn value_abi_survives_semantic_none_and_no_surviving_payload_returns() {
        for terminator in [
            Terminator::Return { values: vec![] },
            Terminator::Unreachable,
        ] {
            let mut function = TirFunction::new(
                "none_value".into(),
                vec![],
                TirType::None,
                FunctionReturnAbi::Value,
            );
            function.block_mut(function.entry_block).terminator = terminator;
            let bytes = serialize(&function).unwrap();
            let restored = deserialize(&bytes).unwrap();
            assert_eq!(restored.return_abi, FunctionReturnAbi::Value);
            assert_eq!(restored.return_type, TirType::None);
            let mut void = function.clone();
            void.return_abi = FunctionReturnAbi::Void;
            assert_ne!(bytes, serialize(&void).unwrap());
        }
        assert!(deserialize(b"MOLT:TIRFUNC:v2\0").is_none());
    }

    #[test]
    fn tir_function_artifact_preserves_execution_context() {
        let mut func = TirFunction::new(
            "cached".into(),
            vec![TirType::DynBox],
            TirType::DynBox,
            crate::FunctionReturnAbi::Value,
        );
        func.execution_context = ExecutionContextPolicy::Inherited;
        let arg = func.block(func.entry_block).args[0].id;
        func.block_mut(func.entry_block).terminator = Terminator::Return { values: vec![arg] };
        let bytes = serialize(&func).expect("TIR artifact serialization");
        assert!(bytes.starts_with(TIR_FUNCTION_CACHE_MAGIC));
        let restored = deserialize(&bytes).expect("TIR artifact roundtrip");
        assert_eq!(restored.name, func.name);
        assert_eq!(
            restored.execution_context,
            ExecutionContextPolicy::Inherited
        );
        assert_eq!(restored.entry_block, func.entry_block);
    }

    #[test]
    fn cached_opcodes_use_names_and_reject_retired_variants() {
        let live = rmp_serde::to_vec(&OpCode::StateYield).unwrap();
        assert_eq!(live.as_slice(), b"\xaaStateYield");
        assert_eq!(
            rmp_serde::from_slice::<OpCode>(&live).unwrap(),
            OpCode::StateYield
        );
        for retired in ["ChanSendYield", "ChanRecvYield"] {
            let encoded = rmp_serde::to_vec(retired).unwrap();
            assert!(rmp_serde::from_slice::<OpCode>(&encoded).is_err());
        }
    }

    fn function_with_map_order(reverse: bool) -> TirFunction {
        fn ordered<T>(mut values: Vec<T>, reverse: bool) -> Vec<T> {
            if reverse {
                values.reverse();
            }
            values
        }

        let mut function = TirFunction::new(
            "deterministic".into(),
            vec![TirType::I64, TirType::F64],
            TirType::None,
            crate::FunctionReturnAbi::Void,
        );
        let nan = f64::from_bits(0x7ff8_0000_0000_0042);
        for spelling in ordered(vec!["unused", "call"], reverse) {
            function.intern_name(spelling);
        }
        let name = function.names().find("call").unwrap();
        let mut entry = function.remove_block(function.entry_block).unwrap();
        let mut literal = TirOp::const_float(nan, ValueId(2)).with_span((4, 8));
        literal.set_source_site(super::super::ops::SourceSite {
            line: 9,
            col: Some(4),
            end_col: None,
        });
        entry.ops.push(literal);
        entry
            .ops
            .push(TirOp::new(OpCode::CallBuiltin, vec![], vec![]).with_name(name));
        entry.terminator = Terminator::Return { values: vec![] };
        function.next_value = 3;
        let second = TirBlock {
            id: BlockId(1),
            args: vec![],
            ops: vec![],
            terminator: Terminator::Unreachable,
        };
        for block in ordered(vec![entry, second], reverse) {
            function.insert_block(block);
        }
        function.next_block = 2;
        function.source_file = Some("fixture.py".to_string());
        function.value_types.insert(ValueId(2), TirType::F64);
        let value_types = std::mem::take(&mut function.value_types)
            .into_iter()
            .collect::<Vec<_>>();
        for (key, value) in ordered(value_types, reverse) {
            function.value_types.insert(key, value);
        }
        for (key, value) in ordered(vec![(1, 90), (0, 20)], reverse) {
            function.label_id_map.insert(key, value);
        }
        for (key, value) in ordered(
            vec![
                (BlockId(1), LoopRole::LoopEnd),
                (BlockId(0), LoopRole::LoopHeader),
            ],
            reverse,
        ) {
            function.loop_roles.insert(key, value);
        }
        for (key, value) in ordered(
            vec![(BlockId(0), BlockId(1)), (BlockId(1), BlockId(0))],
            reverse,
        ) {
            function.loop_pairs.insert(key, value);
        }
        for (key, value) in ordered(
            vec![
                (BlockId(0), LoopBreakKind::BreakIfFalse),
                (BlockId(1), LoopBreakKind::BreakIfTrue),
            ],
            reverse,
        ) {
            function.loop_break_kinds.insert(key, value);
        }
        for (key, value) in ordered(
            vec![(BlockId(0), BlockId(0)), (BlockId(1), BlockId(1))],
            reverse,
        ) {
            function.loop_cond_blocks.insert(key, value);
        }
        function
    }

    #[test]
    fn tir_artifacts_are_canonical_across_hash_seeds_and_insertion_orders() {
        let first = function_with_map_order(false);
        let second = function_with_map_order(true);
        assert_ne!(first.names().find("call"), second.names().find("call"));
        let first_bytes = serialize(&first).unwrap();
        let second_bytes = serialize(&second).unwrap();
        assert_eq!(first_bytes, second_bytes);
        let table = crate::FunctionTable::default();
        let text = print_function_text(&first, &table).unwrap();
        assert_eq!(text, print_function_text(&second, &table).unwrap());
        let parsed = parse_function_text(&text, &|_| None).unwrap();
        assert_eq!(first_bytes, serialize(&parsed).unwrap());
        let restored = deserialize(&first_bytes).unwrap();
        assert_eq!(
            restored.block(BlockId(0)).ops[1].name(restored.names()),
            Some("call")
        );
        assert_eq!(
            restored.block(BlockId(0)).ops[0].payload,
            OpPayload::FloatBits(0x7ff8_0000_0000_0042)
        );
        assert_eq!(
            restored.block(BlockId(0)).ops[0].source_site(),
            first.block(BlockId(0)).ops[0].source_site()
        );
    }

    fn encode_owned_artifact(artifact: &TirFunctionArtifact) -> Vec<u8> {
        let mut bytes = Vec::from(TIR_FUNCTION_CACHE_MAGIC);
        let mut serializer = rmp_serde::Serializer::new(&mut bytes).with_struct_map();
        artifact.serialize(&mut serializer).unwrap();
        bytes
    }

    fn decode_owned_artifact(function: &TirFunction) -> TirFunctionArtifact {
        let bytes = serialize(function).unwrap();
        rmp_serde::from_slice(bytes.strip_prefix(TIR_FUNCTION_CACHE_MAGIC).unwrap()).unwrap()
    }

    #[test]
    fn canonical_looking_artifacts_fail_closed_on_duplicate_keys_identity_and_invalid_tir() {
        let function = function_with_map_order(false);

        let mut incomplete_custody = decode_owned_artifact(&function);
        incomplete_custody.parameter_custody = Box::new([crate::ir::ParameterCustody::Transferred]);
        assert!(deserialize(&encode_owned_artifact(&incomplete_custody)).is_none());

        let mut invalid_variable = decode_owned_artifact(&function);
        invalid_variable.blocks[0].1.ops[0].simple_ir_var =
            Some(SimpleIrVar::new("source".into(), Some(99)));
        assert!(deserialize(&encode_owned_artifact(&invalid_variable)).is_none());

        let mut invalid_argument = decode_owned_artifact(&function);
        invalid_argument.blocks[0].1.ops[0].argument_custody =
            Box::new([crate::ir::ParameterCustody::Transferred]);
        assert!(deserialize(&encode_owned_artifact(&invalid_argument)).is_none());

        let mut duplicate = decode_owned_artifact(&function);
        duplicate
            .value_types
            .insert(0, duplicate.value_types[0].clone());
        assert!(deserialize(&encode_owned_artifact(&duplicate)).is_none());

        let mut mismatched_block = decode_owned_artifact(&function);
        mismatched_block.blocks[0].1.id = BlockId(99);
        assert!(deserialize(&encode_owned_artifact(&mismatched_block)).is_none());

        let mut invalid_tir = decode_owned_artifact(&function);
        invalid_tir.blocks[0].1.terminator = Terminator::Return {
            values: vec![ValueId(999)],
        };
        assert!(deserialize(&encode_owned_artifact(&invalid_tir)).is_none());
    }

    #[test]
    fn tir_function_artifact_rejects_wrong_magic_and_corruption() {
        assert!(deserialize(b"[]").is_none());
        assert!(deserialize(TIR_FUNCTION_CACHE_MAGIC).is_none());
        let mut corrupt = Vec::from(TIR_FUNCTION_CACHE_MAGIC);
        corrupt.extend_from_slice(b"not-messagepack");
        assert!(deserialize(&corrupt).is_none());
    }
}
