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

    pub(super) fn marker(&mut self, row: &SourceOp) -> Option<OpIR> {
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
        let mut marker = None;
        if let Some(site) = position(row)
            && !kind_omits_frame_location(kind)
            && !restore
            && !exit
        {
            let location = self.indices[&site];
            if self.last != Some(location) {
                let mut update = OpIR::new(OpKind::FrameSetLocation);
                update.value = Some(location);
                update.source_line = Some(site[0]);
                update.col_offset = Some(site[2]);
                update.end_col_offset = Some(site[3]);
                marker = Some(update);
                self.last = Some(location);
            }
        }
        if kind_resets_frame_location(kind) {
            self.last = None;
        }
        self.previous = kind;
        marker
    }

    pub(super) fn from_body(ops: &[SourceOp]) -> Self {
        Self::from_rows(ops.iter())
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

fn write_location_varint(output: &mut Vec<u8>, mut value: u64) {
    while value >= 64 {
        output.push((value & 63) as u8 | 64);
        value >>= 6;
    }
    output.push(value as u8);
}

/// Sparse instructions with module-owned constants still unbound. Serialize
/// at the site rather than retaining a second copy of each candidate body.
pub struct AllocationRows<'a>(pub &'a super::DeclarationCall, pub &'a SourceOp);
pub struct FieldRows<'a>(pub &'a super::ReceiverField, pub &'a SourceOp);

fn template(kind: OpKind, args: Option<Vec<String>>, out: Option<&str>) -> SourceOp {
    let mut op = OpIR::new(kind);
    op.args = args;
    op.out = out.map(str::to_owned);
    SourceOp { op, end_line: None }
}

impl Serialize for AllocationRows<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let Self(site, source) = self;
        let op = &source.op;
        assert_eq!(op.kind, OpKind::CallFunc);
        let mut args = op.args.clone().expect("positional call");
        let instance = op.out.as_deref().expect("source call result");
        // The lookup and argument evaluation already happened. Allocation
        // consumes the class. Entry adopts self in its place and all remaining
        // operands, just like the ordinary source call's stack transfer.
        let class = std::mem::replace(&mut args[0], instance.to_owned());
        let allocation = template(OpKind::ObjectNewBound, Some(vec![class]), Some(instance));
        let mut entry = template(OpKind::CallInternal, Some(args), Some(&site.scratch));
        entry.op.cold_mut().argument_custody = op.cold().argument_custody.clone();
        // A field projection binds its second operand to an entry parameter
        // and its offset to the corresponding class-layout field.
        let projection = template(OpKind::Store, Some(vec![instance.to_owned()]), None);
        (allocation, entry, projection).serialize(serializer)
    }
}

impl Serialize for FieldRows<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let Self(site, source) = self;
        let op = &source.op;
        let (direct, checked) = match op.kind {
            OpKind::GetAttrGenericObj => (OpKind::Load, OpKind::GuardedFieldGet),
            OpKind::SetAttrGenericObj => (OpKind::Store, OpKind::GuardedFieldSet),
            _ => unreachable!("field relocation must name an attribute"),
        };
        let exact = template(direct, op.args.clone(), op.out.as_deref());
        let version = template(OpKind::Const, None, Some(&site.scratch));
        let mut args = op.args.clone().expect("receiver");
        args.insert(1, site.scratch.clone());
        let mut guarded = template(checked, Some(args), op.out.as_deref());
        guarded.op.s_value = op.s_value.clone();
        (exact, version, guarded).serialize(serializer)
    }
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
        let mut tail = Vec::with_capacity(self.ops.len());
        let mut facts = SourceOperationFacts::default();
        facts.observe(0, entry);
        let mut end_lines = Vec::new();
        for (source_index, source) in kept() {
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
            if let Some(marker) = locations.marker(source) {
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
