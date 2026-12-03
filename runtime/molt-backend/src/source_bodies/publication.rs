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
        let positions: Vec<_> = kept()
            .filter_map(|(_, row)| position(row))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        // Row zero belongs to the activation's prestart site. Every source
        // location resolves against the same sorted rows that the sibling publishes.
        let indices: BTreeMap<_, _> = positions.iter().copied().zip(1_i64..).collect();
        let mut tail = Vec::with_capacity(self.ops.len());
        let mut kinds = BTreeSet::from([OpKind::TraceEnterSlot]);
        let mut string_operands = Vec::new();
        let mut last = None;
        let mut previous = OpKind::TraceEnterSlot;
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
            let site = position(&row);
            row.end_line = None;
            let op = &mut row.op;
            if let Some(args) = &mut op.args {
                for arg in args {
                    if let Some(input) = aliases.get(arg.as_str()) {
                        *arg = (*input).to_owned();
                    }
                }
            }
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
                matches!(kind, OpKind::Ret | OpKind::RetVoid) && previous == OpKind::TraceExit;
            if let Some(site) = site
                && !kind_omits_frame_location(kind)
                && !restore
                && !exit
            {
                let location = indices[&site];
                if last != Some(location) {
                    let mut marker = OpIR::new(OpKind::FrameSetLocation);
                    marker.value = Some(location);
                    marker.source_line = Some(site[0]);
                    marker.col_offset = Some(site[2]);
                    marker.end_col_offset = Some(site[3]);
                    tail.push(SourceOp {
                        op: marker,
                        end_line: None,
                    });
                    kinds.insert(OpKind::FrameSetLocation);
                    last = Some(location);
                }
            }
            if let Some(text) = &op.s_value {
                string_operands.push((tail.len() + 1, kind, op.source_line, text.clone()));
            }
            if kind_resets_frame_location(kind) {
                last = None;
            }
            previous = kind;
            kinds.insert(kind);
            tail.push(row);
        }
        Some(SourceFrameBody {
            entry_value: entry.value?,
            positions,
            kinds,
            string_operands,
            aliases: original_aliases,
            end_lines,
            tail_len: tail.len(),
            tail,
        })
    }
}
