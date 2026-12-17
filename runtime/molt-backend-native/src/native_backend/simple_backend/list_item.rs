//! Cranelift's spelling of the shared list item generators
//! (`molt_codegen_abi::list_item`): `xs[i]` and `xs[i] = v` on an exact list
//! compile inline, over the frame builder's control and word primitives.

use super::*;
use molt_codegen_abi::iter_step::generate_iter_step;
use molt_codegen_abi::list_item::{
    ItemContainers, ListLocking, generate_list_append, generate_list_item_get,
    generate_list_item_set, generate_list_length,
};
use molt_codegen_abi::tee_step::generate_tee_next;
use molt_codegen_abi::word::WordBuilder;

fn list_item_builder<'a, 'b>(
    builder: &'a mut FunctionBuilder<'b>,
    sites: NativeFrameSites,
) -> NativeFrameBuilder<'a, 'b> {
    NativeFrameBuilder {
        words: NativeWords { builder },
        sites,
        attempts: Vec::new(),
        tasks: None,
    }
}

pub(crate) fn emit_list_length(
    builder: &mut FunctionBuilder<'_>,
    sites: NativeFrameSites,
    list: Value,
    cold: impl FnOnce(&mut FunctionBuilder<'_>) -> Value,
) -> Value {
    let mut b = list_item_builder(builder, sites);
    generate_list_length(&mut b, list, ListLocking::BUILD, |b| {
        cold(&mut *b.words.builder)
    })
}

/// `sequence[index]` as an owned word: the shared read of the `containers`
/// the site's proof admits, whose miss calls `cold`.
pub(crate) fn emit_list_item_get(
    builder: &mut FunctionBuilder<'_>,
    sites: NativeFrameSites,
    sequence: Value,
    index: Value,
    containers: ItemContainers,
    mut cold: impl FnMut(&mut FunctionBuilder<'_>) -> Value,
) -> Value {
    let mut b = list_item_builder(builder, sites);
    generate_list_item_get(
        &mut b,
        sequence,
        index,
        containers,
        ListLocking::BUILD,
        |b, ()| cold(&mut *b.words.builder),
    )
}

/// The inline arm of an unproven sequence iterator's step: the shared step,
/// answering False after a step and None on a miss, which calls nothing.
pub(crate) fn emit_iter_step(
    builder: &mut FunctionBuilder<'_>,
    sites: NativeFrameSites,
    iterator: Value,
    out: Value,
) -> Value {
    let mut b = list_item_builder(builder, sites);
    generate_iter_step(&mut b, iterator, out, ListLocking::BUILD, |b| {
        b.constant(molt_codegen_abi::box_none_bits() as u64)
    })
}

/// `next(reader)` on a proven tee reader: the shared step, whose miss calls
/// `cold` (`molt_next_builtin`).
pub(crate) fn emit_tee_next(
    builder: &mut FunctionBuilder<'_>,
    sites: NativeFrameSites,
    reader: Value,
    cold: impl FnOnce(&mut FunctionBuilder<'_>) -> Value,
) -> Value {
    let mut b = list_item_builder(builder, sites);
    generate_tee_next(&mut b, reader, ListLocking::BUILD, |b| {
        cold(&mut *b.words.builder)
    })
}

/// `list[index] = value`: the shared store, whose miss calls `cold`.
pub(crate) fn emit_list_item_set(
    builder: &mut FunctionBuilder<'_>,
    sites: NativeFrameSites,
    list: Value,
    index: Value,
    value: Value,
    success: Value,
    cold: impl FnOnce(&mut FunctionBuilder<'_>) -> Value,
) -> Value {
    let mut b = list_item_builder(builder, sites);
    generate_list_item_set(
        &mut b,
        list,
        index,
        value,
        ListLocking::BUILD,
        success,
        |b| cold(&mut *b.words.builder),
    )
}

/// `list.append(value)`: the shared inline append (`generate_list_append`),
/// answering `success` or what `cold` (the runtime append) returns.
pub(crate) fn emit_list_append(
    builder: &mut FunctionBuilder<'_>,
    sites: NativeFrameSites,
    list: Value,
    value: Value,
    success: Value,
    cold: impl FnOnce(&mut FunctionBuilder<'_>) -> Value,
) -> Value {
    let mut b = list_item_builder(builder, sites);
    generate_list_append(&mut b, list, value, ListLocking::BUILD, success, |b| {
        cold(&mut *b.words.builder)
    })
}

/// The owned word in `owner`'s closure payload at `offset`: the shared
/// closure slot read (`molt_codegen_abi::closure_slot`), which never misses.
pub(crate) fn emit_closure_load(
    builder: &mut FunctionBuilder<'_>,
    sites: NativeFrameSites,
    owner: Value,
    offset: Value,
) -> Value {
    let mut b = list_item_builder(builder, sites);
    molt_codegen_abi::closure_slot::generate_closure_load(&mut b, owner, offset)
}

/// Store the borrowed `value` in `owner`'s closure payload at `offset`; the
/// miss calls `cold`, the runtime entry.
pub(crate) fn emit_closure_store(
    builder: &mut FunctionBuilder<'_>,
    sites: NativeFrameSites,
    owner: Value,
    offset: Value,
    value: Value,
    cold: impl FnOnce(&mut FunctionBuilder<'_>),
) {
    let mut b = list_item_builder(builder, sites);
    molt_codegen_abi::closure_slot::generate_closure_store(
        &mut b,
        owner,
        offset,
        value,
        ListLocking::BUILD,
        |b| cold(&mut *b.words.builder),
    );
}
