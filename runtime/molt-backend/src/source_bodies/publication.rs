//! Final operations for an ordinary synchronous frame whose lexical reads need no aliases.
//! The module publisher binds its entry symbol and publishes the sibling code object's table.

use super::{CallableBody, SourceOp};
use molt_ir::deterministic_hash::HashMap;
use molt_ir::tir::op_kinds_generated::{
    ExceptionEdgeKind, kind_omits_frame_location, kind_resets_frame_location,
};
use molt_ir::{OpIR, OpKind};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

type Position = [i64; 4];

#[derive(Serialize)]
pub struct SourceFrameBody {
    pub entry_value: i64,
    pub positions: Vec<Position>,
    pub kinds: BTreeSet<OpKind>,
    pub string_operands: Vec<(usize, OpKind, Option<i64>, String)>,
    pub tail_len: usize,
    pub tail: Vec<SourceOp>,
    // Only the information lost when the final operations are published.
    pub aliases: Vec<SourceOp>,
    pub end_lines: Vec<(usize, Option<u32>)>,
}

/// Sparse observations shared by encoded callable and initializer bodies.
#[derive(Default)]
pub struct SourceOperationFacts {
    pub kinds: BTreeSet<OpKind>,
    pub string_operands: Vec<(usize, OpKind, Option<i64>, String)>,
}

impl SourceOperationFacts {
    pub fn observe(&mut self, index: usize, op: &OpIR) {
        self.kinds.insert(op.kind);
        if let Some(text) = &op.s_value {
            self.string_operands
                .push((index, op.kind, op.source_line, text.clone()));
        }
    }
}

fn position(row: &SourceOp) -> Option<Position> {
    let op = &row.op;
    let line = op.source_line?;
    (line > 0).then_some([
        line,
        i64::from(row.end_line?),
        op.col_offset.unwrap_or(-1),
        op.end_col_offset.unwrap_or(-1),
    ])
}

/// One activation's source rows, indexed independently of emitted operation
/// count. Row zero is reserved for the prestart site in the code object.
pub(super) struct FrameLocations {
    indices: BTreeMap<Position, i64>,
    last: Option<i64>,
    previous: OpKind,
}

impl FrameLocations {
    pub(super) fn new(positions: impl IntoIterator<Item = Position>) -> Self {
        let mut indices: BTreeMap<_, _> = positions.into_iter().map(|site| (site, 0)).collect();
        for (index, cell) in (1_i64..).zip(indices.values_mut()) {
            *cell = index;
        }
        Self {
            indices,
            last: None,
            previous: OpKind::TraceEnterSlot,
        }
    }

    /// The location that a marker before `row` must publish, if one is due.
    pub(super) fn locate(&mut self, row: &SourceOp) -> Option<i64> {
        let op = &row.op;
        let kind = op.kind;
        let restore = op.cold().exception_source == Some(ExceptionEdgeKind::Unwind)
            && matches!(
                kind,
                OpKind::FrameHomeStore
                    | OpKind::FrameHomeCell
                    | OpKind::FrameHomePrivateCell
                    | OpKind::Call
            );
        let exit =
            matches!(kind, OpKind::Ret | OpKind::RetVoid) && self.previous == OpKind::TraceExit;
        let mut due = None;
        if let Some(site) = position(row)
            && !kind_omits_frame_location(kind)
            && !restore
            && !exit
        {
            let location = self.indices[&site];
            if self.last != Some(location) {
                due = Some(location);
                self.last = due;
            }
        }
        if kind_resets_frame_location(kind) {
            self.last = None;
        }
        self.previous = kind;
        due
    }

    pub(super) fn from_rows<'a>(ops: impl Iterator<Item = &'a SourceOp>) -> Self {
        Self::new(ops.filter_map(position))
    }

    pub(super) fn reset(&mut self) {
        self.last = None;
    }

    pub(super) fn positions(&self) -> Vec<Position> {
        self.indices.keys().copied().collect()
    }

    pub(super) fn code_table(&self, first_line: i64) -> Vec<u8> {
        let mut output = Vec::new();
        let mut previous = first_line;
        for &[line, end_line, column, end_column] in
            std::iter::once(&[first_line, first_line, -1, -1]).chain(self.indices.keys())
        {
            let delta = line - previous;
            let signed_delta = 2 * delta.unsigned_abs() + u64::from(delta < 0);
            let columns = column >= 0 && end_column >= 0;
            output.push(if columns { 0xf0 } else { 0xe8 });
            write_location_varint(&mut output, signed_delta);
            if columns {
                for field in [end_line - line, column + 1, end_column + 1] {
                    write_location_varint(
                        &mut output,
                        u64::try_from(field).expect("canonical source position"),
                    );
                }
            }
            previous = line;
        }
        output
    }
}

/// The operation that publishes `location` for the frame of `row`.
pub(super) fn location_marker(row: &SourceOp, location: i64) -> OpIR {
    let mut update = OpIR::new(OpKind::FrameSetLocation);
    update.value = Some(location);
    if let Some(site) = position(row) {
        update.source_line = Some(site[0]);
        update.col_offset = Some(site[2]);
        update.end_col_offset = Some(site[3]);
    }
    update
}

fn write_location_varint(output: &mut Vec<u8>, mut value: u64) {
    while value >= 64 {
        output.push((value & 63) as u8 | 64);
        value >>= 6;
    }
    output.push(value as u8);
}

impl CallableBody {
    pub fn frame_without_optional_captures(&self) -> Option<SourceFrameBody> {
        let entry = &self.ops.first()?.op;
        if entry.kind != OpKind::TraceEnterSlot {
            return None;
        }
        let mut aliases = HashMap::default();
        let mut removed = BTreeSet::new();
        let mut original_aliases = Vec::with_capacity(self.captures.len());
        for site in &self.captures {
            let alias = &self.ops.get(site.alias)?.op;
            let [input] = alias.args.as_deref()? else {
                return None;
            };
            if alias.kind != OpKind::BindingAlias || !removed.insert(site.alias) {
                return None;
            }
            aliases.insert(alias.out.as_deref()?, input.as_str());
            original_aliases.push(self.ops[site.alias].clone());
        }
        let kept = || {
            self.ops
                .iter()
                .enumerate()
                .skip(1)
                .filter(|(i, _)| !removed.contains(i))
        };
        let mut locations = FrameLocations::new(kept().filter_map(|(_, row)| position(row)));
        // Markers first, so that the published body owns no spare operations.
        let due: Vec<_> = kept().map(|(_, row)| locations.locate(row)).collect();
        let mut tail = Vec::with_capacity(due.len() + due.iter().flatten().count());
        let mut facts = SourceOperationFacts::default();
        facts.observe(0, entry);
        let mut end_lines = Vec::new();
        for ((source_index, source), due) in kept().zip(due) {
            // SourceOp carries columns exactly on located operations. Preserve
            // the exceptional multiline/missing end explicitly for an editable read.
            let usual_end = source.op.col_offset.and(source.op.source_line);
            if usual_end != source.end_line.map(i64::from) {
                end_lines.push((source_index, source.end_line));
            }
            if source.op.kind == OpKind::FrameSetLocation
                || source.op.kind == OpKind::TraceEnterSlot
            {
                return None;
            }
            let mut row = source.clone();
            if let Some(location) = due {
                let marker = location_marker(source, location);
                facts.observe(tail.len() + 1, &marker);
                tail.push(SourceOp {
                    op: marker,
                    end_line: None,
                });
            }
            row.end_line = None;
            let op = &mut row.op;
            if let Some(args) = &mut op.args {
                for arg in args {
                    if let Some(input) = aliases.get(arg.as_str()) {
                        *arg = (*input).to_owned();
                    }
                }
            }
            facts.observe(tail.len() + 1, op);
            tail.push(row);
        }
        Some(SourceFrameBody {
            entry_value: entry.value?,
            positions: locations.indices.into_keys().collect(),
            kinds: facts.kinds,
            string_operands: facts.string_operands,
            aliases: original_aliases,
            end_lines,
            tail_len: tail.len(),
            tail,
        })
    }
}
