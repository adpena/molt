use super::view_lifetime::ViewRefusalCause;
use super::*;
use crate::tir::blocks::{Terminator, TirBlock};
use crate::tir::function::TirFunction;
use crate::tir::ops::{OpCode, TirOp};
use crate::tir::passes::alias_analysis::build_alias_union_find;
use crate::tir::types::TirType;
use crate::tir::values::{TirValue, ValueId};

fn op(opcode: OpCode, operands: Vec<ValueId>, results: Vec<ValueId>) -> TirOp {
    TirOp::new(opcode, operands, results)
}

fn del_op(result: ValueId) -> TirOp {
    let mut o = op(OpCode::ObjectNewBound, vec![], vec![result]);
    o.set_flag(molt_ir::tir::op_flags::TirOpFlag::DefinesDel, true);
    o
}

fn del_call_bind(result: ValueId) -> TirOp {
    let mut o = op(OpCode::Call, vec![], vec![result]);
    o.origin = Some(molt_ir::OpKind::CallBind);
    o.set_flag(molt_ir::tir::op_flags::TirOpFlag::DefinesDel, true);
    o
}

fn original_kind_copy(
    kind: molt_ir::OpKind,
    operands: Vec<ValueId>,
    results: Vec<ValueId>,
) -> TirOp {
    let mut o = op(OpCode::Copy, operands, results);
    o.origin = Some(kind);
    o
}

fn func() -> TirFunction {
    TirFunction::new(
        "f".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    )
}

fn lattice(func: &TirFunction) -> OwnershipLattice {
    let aliases = build_alias_union_find(func);
    OwnershipLattice::compute(func, &aliases)
}

#[test]
fn direct_finalizer_object_is_sensitive() {
    let mut f = func();
    let a = f.fresh_value();
    let entry = f.block_mut(f.entry_block);
    entry.ops.push(del_op(a));
    entry.terminator = Terminator::Return { values: vec![] };

    let lat = lattice(&f);
    assert!(lat.is_finalizer_sensitive_root(a));
}

#[test]
fn iter_next_unboxed_value_result_root_is_conditionally_valid_without_finalizers() {
    let mut f = func();
    let iter = f.fresh_value();
    let value = f.fresh_value();
    let value_alias = f.fresh_value();
    let done = f.fresh_value();
    let entry = f.block_mut(f.entry_block);
    entry
        .ops
        .push(op(OpCode::IterNextUnboxed, vec![iter], vec![value, done]));
    let mut alias = op(OpCode::Copy, vec![value], vec![value_alias]);
    alias.origin = Some(molt_ir::OpKind::Copy);
    entry.ops.push(alias);
    entry.terminator = Terminator::Return { values: vec![] };

    let aliases = build_alias_union_find(&f);
    assert_eq!(
        aliases.root(value_alias),
        aliases.root(value),
        "the test fixture must prove conditional validity is stored per root"
    );
    let lat = OwnershipLattice::compute(&f, &aliases);
    let root_facts = OwnershipRootFacts::compute(&f, &aliases);
    assert!(
        lat.finalizer_sensitive_roots().is_empty(),
        "the conditional-validity fact must not depend on finalizer seeds"
    );
    assert!(
        root_facts.is_conditionally_valid_result_root(aliases.root(value)),
        "IterNextUnboxed result 0 root is valid only on the not-done edge"
    );
    assert!(
        root_facts.is_conditionally_valid_result_root(aliases.root(value_alias)),
        "transparent aliases of the value result share the conditional-validity root"
    );
    assert!(
        !root_facts.is_conditionally_valid_result_root(aliases.root(done)),
        "IterNextUnboxed result 1 is the done flag and is always valid"
    );
    assert_eq!(root_facts.conditionally_valid_result_roots().len(), 1);
}

fn iter_next_region(
    branch_on_done: bool,
    body_has_exception_entry: bool,
    split: bool,
) -> (Option<BlockId>, BlockId) {
    let mut f = func();
    let iter = f.fresh_value();
    let value = f.fresh_value();
    let done = f.fresh_value();
    let flag = f.fresh_value();
    // Keep both CFG paths executable; this fixture condition is not a literal.
    let flag_input = crate::fixture_support::append_parameter(&mut f, TirType::Bool);
    let exit = f.fresh_block();
    let body = f.fresh_block();
    let entry = f.entry_block;
    {
        let head = f.block_mut(entry);
        head.ops
            .push(op(OpCode::IterNextUnboxed, vec![iter], vec![value, done]));
        head.ops
            .push(op(OpCode::Copy, vec![flag_input], vec![flag]));
        head.terminator = Terminator::CondBranch {
            cond: if branch_on_done { done } else { flag },
            then_block: exit,
            then_args: vec![],
            else_block: body,
            else_args: vec![],
        };
    }
    let test_block = if split {
        let id = f.fresh_block();
        let head = f.block_mut(entry);
        let test = std::mem::replace(
            &mut head.terminator,
            Terminator::Branch {
                target: id,
                args: vec![],
            },
        );
        f.insert_block(crate::tir::blocks::TirBlock {
            id,
            args: vec![],
            ops: vec![],
            terminator: test,
        });
        id
    } else {
        body
    };
    let mut exit_ops = Vec::new();
    if body_has_exception_entry {
        f.label_id_map.insert(test_block.0, 5);
        let mut check = op(OpCode::CheckException, vec![], vec![]);
        check.set_exception_label(Some(5));
        exit_ops.push(check);
    }
    for (id, ops) in [(exit, exit_ops), (body, Vec::new())] {
        f.insert_block(crate::tir::blocks::TirBlock {
            id,
            args: vec![],
            ops,
            terminator: Terminator::Return { values: vec![] },
        });
    }
    let aliases = build_alias_union_find(&f);
    let facts = OwnershipRootFacts::compute(&f, &aliases);
    let ownership_region = facts.conditionally_valid_region(aliases.root(value));
    // Drop insertion and the iterator projections read one initialized region,
    // including across an empty block before the completion test (HF-1055).
    let regions = conditionally_valid_regions(&f, &aliases);
    assert_eq!(ownership_region, regions.get(&aliases.root(value)).copied());
    (ownership_region, body)
}

#[test]
fn iter_next_unboxed_value_region_is_its_sole_not_done_successor() {
    let (region, body) = iter_next_region(true, false, false);
    assert_eq!(region, Some(body), "the not-done arm initializes the value");
    let (region, _) = iter_next_region(true, true, false);
    assert_eq!(
        region, None,
        "a second entry into the not-done target can bypass initialization"
    );
    let (region, _) = iter_next_region(false, false, false);
    assert_eq!(
        region, None,
        "a branch on another flag says nothing about initialization"
    );
}

#[test]
fn split_completion_test_requires_exclusive_entry() {
    let (region, body) = iter_next_region(true, false, true);
    assert_eq!(region, Some(body));
    assert_eq!(iter_next_region(true, true, true).0, None);
    assert_eq!(iter_next_region(false, false, true).0, None);
}

#[test]
fn pending_step_projection_refuses_a_handler_using_the_item_before_another_step() {
    let mut f = func();
    let iter = crate::fixture_support::append_parameter(&mut f, TirType::DynBox);
    let item = f.fresh_value();
    let done = f.fresh_value();
    let pending = f.fresh_value();
    let cold = f.fresh_block();
    let test = f.fresh_block();
    let exit = f.fresh_block();
    let success = f.fresh_block();
    for id in [cold, test, exit, success] {
        f.insert_block(crate::tir::blocks::TirBlock {
            id,
            args: vec![],
            ops: vec![],
            terminator: Terminator::Return { values: vec![] },
        });
    }
    let branch = |cond, then_block, else_block| Terminator::CondBranch {
        cond,
        then_block,
        then_args: vec![],
        else_block,
        else_args: vec![],
    };
    let entry = f.block_mut(f.entry_block);
    entry
        .ops
        .push(op(OpCode::IterNextUnboxed, vec![iter], vec![item, done]));
    entry
        .ops
        .push(op(OpCode::ExceptionPending, vec![], vec![pending]));
    entry.terminator = branch(pending, cold, test);
    f.block_mut(test).terminator = branch(done, exit, success);
    let region = |f: &TirFunction| {
        let aliases = build_alias_union_find(f);
        conditionally_valid_regions(f, &aliases)
            .get(&aliases.root(item))
            .copied()
    };
    assert_eq!(region(&f), Some(success));
    f.block_mut(cold).terminator = Terminator::Branch {
        target: exit,
        args: vec![],
    };
    f.block_mut(exit).terminator = Terminator::Return { values: vec![item] };
    assert_eq!(region(&f), None);
}

#[test]
fn exception_creation_ref_values_select_only_exception_creation_copies() {
    let mut f = func();
    let source = f.fresh_value();
    let creation = f.fresh_value();
    let plain_copy = f.fresh_value();
    let direct_exception = f.fresh_value();
    let entry = f.block_mut(f.entry_block);
    entry.ops.push(original_kind_copy(
        molt_ir::OpKind::ExceptionNewBuiltinOne,
        vec![source],
        vec![creation],
    ));
    entry.ops.push(original_kind_copy(
        molt_ir::OpKind::ListNew,
        vec![],
        vec![plain_copy],
    ));
    entry
        .ops
        .push(op(OpCode::Call, vec![], vec![direct_exception]));
    entry.terminator = Terminator::Return { values: vec![] };

    let facts = exception_creation_ref_values(&f);
    assert!(facts.contains(&creation));
    assert!(!facts.contains(&plain_copy));
    assert!(!facts.contains(&direct_exception));
}

#[test]
fn copy_transparent_alias_obeys_declared_source_shape() {
    let mut f = func();
    let source = f.fresh_value();
    let alias_result = f.fresh_value();
    let extra = f.fresh_value();
    let fresh_result = f.fresh_value();

    let alias = original_kind_copy(molt_ir::OpKind::CopyVar, vec![source], vec![alias_result]);
    assert_eq!(
        copy_transparent_alias(&alias),
        Some(NoHeapCopyAlias {
            source,
            result: alias_result,
        })
    );

    let non_no_heap =
        original_kind_copy(molt_ir::OpKind::ListNew, vec![source], vec![fresh_result]);
    assert_eq!(copy_transparent_alias(&non_no_heap), None);

    let too_many_operands = original_kind_copy(
        molt_ir::OpKind::CopyVar,
        vec![source, extra],
        vec![alias_result],
    );
    assert_eq!(copy_transparent_alias(&too_many_operands), None);

    let too_many_results = original_kind_copy(
        molt_ir::OpKind::CopyVar,
        vec![source],
        vec![alias_result, extra],
    );
    assert_eq!(copy_transparent_alias(&too_many_results), None);

    let non_copy = op(OpCode::Call, vec![source], vec![alias_result]);
    assert_eq!(copy_transparent_alias(&non_copy), None);
}

#[test]
fn non_owning_copy_result_roots_are_lattice_facts() {
    let mut f = func();
    let source = f.fresh_value();
    let explicit_alias = f.fresh_value();
    let borrowed_observation = f.fresh_value();
    let bare_passthrough = f.fresh_value();
    let fresh = f.fresh_value();
    let owned_alias = f.fresh_value();
    let entry = f.block_mut(f.entry_block);
    entry
        .ops
        .push(op(OpCode::ObjectNewBound, vec![], vec![source]));
    entry.ops.push(original_kind_copy(
        molt_ir::OpKind::Copy,
        vec![source],
        vec![explicit_alias],
    ));
    entry.ops.push(original_kind_copy(
        molt_ir::OpKind::FunctionClosureBits,
        vec![source],
        vec![borrowed_observation],
    ));
    entry
        .ops
        .push(op(OpCode::Copy, vec![source], vec![bare_passthrough]));
    entry.ops.push(original_kind_copy(
        molt_ir::OpKind::ListNew,
        vec![source],
        vec![fresh],
    ));
    entry.ops.push(original_kind_copy(
        molt_ir::OpKind::BindingAlias,
        vec![source],
        vec![owned_alias],
    ));
    entry.terminator = Terminator::Return { values: vec![] };

    let aliases = build_alias_union_find(&f);
    assert_eq!(
        aliases.root(explicit_alias),
        aliases.root(source),
        "explicit no-heap moves must already share the source root"
    );
    assert_eq!(
        aliases.root(borrowed_observation),
        borrowed_observation,
        "borrowed observations remain independent roots and need the lattice fact"
    );
    assert_eq!(
        aliases.root(bare_passthrough),
        aliases.root(source),
        "bare Copy passthroughs are already folded aliases"
    );
    assert_eq!(
        aliases.root(owned_alias),
        owned_alias,
        "owned aliases keep a distinct ownership root"
    );
    let root_facts = OwnershipRootFacts::compute(&f, &aliases);
    assert!(
        root_facts.is_non_owning_copy_result_root(borrowed_observation),
        "borrowed closure observations carry no result owner"
    );
    assert!(
        !root_facts.is_non_owning_copy_result_root(aliases.root(bare_passthrough)),
        "folded bare Copy aliases must not mark their source root non-droppable"
    );
    assert!(
        !root_facts.is_non_owning_copy_result_root(aliases.root(explicit_alias)),
        "explicit aliases are handled by alias-root folding, not this root set"
    );
    assert!(
        !root_facts.is_non_owning_copy_result_root(fresh),
        "fresh-owned Copy results keep their independent drop obligation"
    );
    assert!(
        !root_facts.is_non_owning_copy_result_root(owned_alias),
        "owned alias Copy results keep their independent drop obligation"
    );
}

#[test]
fn parameter_and_stack_roots_are_lattice_drop_eligibility_facts() {
    let mut f = TirFunction::new(
        "param_stack".into(),
        vec![TirType::Str],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let param = f.block(f.entry_block).args[0].id;
    let stack = f.fresh_value();
    let heap = f.fresh_value();
    let place = f.fresh_value();
    let reservation = op(OpCode::SplicedFrameSlot, vec![], vec![place]);
    let entry = f.block_mut(f.entry_block);
    entry.ops.push(op(OpCode::StackAlloc, vec![], vec![stack]));
    entry
        .ops
        .push(op(OpCode::ObjectNewBound, vec![], vec![heap]));
    entry.ops.push(reservation.clone());
    entry.terminator = Terminator::Return { values: vec![] };

    let aliases = build_alias_union_find(&f);
    let root_facts = OwnershipRootFacts::compute(&f, &aliases);
    assert!(
        root_facts.is_borrowed_parameter_root(param),
        "entry block args are borrowed from the caller"
    );
    assert!(
        !root_facts.is_drop_owned_root_candidate(param),
        "borrowed parameter roots are not function-owned drop candidates"
    );
    // HF-1216. Raw activation storage has no Python object to release.
    assert!(!root_facts.is_drop_owned_root_candidate(place));
    assert!(!OwnershipRootFacts::result_holds_own_reference(
        &reservation,
        place,
        &aliases
    ));
    assert!(
        root_facts.is_drop_owned_root_candidate(stack),
        "unsupported boxed stack roots do not mint no-release facts"
    );
    assert!(
        root_facts.is_drop_owned_root_candidate(heap),
        "ordinary heap roots remain function-owned drop candidates"
    );
}

#[test]
fn drop_eligibility_combines_root_facts_and_raw_scalar_filter() {
    let mut f = TirFunction::new(
        "drop_eligibility".into(),
        vec![TirType::Str],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let param = f.block(f.entry_block).args[0].id;
    let stack = f.fresh_value();
    let heap = f.fresh_value();
    let heap_alias = f.fresh_value();
    let raw = f.fresh_value();
    let borrowed_observation = f.fresh_value();
    let entry = f.block_mut(f.entry_block);
    entry.ops.push(op(OpCode::StackAlloc, vec![], vec![stack]));
    entry
        .ops
        .push(op(OpCode::ObjectNewBound, vec![], vec![heap]));
    entry.ops.push(original_kind_copy(
        molt_ir::OpKind::Copy,
        vec![heap],
        vec![heap_alias],
    ));
    entry.ops.push(TirOp::const_int(27, raw));
    entry.ops.push(original_kind_copy(
        molt_ir::OpKind::FunctionClosureBits,
        vec![heap],
        vec![borrowed_observation],
    ));
    entry.terminator = Terminator::Return { values: vec![] };

    let aliases = build_alias_union_find(&f);
    let root_facts = OwnershipRootFacts::compute(&f, &aliases);
    let raw_scalars = molt_ir::deterministic_hash::HashSet::from_iter([raw]);
    let eligibility = DropEligibility::new(&aliases, &root_facts, &raw_scalars);
    assert!(
        eligibility.is_droppable(heap),
        "ordinary heap roots are droppable"
    );
    assert!(
        !eligibility.is_droppable(param),
        "borrowed parameter roots are not droppable"
    );
    assert!(
        eligibility.is_droppable(stack),
        "boxed allocation roots retain RC obligations"
    );
    assert!(
        !eligibility.is_droppable(raw),
        "raw scalar roots carry no heap release obligation"
    );
    assert!(
        !eligibility.is_droppable(heap_alias),
        "transparent aliases are not independently droppable"
    );
    assert!(
        !eligibility.is_droppable(borrowed_observation),
        "self-rooting unknown Copy results fail closed as non-droppable"
    );
}

#[test]
fn python_lifetime_facts_track_bound_slots_and_explicit_releases() {
    let mut f = func();
    let bound = f.fresh_value();
    let stored = f.fresh_value();
    let loaded = f.fresh_value();
    let explicit = f.fresh_value();
    let missing = f.fresh_value();
    let deleted = f.fresh_value();
    let boundary = f.fresh_value();
    let boundary_stored = f.fresh_value();
    let compiler_slot = f.fresh_value();
    let compiler_slot_stored = f.fresh_value();
    let stack = f.fresh_value();
    let stack_stored = f.fresh_value();
    let statement = f.fresh_value();
    let deferred = f.fresh_value();
    let iterator = f.fresh_value();
    let conditional_value = f.fresh_value();
    let conditional_done = f.fresh_value();
    let conditional_stored = f.fresh_value();
    let entry = f.block_mut(f.entry_block);
    let mut bound_op = op(OpCode::ObjectNewBound, vec![], vec![bound]);
    bound_op.set_flag(molt_ir::tir::op_flags::TirOpFlag::BoundLocal, true);
    entry.ops.push(bound_op);
    entry.ops.push(original_kind_copy(
        molt_ir::OpKind::StoreVar,
        vec![bound],
        vec![stored],
    ));
    entry.ops.push(original_kind_copy(
        molt_ir::OpKind::LoadVar,
        vec![stored],
        vec![loaded],
    ));
    entry.ops.push(op(OpCode::DecRef, vec![explicit], vec![]));
    entry
        .ops
        .push(op(OpCode::DeleteVar, vec![missing, loaded], vec![deleted]));
    entry.ops.push(del_op(boundary));
    let mut boundary_store = original_kind_copy(
        molt_ir::OpKind::StoreVar,
        vec![boundary],
        vec![boundary_stored],
    );
    boundary_store.set_flag(molt_ir::tir::op_flags::TirOpFlag::BoundLocal, true);
    entry.ops.push(boundary_store);
    // A compiler slot (a phi transport) holding a finalizer-bearing value:
    // no binding, so its value dies at its last use (HF-1054).
    entry.ops.push(del_op(compiler_slot));
    entry.ops.push(original_kind_copy(
        molt_ir::OpKind::StoreVar,
        vec![compiler_slot],
        vec![compiler_slot_stored],
    ));
    entry.ops.push(op(OpCode::StackAlloc, vec![], vec![stack]));
    entry.ops.push(original_kind_copy(
        molt_ir::OpKind::StoreVar,
        vec![stack],
        vec![stack_stored],
    ));
    entry
        .ops
        .push(op(OpCode::ObjectNewBound, vec![], vec![statement]));
    let mut deferred_op = op(OpCode::ObjectNewBound, vec![], vec![deferred]);
    deferred_op.set_flag(molt_ir::tir::op_flags::TirOpFlag::BoundLocal, true);
    entry.ops.push(deferred_op);
    let mut iter_next = op(
        OpCode::IterNextUnboxed,
        vec![iterator],
        vec![conditional_value, conditional_done],
    );
    iter_next.set_flag(molt_ir::tir::op_flags::TirOpFlag::BoundLocal, true);
    entry.ops.push(iter_next);
    entry.ops.push(original_kind_copy(
        molt_ir::OpKind::StoreVar,
        vec![conditional_value],
        vec![conditional_stored],
    ));
    entry.terminator = Terminator::Return { values: vec![] };

    let aliases = build_alias_union_find(&f);
    let facts = PythonLifetimeFacts::compute(&f, &aliases);
    let bound_root = aliases.root(bound);
    let loaded_root = aliases.root(loaded);
    let boundary_root = aliases.root(boundary);
    let compiler_slot_root = aliases.root(compiler_slot);
    let stack_root = aliases.root(stack);
    let statement_root = aliases.root(statement);
    let deferred_root = aliases.root(deferred);
    let conditional_root = aliases.root(conditional_value);
    assert!(
        facts.has_explicit_release_boundary(aliases.root(explicit))
            && facts.has_explicit_release_boundary(loaded_root),
        "DecRef and DeleteVar old-slot operands are explicit release roots"
    );
    let root_facts = OwnershipRootFacts::compute(&f, &aliases);
    let liveness = crate::tir::analysis::AnalysisManager::new()
        .get::<crate::tir::passes::liveness::TirLiveness>(&f)
        .clone();
    let drop_eligibility = DropEligibility::new(&aliases, &root_facts, &liveness.raw_scalars);
    assert!(
        facts.is_statement_release_boundary_root(statement_root, &drop_eligibility),
        "droppable non-slot roots can release at statement finalizer boundaries"
    );
    assert!(
        !facts.is_statement_release_boundary_root(boundary_root, &drop_eligibility),
        "local-store roots defer to the Python boundary instead of statement release"
    );
    assert!(
        !facts.is_statement_release_boundary_root(bound_root, &drop_eligibility),
        "explicit release roots do not receive a second statement release"
    );
    assert!(
        !facts.is_statement_release_boundary_root(stack_root, &drop_eligibility),
        "local-store-bound roots are not statement release roots"
    );
    assert!(
        facts.is_return_boundary_deferred_root(deferred_root, &drop_eligibility),
        "bound_local attrs define Python return-boundary deferral roots"
    );
    assert_eq!(
        facts.return_boundary_candidate_roots(&drop_eligibility),
        [deferred_root].into_iter().collect(),
        "only positively named, independently owned, non-slot roots reach the return planner"
    );
    assert!(
        !facts.is_return_boundary_deferred_root(bound_root, &drop_eligibility)
            && !facts.is_return_boundary_deferred_root(loaded_root, &drop_eligibility),
        "slot-backed local roots keep their del/rebinding boundary"
    );
    assert!(
        !facts.is_return_boundary_deferred_root(conditional_root, &drop_eligibility),
        "conditionally-valid results are not total definitions and cannot defer to an unconditional return boundary"
    );
    let lat = OwnershipLattice::compute(&f, &aliases);
    let boundary_roots = facts.boundary_release_roots(&drop_eligibility);
    assert!(
        boundary_roots.contains(&boundary_root),
        "bound_local local-store roots are Python boundary release roots"
    );
    assert!(
        lat.is_finalizer_sensitive_root(compiler_slot_root)
            && !boundary_roots.contains(&compiler_slot_root)
            && CustodyColumn::compute(&f, &facts, &drop_eligibility).state(compiler_slot_root)
                == Some(Custody::Temporary),
        "a finalizer does not make an unmarked compiler slot a Python binding"
    );
    assert!(
        !boundary_roots.contains(&bound_root),
        "explicitly released local-store roots must not get a second boundary release"
    );
    assert!(
        !boundary_roots.contains(&stack_root),
        "non-finalizer local-store roots do not require scope-exit deferral"
    );
    assert!(
        !boundary_roots.contains(&conditional_root),
        "conditionally-valid local-store roots must release only on valid paths"
    );
}

#[test]
fn statement_release_plan_filters_and_sorts_boundary_roots() {
    let mut f = func();
    let statement_list = f.fresh_value();
    let statement = f.fresh_value();
    let local_list = f.fresh_value();
    let local = f.fresh_value();
    let local_slot = f.fresh_value();
    let explicit_list = f.fresh_value();
    let explicit = f.fresh_value();
    let entry_id = f.entry_block;
    let entry = f.block_mut(entry_id);
    entry
        .ops
        .push(op(OpCode::BuildList, vec![], vec![statement_list]));
    entry.ops.push(del_op(statement));
    entry.ops.push(original_kind_copy(
        molt_ir::OpKind::ListAppend,
        vec![statement_list, statement],
        vec![],
    ));
    entry
        .ops
        .push(op(OpCode::BuildList, vec![], vec![local_list]));
    entry.ops.push(del_op(local));
    entry.ops.push(original_kind_copy(
        molt_ir::OpKind::StoreVar,
        vec![local],
        vec![local_slot],
    ));
    entry.ops.push(original_kind_copy(
        molt_ir::OpKind::ListAppend,
        vec![local_list, local],
        vec![],
    ));
    entry
        .ops
        .push(op(OpCode::BuildList, vec![], vec![explicit_list]));
    entry.ops.push(del_op(explicit));
    entry.ops.push(op(OpCode::DecRef, vec![explicit], vec![]));
    entry.ops.push(original_kind_copy(
        molt_ir::OpKind::ListAppend,
        vec![explicit_list, explicit],
        vec![],
    ));
    entry.terminator = Terminator::Return { values: vec![] };

    let aliases = build_alias_union_find(&f);
    let root_facts = OwnershipRootFacts::compute(&f, &aliases);
    let lattice = OwnershipLattice::compute(&f, &aliases);
    let lifetime_facts = PythonLifetimeFacts::compute(&f, &aliases);
    let drop_eligibility = DropEligibility::new(&aliases, &root_facts, &HashSet::default());
    let plan = StatementReleasePlan::compute(&lattice, &lifetime_facts, &drop_eligibility);
    let statement_root = aliases.root(statement);
    let local_root = aliases.root(local);
    let explicit_root = aliases.root(explicit);

    assert!(
        plan.contains_released_root(statement_root),
        "ordinary finalizer producer temps release at their storage statement"
    );
    assert!(
        !plan.contains_released_root(local_root),
        "slot/local-managed roots defer to their Python lifetime boundary"
    );
    assert!(
        !plan.contains_released_root(explicit_root),
        "explicit DecRef roots do not receive a second statement release"
    );
    assert_eq!(
        plan.after_op()
            .get(&entry_id)
            .and_then(|by_op| by_op.get(&2))
            .cloned(),
        Some(vec![statement_root]),
        "the release plan stores sorted root-space releases by exact op boundary"
    );
}

#[test]
fn container_absorbing_finalizer_object_is_sensitive() {
    // The c_scope shape: `bag = [A()]` -> BuildList absorbs the __del__ object,
    // so the list value must also be finalizer-sensitive (releasing it fires A).
    let mut f = func();
    let a = f.fresh_value();
    let list = f.fresh_value();
    let entry = f.block_mut(f.entry_block);
    entry.ops.push(del_op(a));
    entry.ops.push(op(OpCode::BuildList, vec![a], vec![list]));
    entry.terminator = Terminator::Return { values: vec![] };

    let lat = lattice(&f);
    assert!(
        lat.is_finalizer_sensitive_root(a),
        "the __del__ object is sensitive"
    );
    assert!(
        lat.is_finalizer_sensitive_root(list),
        "the list absorbing the __del__ object must be sensitive (#58 c_scope)"
    );
    assert!(
        lat.statement_release_finalizer_boundaries()
            .iter()
            .any(|boundary| boundary.op_index == 1 && boundary.root == a),
        "the producer temp has a separate absorption-boundary release fact"
    );
}

#[test]
fn copy_list_new_absorbing_finalizer_object_is_sensitive() {
    // Real SimpleIR lowering preserves `list_new` as Copy{origin}
    // rather than canonicalizing it to BuildList. The generated
    // result-absorption fact must cover that spelling without aliasing it.
    let mut f = func();
    let a = f.fresh_value();
    let list = f.fresh_value();
    let entry = f.block_mut(f.entry_block);
    entry.ops.push(del_op(a));
    entry.ops.push(original_kind_copy(
        molt_ir::OpKind::ListNew,
        vec![a],
        vec![list],
    ));
    entry.terminator = Terminator::Return { values: vec![] };

    let lat = lattice(&f);
    assert!(lat.is_finalizer_sensitive_root(a));
    assert!(
        lat.is_finalizer_sensitive_root(list),
        "Copy-preserved list_new must absorb the __del__ object's lifetime"
    );
    assert!(
        lat.statement_release_finalizer_boundaries()
            .iter()
            .any(|boundary| boundary.op_index == 1 && boundary.root == a),
        "Copy-preserved list_new must mark the absorbed producer"
    );
}

#[test]
fn copy_class_def_absorbs_descriptor_into_class_owner() {
    let mut f = func();
    let name = f.fresh_value();
    let descriptor = f.fresh_value();
    let class_obj = f.fresh_value();
    let entry_id = f.entry_block;
    let entry = f.block_mut(entry_id);
    entry.ops.push(del_op(descriptor));
    entry.ops.push(original_kind_copy(
        molt_ir::OpKind::ClassDef,
        vec![name, descriptor],
        vec![class_obj],
    ));
    entry.terminator = Terminator::Return { values: vec![] };

    let aliases = build_alias_union_find(&f);
    let descriptor_root = aliases.root(descriptor);
    let class_obj_root = aliases.root(class_obj);
    let lat = OwnershipLattice::compute(&f, &aliases);
    assert!(lat.is_finalizer_sensitive_root(descriptor_root));
    assert!(
        lat.is_finalizer_sensitive_root(class_obj_root),
        "Copy-preserved class_def must keep class-body descriptor lifetime behind the class owner"
    );
    assert!(
        lat.statement_release_finalizer_boundaries()
            .iter()
            .any(|boundary| {
                boundary.block == entry_id
                    && boundary.op_index == 1
                    && boundary.root == descriptor_root
            }),
        "class_def must expose the exact class-construction absorption boundary (the absorbed descriptor temp)"
    );
}

#[test]
fn call_bind_defines_del_into_list_new_is_sensitive() {
    // Finalizer classes decline OBJECT_NEW_BOUND constructor folding, so the
    // real frontend shape is CALL_BIND(class_ref, callargs) -> list_new.
    let mut f = func();
    let a = f.fresh_value();
    let list = f.fresh_value();
    let entry = f.block_mut(f.entry_block);
    entry.ops.push(del_call_bind(a));
    entry.ops.push(original_kind_copy(
        molt_ir::OpKind::ListNew,
        vec![a],
        vec![list],
    ));
    entry.terminator = Terminator::Return { values: vec![] };

    let lat = lattice(&f);
    assert!(
        lat.is_finalizer_sensitive_root(a),
        "defines_del call result is the owning finalizer root"
    );
    assert!(
        lat.is_finalizer_sensitive_root(list),
        "Copy-preserved list_new must absorb the call-created finalizer object"
    );
    assert!(
        lat.statement_release_finalizer_boundaries()
            .iter()
            .any(|boundary| boundary.op_index == 1 && boundary.root == a),
        "call-created finalizer temp must release at the list_new boundary"
    );
}

#[test]
fn slice_construction_absorbs_finalizer_bounds_in_both_spellings() {
    // `slice(A(), None)` keeps its bound alive until the slice dies. Real
    // SimpleIR keeps `slice_new` as Copy{origin}; first-class
    // BuildSlice, which admits omitted bounds, shares the generated fact.
    for first_class in [false, true] {
        let mut f = func();
        let a = f.fresh_value();
        let slice = f.fresh_value();
        let stop = f.fresh_value();
        let step = f.fresh_value();
        let entry = f.block_mut(f.entry_block);
        entry.ops.push(del_op(a));
        entry.ops.push(if first_class {
            op(OpCode::BuildSlice, vec![a], vec![slice])
        } else {
            original_kind_copy(molt_ir::OpKind::SliceNew, vec![a, stop, step], vec![slice])
        });
        entry.terminator = Terminator::Return { values: vec![] };

        let lat = lattice(&f);
        assert!(lat.is_finalizer_sensitive_root(a));
        assert!(
            lat.is_finalizer_sensitive_root(slice),
            "slice construction (first class: {first_class}) must absorb the __del__ bound"
        );
        assert!(
            lat.statement_release_finalizer_boundaries()
                .iter()
                .any(|boundary| boundary.op_index == 1 && boundary.root == a),
            "slice construction (first class: {first_class}) must mark the absorbed producer"
        );
    }
}

#[test]
fn list_append_absorbs_producer_into_existing_container() {
    let mut f = func();
    let list = f.fresh_value();
    let a = f.fresh_value();
    let a_alias = f.fresh_value();
    let entry = f.block_mut(f.entry_block);
    entry.ops.push(op(OpCode::BuildList, vec![], vec![list]));
    entry.ops.push(del_op(a));
    entry.ops.push(original_kind_copy(
        molt_ir::OpKind::Copy,
        vec![a],
        vec![a_alias],
    ));
    entry.ops.push(original_kind_copy(
        molt_ir::OpKind::ListAppend,
        vec![list, a_alias],
        vec![],
    ));
    entry.terminator = Terminator::Return { values: vec![] };

    let aliases = build_alias_union_find(&f);
    assert_eq!(
        aliases.root(a_alias),
        aliases.root(a),
        "the test fixture must prove finalizer facts are stored per root"
    );
    let lat = OwnershipLattice::compute(&f, &aliases);
    let a_root = aliases.root(a);
    assert!(
        lat.is_finalizer_sensitive_root(a_root),
        "the finalizer-sensitive producer root survives transparent aliases"
    );
    assert!(
        lat.is_finalizer_sensitive_root(list),
        "list_append must make the existing container finalizer-sensitive"
    );
    assert!(
        lat.statement_release_finalizer_boundaries()
            .iter()
            .any(|boundary| boundary.op_index == 3 && boundary.root == a_root),
        "list_append must expose the exact absorbed producer root boundary (the appended producer temp)"
    );
}

#[test]
fn module_set_attr_absorbs_value_into_module_storage() {
    let mut f = func();
    let module = f.fresh_value();
    let name = f.fresh_value();
    let a = f.fresh_value();
    let list = f.fresh_value();
    let entry_id = f.entry_block;
    let entry = f.block_mut(entry_id);
    entry.ops.push(del_op(a));
    entry.ops.push(original_kind_copy(
        molt_ir::OpKind::ListNew,
        vec![a],
        vec![list],
    ));
    entry
        .ops
        .push(op(OpCode::ModuleSetAttr, vec![module, name, list], vec![]));
    entry.terminator = Terminator::Return { values: vec![] };

    let mut lowered = f.clone();
    assert!(
        crate::tir::passes::native_call_expansion::lower_positional_runtime_calls(&mut lowered)
    );
    assert_eq!(lowered.block(entry_id).ops[2].results.len(), 1);
    for body in [&f, &lowered] {
        let lat = lattice(body);
        assert!(lat.is_finalizer_sensitive_root(a));
        assert!(
            lat.is_finalizer_sensitive_root(list),
            "list_new keeps the finalizer-bearing element behind the list owner"
        );
        assert!(
            lat.is_finalizer_sensitive_root(module),
            "module storage now owns a finalizer-sensitive value"
        );
        assert!(
            lat.statement_release_finalizer_boundaries()
                .iter()
                .any(|boundary| {
                    boundary.block == entry_id && boundary.op_index == 2 && boundary.root == list
                }),
            "module_set_attr must release the compiler-owned value ref at the exact storage absorption boundary"
        );
    }
}

#[test]
fn list_pop_result_inherits_finalizer_sensitivity_from_container() {
    let mut f = func();
    let a = f.fresh_value();
    let list = f.fresh_value();
    let popped = f.fresh_value();
    let entry = f.block_mut(f.entry_block);
    entry.ops.push(del_op(a));
    entry.ops.push(original_kind_copy(
        molt_ir::OpKind::ListNew,
        vec![a],
        vec![list],
    ));
    entry.ops.push(original_kind_copy(
        molt_ir::OpKind::ListPop,
        vec![list],
        vec![popped],
    ));
    entry.terminator = Terminator::Return { values: vec![] };

    let lat = lattice(&f);
    assert!(lat.is_finalizer_sensitive_root(list));
    assert!(
        lat.is_finalizer_sensitive_root(popped),
        "list_pop result must inherit finalizer sensitivity from the source container \
         (the discarded pop result then releases via the normal dead-result DecRef path)"
    );
}

#[test]
fn non_finalizer_function_has_empty_set() {
    let mut f = func();
    let a = f.fresh_value();
    let list = f.fresh_value();
    let entry = f.block_mut(f.entry_block);
    // A plain object with no __del__ + a list of it: nothing is sensitive.
    entry.ops.push(op(OpCode::ObjectNewBound, vec![], vec![a]));
    entry.ops.push(op(OpCode::BuildList, vec![a], vec![list]));
    entry.terminator = Terminator::Return { values: vec![] };

    let lat = lattice(&f);
    assert!(lat.finalizer_sensitive_roots().is_empty());
}

#[test]
fn nested_container_propagates() {
    // `[[A()]]` â€” the inner and outer list are both sensitive (fixpoint).
    let mut f = func();
    let a = f.fresh_value();
    let inner = f.fresh_value();
    let outer = f.fresh_value();
    let entry = f.block_mut(f.entry_block);
    entry.ops.push(del_op(a));
    entry.ops.push(op(OpCode::BuildList, vec![a], vec![inner]));
    entry
        .ops
        .push(op(OpCode::BuildList, vec![inner], vec![outer]));
    entry.terminator = Terminator::Return { values: vec![] };

    let lat = lattice(&f);
    assert!(lat.is_finalizer_sensitive_root(inner));
    assert!(lat.is_finalizer_sensitive_root(outer));
}

#[test]
fn declared_custody_owns_transferred_parameters_and_adopts_operands() {
    let mut f = TirFunction::new(
        "custody".into(),
        vec![TirType::DynBox, TirType::DynBox],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    f.set_parameter_custody(&[ParameterCustody::Borrowed, ParameterCustody::Transferred]);
    let borrowed = f.block(f.entry_block).args[0].id;
    let transferred = f.block(f.entry_block).args[1].id;
    let value = f.fresh_value();
    let builder = f.fresh_value();
    let entry = f.block_mut(f.entry_block);
    entry
        .ops
        .push(op(OpCode::ObjectNewBound, vec![], vec![value]));
    entry.terminator = Terminator::Return { values: vec![] };

    let mut call = op(
        OpCode::Call,
        vec![borrowed, value, value, transferred],
        vec![],
    );
    call.set_argument_custody(&[
        ParameterCustody::Borrowed,
        ParameterCustody::Transferred,
        ParameterCustody::Transferred,
        ParameterCustody::Borrowed,
    ]);
    use OperandTransfer::{Adopted, Borrowed, Consumed};
    assert_eq!(
        op_transferred_operands(&call).collect::<Vec<_>>(),
        [Borrowed, Adopted, Adopted, Borrowed],
        "typed custody adopts each position, a repeated root included"
    );
    let mut bind = op(OpCode::Call, vec![borrowed, builder], vec![]);
    bind.origin = Some(molt_ir::OpKind::CallBind);
    assert_eq!(
        op_transferred_operands(&bind).collect::<Vec<_>>(),
        [Borrowed, Consumed],
        "call_bind consumes the CallArgs builder it frees"
    );
    bind.set_argument_custody(&[ParameterCustody::Transferred, ParameterCustody::Transferred]);
    assert_eq!(
        op_transferred_operands(&bind).collect::<Vec<_>>(),
        [Adopted, Consumed],
        "a position both declare is consumed"
    );
    let release = op(OpCode::DecRef, vec![value], vec![]);
    assert_eq!(
        op_transferred_operands(&release).collect::<Vec<_>>(),
        [Borrowed],
        "an explicit release ends the holder's own reference; it takes nothing"
    );

    let aliases = build_alias_union_find(&f);
    let root_facts = OwnershipRootFacts::compute(&f, &aliases);
    let eligibility = DropEligibility::new(&aliases, &root_facts, &HashSet::default());
    let facts = PythonLifetimeFacts::compute(&f, &aliases);
    assert!(
        root_facts.is_borrowed_parameter_root(borrowed) && !eligibility.is_droppable(borrowed),
        "a borrowed parameter stays the caller's"
    );
    assert!(
        !root_facts.is_borrowed_parameter_root(transferred)
            && eligibility.is_droppable(transferred),
        "a transferred parameter is function-owned"
    );
    assert!(
        !eligibility.return_requires_owned_publication(transferred),
        "returning a transferred parameter moves its reference"
    );
    assert_eq!(
        facts.boundary_release_roots(&eligibility),
        [transferred].into_iter().collect(),
        "a transferred parameter is a Python binding released at its boundary"
    );
    assert!(
        !facts.is_statement_release_boundary_root(transferred, &eligibility),
        "a parameter binding is never a statement temporary"
    );
}

/// A replaced result keeps the owner its operation's result contract gave it,
/// by the result eligibility DropInsertion reads, and gains none. Five results
/// are rewritten into copies of one string, as value numbering rewrites a result
/// into a copy of its equal:
/// * an owned `Call` result that is read keeps its reference as an owned alias;
/// * a public dictionary lookup's independent +1 stays an owned alias;
/// * a borrowed frame binding view, its own alias root yet no owner, stays a
///   transparent copy;
/// * a plain copy's result forwards the string's reference and stays a
///   transparent copy;
/// * an owned result that nothing reads names nothing and stays transparent.
///
/// DropInsertion then releases the string and both kept owners once each.
#[test]
fn replaced_results_keep_exactly_the_owners_they_had() {
    let mut f = func();
    let text = f.fresh_value();
    let (owned, lookup, borrowed, guarded, unread) = (
        f.fresh_value(),
        f.fresh_value(),
        f.fresh_value(),
        f.fresh_value(),
        f.fresh_value(),
    );
    let string = op(OpCode::Call, vec![], vec![text]);
    f.value_types.insert(text, TirType::Str);
    let guard = op(OpCode::Copy, vec![text], vec![guarded]);
    let mut borrowed_view =
        original_kind_copy(molt_ir::OpKind::FrameHomeLoad, vec![], vec![borrowed]);
    borrowed_view.payload = molt_ir::tir::ops::OpPayload::FrameHome(0);
    let replaced = vec![
        op(OpCode::Call, vec![text], vec![owned]),
        original_kind_copy(
            molt_ir::OpKind::DictGet,
            vec![text, text, text],
            vec![lookup],
        ),
        borrowed_view,
        guard,
        op(OpCode::Call, vec![text], vec![unread]),
    ];
    let entry = f.block_mut(f.entry_block);
    entry.ops.push(string);
    entry.ops.extend(replaced.iter().cloned());
    entry.ops.push(op(
        OpCode::WarnStderr,
        vec![owned, lookup, borrowed, guarded],
        vec![],
    ));
    entry.terminator = Terminator::Return { values: vec![] };

    // The per-operation query is the root facts' result eligibility.
    let aliases = build_alias_union_find(&f);
    let root_facts = OwnershipRootFacts::compute(&f, &aliases);
    for operation in &replaced {
        let result = operation.results[0];
        assert_eq!(
            OwnershipRootFacts::result_holds_own_reference(operation, result, &aliases),
            aliases.root(result) == result && root_facts.is_drop_owned_root_candidate(result),
            "{operation:?}"
        );
    }

    let mut owners = Replacements::new(&f);
    let entry = f.block_mut(f.entry_block);
    for index in 1..=replaced.len() {
        owners.record(&entry.ops[index]);
        let result = entry.ops[index].results[0];
        entry.ops[index] = op(OpCode::Copy, vec![text], vec![result]);
    }
    owners.finish(&mut f, None);
    let kinds: Vec<Option<molt_ir::OpKind>> = f.block(f.entry_block).ops[1..=replaced.len()]
        .iter()
        .map(original_kind)
        .collect();
    assert_eq!(
        kinds,
        [
            Some(molt_ir::OpKind::BindingAlias),
            Some(molt_ir::OpKind::BindingAlias),
            None,
            None,
            None
        ]
    );

    crate::tir::passes::drop_insertion::run(
        &Default::default(),
        &mut f,
        &mut crate::tir::analysis::AnalysisManager::new(),
    );
    let mut released: Vec<ValueId> = f
        .block(f.entry_block)
        .ops
        .iter()
        .filter(|operation| operation.opcode == OpCode::DecRef)
        .flat_map(|operation| operation.operands.iter().copied())
        .collect();
    released.sort_unstable_by_key(|value| value.0);
    assert_eq!(
        released,
        [text, owned, lookup],
        "the string and both kept owners, once each"
    );
    assert!(
        !f.block(f.entry_block)
            .ops
            .iter()
            .any(|operation| operation.opcode == OpCode::IncRef),
        "a transparent copy needs no retain"
    );
}

/// A literal cell supplies the same borrowed immortal word to an ordinary
/// use and a cleanup edge. A mixed join still owns its mortal input.
#[test]
fn immortal_literals_keep_the_mortal_release_at_a_mixed_join() {
    use crate::tir::blocks::TirBlock;
    use crate::tir::values::TirValue;

    let mut f = TirFunction::new(
        "literal_or_owned".into(),
        vec![TirType::Bool],
        TirType::Bool,
        molt_ir::FunctionReturnAbi::Value,
    );
    let branch = f.block(f.entry_block).args[0].id;
    let join = f.fresh_block();
    let [text, bytes, big, owned, joined, equals_literal] =
        std::array::from_fn(|_| f.fresh_value());
    for (id, ty) in [
        (text, TirType::Str),
        (bytes, TirType::Bytes),
        (big, TirType::BigInt),
        (owned, TirType::DynBox),
        (joined, TirType::DynBox),
        (equals_literal, TirType::Bool),
    ] {
        f.value_types.insert(id, ty);
    }
    use molt_ir::tir::ops::OpPayload;
    let allocator = op(OpCode::Call, vec![], vec![owned]);
    let mut check = op(OpCode::CheckException, vec![text], vec![]);
    check.set_exception_label(Some(17));
    f.label_id_map.insert(join.0, 17);
    f.has_exception_handling = true;

    let entry = f.block_mut(f.entry_block);
    entry.ops = vec![
        TirOp::const_str("text", text),
        op(OpCode::ConstBytes, vec![], vec![bytes])
            .with_payload(OpPayload::literal_bytes(b"bytes".as_slice())),
        op(OpCode::ConstBigInt, vec![], vec![big])
            .with_payload(OpPayload::literal_bytes(vec![0, 0x80, 0, 0, 0, 0, 0, 0, 0])),
        allocator,
        check,
        op(OpCode::WarnStderr, vec![bytes], vec![]),
        op(OpCode::WarnStderr, vec![big], vec![]),
    ];
    entry.terminator = Terminator::CondBranch {
        cond: branch,
        then_block: join,
        then_args: vec![owned],
        else_block: join,
        else_args: vec![text],
    };
    f.insert_block(TirBlock {
        id: join,
        args: vec![TirValue {
            id: joined,
            ty: TirType::DynBox,
        }],
        ops: vec![op(OpCode::Is, vec![joined, text], vec![equals_literal])],
        terminator: Terminator::Return {
            values: vec![equals_literal],
        },
    });

    crate::tir::passes::drop_insertion::run(
        &Default::default(),
        &mut f,
        &mut crate::tir::analysis::AnalysisManager::new(),
    );
    assert!(!f.blocks().flat_map(|block| &block.ops).any(|op| {
        matches!(op.opcode, OpCode::IncRef | OpCode::DecRef)
            && op.operands.iter().any(|id| [text, bytes, big].contains(id))
    }));
    assert_eq!(
        f.block(join)
            .ops
            .iter()
            .filter(|op| op.opcode == OpCode::DecRef && op.operands == [joined])
            .count(),
        1
    );
}

/// Frame binding views hold no reference, and neither does a block argument
/// that every binding arc passes a view: a loop header carrying store and load
/// views around a loop, and a handler argument that a raising observation binds
/// to a view. A join that also takes an owned temporary or a raw constant owns
/// what it holds. The frame home store consumes its operand, its view result
/// held nothing to keep, and a returned view needs a publication retain.
#[test]
fn binding_views_join_through_block_arguments() {
    use crate::tir::blocks::TirBlock;
    use crate::tir::values::TirValue;
    assert!(
        crate::tir::op_kinds_generated::copy_kind_is_binding_view_table(
            molt_ir::OpKind::FrameHomeStore
        ) && crate::tir::op_kinds_generated::copy_kind_is_binding_view_table(
            molt_ir::OpKind::FrameHomeLoad
        ),
        "needs the frame overlay's generated classifier_binding_view \
         (frame-slot-custody COORDINATION §3)"
    );
    let mut f = func();
    let (value, first, raw, fresh) = (
        f.fresh_value(),
        f.fresh_value(),
        f.fresh_value(),
        f.fresh_value(),
    );
    let (entry_cond, loop_cond, rebound) = (f.fresh_value(), f.fresh_value(), f.fresh_value());
    // Keep both CFG paths executable; this fixture condition is not a literal.
    let entry_cond_input = crate::fixture_support::append_parameter(&mut f, TirType::Bool);
    // Keep both CFG paths executable; this fixture condition is not a literal.
    let loop_cond_input = crate::fixture_support::append_parameter(&mut f, TirType::Bool);
    let (looped, mixed, with_raw, handled) = (
        f.fresh_value(),
        f.fresh_value(),
        f.fresh_value(),
        f.fresh_value(),
    );
    let (header, body, join, handler) = (
        f.fresh_block(),
        f.fresh_block(),
        f.fresh_block(),
        f.fresh_block(),
    );
    f.label_id_map.insert(handler.0, 61);
    let mut store = original_kind_copy(molt_ir::OpKind::FrameHomeStore, vec![value], vec![first]);
    store.payload = molt_ir::tir::ops::OpPayload::FrameHome(0);
    let mut load = original_kind_copy(molt_ir::OpKind::FrameHomeLoad, vec![], vec![rebound]);
    load.payload = molt_ir::tir::ops::OpPayload::FrameHome(0);
    let mut check = op(OpCode::CheckException, vec![first], vec![]);
    check.set_exception_label(Some(61));
    let constant = TirOp::const_int(3, raw);
    let entry = f.block_mut(f.entry_block);
    entry.ops = vec![
        op(OpCode::Call, vec![], vec![value]),
        store.clone(),
        constant,
        op(OpCode::Call, vec![], vec![fresh]),
        op(OpCode::Copy, vec![entry_cond_input], vec![entry_cond]),
        check,
    ];
    entry.terminator = Terminator::CondBranch {
        cond: entry_cond,
        then_block: header,
        then_args: vec![first],
        else_block: join,
        else_args: vec![fresh, raw],
    };
    let argument = |id| TirValue {
        id,
        ty: TirType::DynBox,
    };
    f.insert_block(TirBlock {
        id: header,
        args: vec![argument(looped)],
        ops: vec![op(OpCode::Copy, vec![loop_cond_input], vec![loop_cond])],
        terminator: Terminator::CondBranch {
            cond: loop_cond,
            then_block: body,
            then_args: vec![],
            else_block: join,
            else_args: vec![looped, looped],
        },
    });
    f.insert_block(TirBlock {
        id: body,
        args: vec![],
        ops: vec![load],
        terminator: Terminator::Branch {
            target: header,
            args: vec![rebound],
        },
    });
    f.insert_block(TirBlock {
        id: join,
        args: vec![argument(mixed), argument(with_raw)],
        ops: vec![],
        terminator: Terminator::Return { values: vec![] },
    });
    f.insert_block(TirBlock {
        id: handler,
        args: vec![argument(handled)],
        ops: vec![],
        terminator: Terminator::Return { values: vec![] },
    });

    let aliases = build_alias_union_find(&f);
    let root_facts = OwnershipRootFacts::compute(&f, &aliases);
    for view in [first, rebound, looped, handled] {
        assert!(
            root_facts.is_binding_view_root(view) && !root_facts.is_drop_owned_root_candidate(view),
            "{view:?} is a view"
        );
    }
    for owner in [value, fresh, mixed, with_raw] {
        assert!(
            !root_facts.is_binding_view_root(owner)
                && root_facts.is_drop_owned_root_candidate(owner),
            "{owner:?} owns what it holds"
        );
    }
    let eligibility = DropEligibility::new(&aliases, &root_facts, &HashSet::default());
    assert!(eligibility.return_requires_owned_publication(looped));
    assert!(!eligibility.return_requires_owned_publication(mixed));
    assert!(!OwnershipRootFacts::result_holds_own_reference(
        &store, first, &aliases
    ));
    assert_eq!(
        op_transferred_operands(&store).collect::<Vec<_>>(),
        [OperandTransfer::BindingStore]
    );
}

#[test]
fn explicit_release_projection_selects_operands_and_canonicalizes_roots_once() {
    let mut function = TirFunction::new(
        "release_projection".into(),
        vec![TirType::DynBox, TirType::DynBox],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let first = function.block(function.entry_block).args[0].id;
    let second = function.block(function.entry_block).args[1].id;
    let alias = function.fresh_value();
    function
        .block_mut(function.entry_block)
        .ops
        .push(original_kind_copy(
            molt_ir::OpKind::Copy,
            vec![first],
            vec![alias],
        ));
    for (opcode, operands, expected) in [
        (OpCode::DecRef, vec![alias, second], vec![alias, second]),
        (OpCode::DeleteVar, vec![first, second], vec![second]),
        (OpCode::CustodyEnd, vec![alias], vec![alias]),
        (OpCode::IncRef, vec![first], vec![]),
        (OpCode::Free, vec![first], vec![]),
        (OpCode::DeleteVar, vec![first], vec![]),
    ] {
        let release = op(opcode, operands, vec![]);
        assert_eq!(
            explicit_release_values(&release).collect::<Vec<_>>(),
            expected,
            "{opcode:?}"
        );
        function.block_mut(function.entry_block).ops.push(release);
    }
    let aliases = build_alias_union_find(&function);
    assert_eq!(aliases.root(alias), aliases.root(first));
    let facts = PythonLifetimeFacts::compute(&function, &aliases);
    assert_eq!(
        facts.explicit_release_roots(),
        &HashSet::from_iter([aliases.root(first), aliases.root(second),])
    );
    for &root in facts.explicit_release_roots() {
        assert!(facts.has_explicit_release_boundary(root));
    }
}

#[test]
fn physical_release_does_not_invent_or_erase_python_binding_provenance() {
    let mut function = TirFunction::new(
        "binding_provenance".into(),
        vec![TirType::DynBox],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    function.set_parameter_custody(&[molt_ir::ParameterCustody::Transferred]);
    let parameter = function.block(function.entry_block).args[0].id;
    let temporary = function.fresh_value();
    let deleted = function.fresh_value();
    let replaced = function.fresh_value();
    let named = function.fresh_value();
    for value in [temporary, deleted, replaced, named] {
        function.value_types.insert(value, TirType::DynBox);
        let mut producer = op(OpCode::Call, vec![], vec![value]);
        if value == named {
            producer.set_flag(molt_ir::tir::op_flags::TirOpFlag::BoundLocal, true);
        }
        function.block_mut(function.entry_block).ops.push(producer);
    }
    let entry = function.block_mut(function.entry_block);
    entry.ops.extend([
        op(OpCode::DecRef, vec![temporary], vec![]),
        op(OpCode::CustodyEnd, vec![deleted], vec![]),
        op(OpCode::DeleteVar, vec![temporary, replaced], vec![]),
        op(OpCode::DecRef, vec![named], vec![]),
        op(OpCode::DecRef, vec![parameter], vec![]),
    ]);
    let aliases = build_alias_union_find(&function);
    let ownership = OwnershipRootFacts::compute(&function, &aliases);
    let raw = HashSet::default();
    let eligibility = DropEligibility::new(&aliases, &ownership, &raw);
    let mut facts = PythonLifetimeFacts::compute(&function, &aliases);
    let custody = CustodyColumn::compute(&function, &facts, &eligibility);
    for bound in [parameter, deleted, replaced, named] {
        assert_eq!(custody.state(bound), Some(Custody::Bound), "{bound:?}");
    }
    // A DecRef with no source binding boundary is another writer's pop.
    assert_eq!(custody.state(temporary), Some(Custody::Stack));
    assert!(facts.has_explicit_release_boundary(temporary));
    // Physical normalization must not erase source deletion provenance; a
    // deleted release must also stop claiming a physical release obligation.
    function
        .block_mut(function.entry_block)
        .ops
        .retain(|op| op.opcode != OpCode::CustodyEnd);
    facts.refresh_explicit_release_roots(&function, &aliases);
    assert!(!facts.has_explicit_release_boundary(deleted));
    let custody = CustodyColumn::compute(&function, &facts, &eligibility);
    assert_eq!(custody.state(deleted), Some(Custody::Bound));
}

/// An init-dominated static cell read (HF-846) is a view of an object its
/// cell owns for the rest of the program. Nothing releases it, and each
/// escape takes a retained reference: a `Return` publishes one, an adopting
/// call receives one, and a frame home store keeps one. A borrowing call
/// and a runtime store that retains on its own need none.
#[test]
fn static_cell_views_are_retained_at_each_escape() {
    use crate::tir::passes::drop_insertion;

    fn load(module: molt_ir::tir::names::TirNameId, result: ValueId) -> TirOp {
        let mut load = op(OpCode::StaticCellLoad, vec![], vec![result]);
        load.set_global_slot(Some(molt_ir::ir::GlobalSlotRef {
            module,
            index: 0,
            cell: true,
            init_once: true,
        }));
        load
    }

    fn run(f: &mut TirFunction) -> (Vec<ValueId>, Vec<ValueId>) {
        drop_insertion::run(
            &Default::default(),
            f,
            &mut crate::tir::analysis::AnalysisManager::new(),
        );
        let ops: Vec<&TirOp> = f.blocks().flat_map(|block| &block.ops).collect();
        let of = |opcode: OpCode| -> Vec<ValueId> {
            ops.iter()
                .filter(|op| op.opcode == opcode)
                .flat_map(|op| op.operands.iter().copied())
                .collect()
        };
        (of(OpCode::IncRef), of(OpCode::DecRef))
    }

    // Returned.
    let mut f = TirFunction::new(
        "returned".into(),
        vec![],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let cell_module = f.intern_name("demo");
    let view = f.fresh_value();
    f.value_types.insert(view, TirType::DynBox);
    let entry = f.block_mut(f.entry_block);
    entry.ops.push(load(cell_module, view));
    entry.terminator = Terminator::Return { values: vec![view] };
    let aliases = build_alias_union_find(&f);
    let root_facts = OwnershipRootFacts::compute(&f, &aliases);
    assert!(root_facts.is_held_view_root(view));
    assert!(!root_facts.is_drop_owned_root_candidate(view));
    assert!(!OwnershipRootFacts::result_holds_own_reference(
        &load(cell_module, view),
        view,
        &aliases
    ));
    let eligibility = DropEligibility::new(&aliases, &root_facts, &HashSet::default());
    assert!(eligibility.return_requires_owned_publication(view));
    assert_eq!(run(&mut f), (vec![view], vec![]), "a return publishes a +1");

    // Passed to an adopting call, then to a borrowing one.
    let mut f = func();
    let cell_module = f.intern_name("demo");
    let view = f.fresh_value();
    f.value_types.insert(view, TirType::DynBox);
    let mut adopting = op(OpCode::Call, vec![view], vec![]);
    adopting.set_argument_custody(&[ParameterCustody::Transferred]);
    let borrowing = op(OpCode::Call, vec![view], vec![]);
    let entry = f.block_mut(f.entry_block);
    entry
        .ops
        .extend([load(cell_module, view), adopting, borrowing]);
    entry.terminator = Terminator::Return { values: vec![] };
    assert_eq!(
        run(&mut f),
        (vec![view], vec![]),
        "the adopting call takes a retained reference; the borrowing one none"
    );

    // Stored into a frame home, and into a module namespace by the runtime.
    let mut f = func();
    let cell_module = f.intern_name("demo");
    let (view, home, module, name) = (
        f.fresh_value(),
        f.fresh_value(),
        f.fresh_value(),
        f.fresh_value(),
    );
    for value in [view, home, module, name] {
        f.value_types.insert(value, TirType::DynBox);
    }
    let store = original_kind_copy(molt_ir::OpKind::FrameHomeStore, vec![view], vec![home]);
    let namespace_store = op(OpCode::ModuleSetAttr, vec![module, name, view], vec![]);
    let entry = f.block_mut(f.entry_block);
    entry.ops.extend([
        op(OpCode::ObjectNewBound, vec![], vec![module]),
        op(OpCode::ObjectNewBound, vec![], vec![name]),
        load(cell_module, view),
        store,
        namespace_store,
    ]);
    entry.terminator = Terminator::Return { values: vec![] };
    let (retained, released) = run(&mut f);
    assert_eq!(retained, [view], "the home keeps a retained reference");
    assert!(
        !released.contains(&view),
        "nothing releases the cell's object: {released:?}"
    );
}

/// `two(x, (x := new))`: the first operand reads `x` before the walrus
/// rewrites its home. `retain` keeps the `binding_alias` owner the frontend
/// takes; without it the call reads a view the write released.
fn walrus_call(retain: bool) -> TirFunction {
    let first = if retain { "kept" } else { "old" };
    let ir: crate::ir::FunctionIR = serde_json::from_value(serde_json::json!({
        "return_abi": "void", "name": "window", "execution_context": "local",
        "params": ["f", "a", "b"], "param_types": ["Any", "Any", "Any"], "ops": [
            {"kind":"frame_home_store","value":0,"args":["a"],"out":"old"},
            {"kind":"binding_alias","args":["old"],"out":"kept"},
            {"kind":"frame_home_store","value":0,"args":["b"],"out":"new"},
            {"kind":"call_indirect","args":["f", first, "new"],"out":"r"},
            {"kind":"ret_void"}
        ]
    }))
    .unwrap();
    crate::tir::lower_from_simple::lower_to_tir(&Default::default(), &ir)
}

#[test]
fn view_read_after_its_slot_is_rewritten_is_refused() {
    let func = walrus_call(false);
    let aliases = build_alias_union_find(&func);
    let read = expired_binding_view_read(&func, &aliases).expect("the stale view read");
    assert_eq!(read.slots, [0]);

    let func = walrus_call(true);
    let aliases = build_alias_union_find(&func);
    assert_eq!(expired_binding_view_read(&func, &aliases), None);
}

/// A take of the cell home, then a store of `restored` back into it, then a
/// read of the cell view taken before the take (PEP 709 comprehension shape).
fn take_restore(restored: &str) -> TirFunction {
    let ir: crate::ir::FunctionIR = serde_json::from_value(serde_json::json!({
        "return_abi": "void", "name": "forest", "execution_context": "local",
        "params": ["f", "outer", "inner"], "param_types": ["Any", "Any", "Any"], "ops": [
            {"kind":"frame_home_cell","value":0,"args":["outer"],"out":"view"},
            {"kind":"frame_home_take","value":0,"out":"saved"},
            {"kind":"frame_home_cell","value":0,"args":["inner"],"out":"comprehension"},
            {"kind":"frame_home_cell","value":0,"args":[restored],"out":"back"},
            {"kind":"call_indirect","args":["f", "view"],"out":"r"},
            {"kind":"ret_void"}
        ]
    }))
    .unwrap();
    crate::tir::lower_from_simple::lower_to_tir(&Default::default(), &ir)
}

#[test]
fn restoring_the_taken_value_revives_only_the_views_of_that_take() {
    let func = take_restore("saved");
    let aliases = build_alias_union_find(&func);
    assert_eq!(expired_binding_view_read(&func, &aliases), None);

    let func = take_restore("inner");
    let aliases = build_alias_union_find(&func);
    let read = expired_binding_view_read(&func, &aliases).expect("a different cell");
    assert_eq!(read.slots, [0]);
}

/// A body with an `Inherited` context has no frame exit, so its view of its
/// caller's home is fresh at the return. The return lacks a reference, for the
/// view and for a block argument that carries only views; a capture has one.
#[test]
fn inherited_frame_view_return_lacks_a_reference() {
    #[derive(Clone, Copy, PartialEq)]
    enum Returned {
        View,
        Joined,
        Capture,
    }
    for returned in [Returned::View, Returned::Joined, Returned::Capture] {
        let mut f = TirFunction::new(
            "chunk".into(),
            vec![],
            TirType::DynBox,
            molt_ir::FunctionReturnAbi::Value,
        );
        f.execution_context = molt_ir::ExecutionContextPolicy::Inherited;
        let (view, result) = (f.fresh_value(), f.fresh_value());
        let mut load = original_kind_copy(molt_ir::OpKind::FrameHomeLoad, vec![], vec![view]);
        load.payload = molt_ir::tir::ops::OpPayload::FrameHome(0);
        let entry = f.entry_block;
        f.block_mut(entry).ops.push(load);
        let returning = match returned {
            Returned::View => {
                f.block_mut(entry).terminator = Terminator::Return { values: vec![view] };
                entry
            }
            Returned::Capture => {
                let block = f.block_mut(entry);
                block.ops.push(original_kind_copy(
                    molt_ir::OpKind::BindingAlias,
                    vec![view],
                    vec![result],
                ));
                block.terminator = Terminator::Return {
                    values: vec![result],
                };
                entry
            }
            Returned::Joined => {
                let after = f.fresh_block();
                f.block_mut(entry).terminator = Terminator::Branch {
                    target: after,
                    args: vec![view],
                };
                f.insert_block(TirBlock {
                    id: after,
                    args: vec![TirValue {
                        id: result,
                        ty: TirType::DynBox,
                    }],
                    ops: vec![],
                    terminator: Terminator::Return {
                        values: vec![result],
                    },
                });
                after
            }
        };
        let aliases = build_alias_union_find(&f);
        let facts = OwnershipRootFacts::compute(&f, &aliases);
        let raw = Default::default();
        let eligibility = DropEligibility::new(&aliases, &facts, &raw);
        assert_eq!(expired_binding_view_read(&f, &aliases), None);
        let refusal = ViewRefusal::returned(&f, &aliases, &eligibility, returning);
        let expected = (returned != Returned::Capture).then_some((
            ViewRefusalCause::Returned,
            returning,
            None,
            vec![0],
        ));
        assert_eq!(
            refusal.map(|refusal| (refusal.cause, refusal.block, refusal.op, refusal.slots)),
            expected
        );
    }
}
