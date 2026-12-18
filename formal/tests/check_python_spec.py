#!/usr/bin/env python3
"""Differential check for the executable, exact-int Python specification."""

import argparse
import json
import subprocess
import sys
import tempfile
from pathlib import Path

from conformance_evidence import (
    compare_rows, read_reply, read_sccp_reply, record_reference_pass, require_equal,
)


def oracle(a: int, b: int) -> dict:
    try:
        q, r = divmod(a, b)
        return {"return": [q, r]}
    except ZeroDivisionError:
        return {"raise": "ZeroDivisionError"}


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("checker", type=Path)
    parser.add_argument("--build", action="store_true")
    parser.add_argument("--sccp", type=Path, help="optional native SCCP example executable")
    args = parser.parse_args()
    if sys.implementation.name != "cpython":
        raise SystemExit("the differential oracle requires CPython")
    if args.build:
        subprocess.run(["lake", "build", "python_spec"], check=True, timeout=240)
    checker = args.checker.resolve(strict=True)
    if args.build:
        for filename in ("check_python_expr_spec.py", "check_python_finally_spec.py",
                         "check_python_character_protocol.py",
                         "check_python_combinatorial_selection.py",
                         "check_python_factorial.py",
                         "check_python_integer_sqrt.py",
                         "check_python_bytes_hex_protocol.py",
                         "check_python_bytes_fromhex.py",
                         "check_python_binary_affix.py",
                         "check_python_binary_affix_buffer.py",
                         "check_python_binary_padding.py",
                         "check_python_repeated_raise.py",
                         "check_python_list_spec.py", "check_python_cell_spec.py",
                          "check_python_code_mask.py",
                         "check_python_list_sort_custody.py",
                         "check_python_list_slice_heap.py",
                         "check_python_list_clear_publication.py",
                         "check_python_list_extend_protocol.py",
                         "check_python_list_reinitialize.py",
                         "check_python_call_spec.py", "check_python_keyword_spec.py",
                         "check_python_positional_spec.py", "check_python_mixed_spec.py",
                         "check_python_exit_spec.py", "check_python_comprehension_spec.py",
                         "check_python_genexpr_spec.py", "check_python_comprehension_chain.py",
                         "check_python_truth_reduction.py",
                         "check_python_generator_control.py", "check_python_delegation.py",
                         "check_python_async_generator.py", "check_python_async_cancellation.py",
                         "check_python_async_finalization.py", "check_python_exception_group.py",
                         "check_python_exception_group_notes.py",
                         "check_python_exception_reintegration.py",
                         "check_python_except_star_naked.py",
                         "check_python_except_star_dispatch.py",
                         "check_python_except_star_selectors.py",
                         "check_python_context_protocol.py",
                         "check_python_exitstack_registration.py",
                         "check_python_context_nesting.py",
                         "check_python_async_context.py",
                         "check_python_async_context_cancel.py",
                         "check_python_cancelled_observers.py",
                         "check_python_async_context_task_cancel.py",
                         "check_python_context_token.py",
                         "check_python_context_token_manager.py",
                         "check_python_context_run.py",
                         "check_python_descriptor_read.py",
                         "check_python_attribute_retirement.py",
                         "check_python_metaclass_snapshot.py",
                         "check_python_augmented_slice.py",
                         "check_python_slice_constant_scope.py",
                         "check_python_augmented_target.py",
                         "check_python_nested_assignment.py",
                         "check_python_fixed_assignment.py",
                         "check_python_nested_delete.py",
                         "check_python_handler_target.py",
                         "check_python_handler_suspension.py",
                         "check_python_handler_selection.py",
                         "check_python_assertion.py",
                         "check_python_keyed_extremum.py",
                         "check_python_parallel_zip.py",
                         "check_python_zip_step.py",
                         "check_python_truth_fold.py",
                         "check_python_bytearray_extend.py",
                         "check_python_import_loader_transaction.py",
                         "check_python_parallel_zip_state.py",
                         "check_python_parallel_map.py",
                         "check_python_parallel_map_resume.py",
                         "check_python_parallel_map_reentrant.py",
                         "check_python_filter_protocol.py",
                         "check_python_parallel_map_state.py",
                         "check_python_callable_iterator.py",
                         "check_python_async_iterator_boundaries.py",
                         "check_python_next_protocol.py",
                         "check_python_sequence_repeat.py",
                         "check_python_bytearray_repeat.py",
                         "check_python_int_conversion.py",
                         "check_python_math_frexp_binary64.py",
                         "check_python_math_sign_class_binary64.py",
                         "check_python_cmath_isclose_admission.py",
                         "check_python_annotation_cache_publication.py",
                         "check_python_math_ulp_binary64.py",
                         "check_python_math_nextafter_steps_binary64.py",
                         "check_python_math_fmod_binary64.py",
                         "check_python_math_modf_binary64.py",
                         "check_python_math_gcd_lcm.py",
                         "check_python_math_gcd_lcm_index.py",
                         "check_python_math_remainder.py",
                         "check_python_math_prod.py",
                         "check_python_math_sumprod.py",
                         "check_python_fmean_weighted_custody.py",
                         "check_python_fmean_unweighted_custody.py",
                         "check_python_math_dist.py",
                         "check_python_tuple_failure_custody.py",
                         "check_python_math_fsum.py",
                         "check_python_set_pop.py",
                         "check_python_binary_expandtabs.py",
                         "check_python_int_bit_measures.py",
                         "check_python_int_byte_conversion.py",
                         "check_python_float_int_compare_binary64.py",
                         "check_python_modular_power.py",
                         "check_python_power_dispatch.py",
                         "check_python_enumerate_protocol.py",
                         "check_python_reverse_sequence.py",
                         "check_python_forward_sequence.py",
                         "check_python_formatted_field.py",
                         "check_python_format_dispatch.py",
                         "check_python_sum_lifecycle.py",
                         "check_python_sum_compensated.py",
                         "check_python_round_dispatch.py",
                         "check_python_integral_dispatch.py",
                         "check_python_hash_dispatch.py",
                         "check_python_tuple_hash_custody.py",
                         "check_python_tuple_index_custody.py",
                         "check_python_itertools_islice_custody.py",
                         "check_python_itertools_islice_constructor.py",
                         "check_python_itertools_predicate_iterator.py",
                         "check_python_itertools_source_proxy.py",
                         "check_python_itertools_compress_custody.py",
                         "check_python_itertools_cycle_source_release.py",
                         "check_python_itertools_groupby_custody.py",
                         "check_python_itertools_batched_custody.py",
                         "check_python_itertools_pairwise_custody.py",
                         "check_python_itertools_pairwise_lifetime.py",
                         "check_python_itertools_pairwise_gc.py",
                         "check_python_itertools_batched_construction.py",
                         "check_python_itertools_accumulate_custody.py",
                         "check_python_itertools_tee_frontier.py",
                         "check_python_itertools_tee_retirement.py",
                         "check_python_str_join_custody.py",
                         "check_python_list_search_custody.py",
                         "check_python_dict_fromkeys.py",
                         "check_python_dict_update.py",
                         "check_python_dict_union.py",
                         "check_python_dict_union_mixed_slots.py",
                         "check_python_heapq_merge_demand.py",
                         "check_python_heapq_merge_callback_admission.py",
                         "check_python_heapq_merge_tail_delegation.py",
                         "check_python_heapq_selection_custody.py",
                         "check_python_heapq_pushpop_custody.py",
                         "check_python_set_disjointness.py",
                         "check_python_set_result_custody.py",
                         "check_python_str_translate.py",
                         "check_python_linked_observations.py",
                         "check_python_exception_state.py",
                         "check_python_str_partition.py",
                         "check_python_surrogatepass_words.py",
                         "check_python_set_update_publication.py",
                         "check_python_range_protocol.py",
                         "check_python_range_slice.py",
                         "check_python_slice_indices.py",
                         "check_python_range_index.py",
                         "check_python_range_hash_geometry.py",
                         "check_field_receipt.py",
                         "check_python_deepcopy_entry.py",
                         "check_python_deepcopy_completion.py",
                         "check_python_bisect_protocol.py",
                         "check_python_mapping_match.py",
                         "check_python_collection_marker.py",
                         "check_python_mapping_rest.py",
                         "check_python_sequence_match.py",
                         "check_python_starred_unpack.py",
                         "check_python_class_pattern.py",
                         "check_python_class_admission.py",
                         "check_python_class_keywords.py",
                         "check_python_class_subscription.py",
                         "check_python_super_frame.py",
                         "check_python_reflected_dispatch.py",
                         "check_python_reflected_class_priority.py",
                         "check_python_reflected_after_forward.py",
                         "check_python_inplace_dispatch.py",
                         "check_python_match_capture.py",
                         "check_python_tuple_slice.py",
                         "check_python_list_slice_rhs.py",
                         "check_python_sequence_fast_failures.py",
                         "check_python_weakref_observation.py",
                         "check_python_weakref_proxy.py",
                         "check_python_bytes_percent.py",
                         "check_python_import_from_metadata.py",
                         "check_python_import_from_resolution.py",
                         "check_python_import_from_bindings.py",
                         "check_python_import_statement_hook.py",
                         "check_python_import_registry_writes.py",
                         "check_python_import_body_rollback.py",
                         "check_python_import_registry_selection.py",
                         "check_python_import_registry_get.py",
                         "check_python_import_admission.py",
                         "check_python_dotted_parent_reload.py",
                         "check_python_busy_child.py",
                         "check_python_with_special_lookup.py",
                         "check_frame_home_receipt.py",
                         "check_python_dict_key_identity.py",
                         "check_python_dict_popitem_custody.py",
                         "check_python_dict_setdefault_callbacks.py",
                         "check_python_dict_missing.py",
                         "check_python_dict_reentrant.py",
                         "check_python_dict_iterator.py",
                         "check_python_dict_view_refresh.py",
                         "check_python_dict_items_membership.py",
                         "check_python_set_iterator.py",
                         "check_python_buffer_custody.py",
                         "check_python_buffer_hooks.py",
                         "check_python_buffer_release_origin.py",
                         "check_python_buffer_acquire.py",
                         "check_python_bytes_membership.py",
                         "check_python_bytes_construction.py",
                         "check_python_bytes_join.py",
                         "check_python_fspath.py",
                         "check_python_open_path_custody.py",
                         "check_python_fd_custody.py",
                         "check_python_directory_error_fields.py",
                         "check_python_exception_notes.py",
                         "check_python_buffer_strided_write.py",
                         "check_python_optional_attribute.py",
                         "check_python_attribute_fallback_capture.py",
                         "check_python_captured_defaults.py"):
            test = Path(__file__).with_name(filename)
            subprocess.run([sys.executable, "-B", test, checker], check=True, timeout=60)
        for filename in ("test_python_spec_inventory.py", "test_conformance_evidence.py",
                         "test_python_spec_triage.py"):
            test = Path(__file__).with_name(filename)
            subprocess.run([sys.executable, "-B", test], check=True, timeout=60)

    signed = range(-64, 65)
    large = [
        -(1 << 521), -(1 << 63), -(1 << 63) - 1, -(1 << 31),
        -(1 << 46) - 1, -(1 << 46), (1 << 46) - 1, 1 << 46,
        -3, -1, 0, 1, 3, 1 << 31, (1 << 63) - 1, 1 << 63, (1 << 521) + 1,
    ]
    inputs = list(dict.fromkeys(
        [(a, b) for a in signed for b in signed]
        + [(a, b) for a in large for b in large]
    ))
    expected = [oracle(*pair) for pair in inputs]
    request = {"version": 1, "operation": "int.divmod", "inputs": inputs}
    with tempfile.TemporaryDirectory(prefix="molt-python-spec-") as tmp:
        path = Path(tmp) / "request.json"

        def run(body: dict) -> subprocess.CompletedProcess:
            path.write_text(json.dumps(body), encoding="utf-8")
            return subprocess.run(
                [checker, path], capture_output=True, text=True, timeout=20, check=False,
            )

        outputs = read_reply(checker, "int.divmod", run(request), len(inputs))
        compare_rows(checker, "int.divmod", inputs, expected, outputs)
        for wrong in (dict(request, version=2), dict(request, operation="not-covered")):
            invalid = {k: v for k, v in wrong.items() if k != "inputs"}
            require_equal(checker, "int.divmod", invalid, 2,
                          run(wrong).returncode, kind="protocol_error")
    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, "int.divmod", inputs, expected, outputs, [
        script, script.with_name("conformance_evidence.py"),
        spec / "Main.lean", spec / "IntDivMod.lean",
    ])
    print(f"{len(inputs)} exact-int cases matched CPython {sys.version.split()[0]}; 2 invalid requests rejected")

    if args.sccp:
        def i64(number: int) -> bool:
            return -(1 << 63) <= number < (1 << 63)

        pairs_and_values = [
            (pair, value)
            for pair, value in zip(inputs, outputs, strict=True)
            if all(map(i64, pair))
        ]
        sccp = args.sccp.resolve(strict=True)
        reply = read_sccp_reply(sccp, [pair for pair, _ in pairs_and_values])
        n_folded = n_deferred = 0
        for index, ((pair, value), got) in enumerate(zip(pairs_and_values, reply, strict=True)):
            # A missing fold is required when the operation raises or when
            # its correct result cannot be represented by ConstInt.
            wanted = [None, None]
            if "return" in value:
                wanted = [v if i64(v) else None for v in value["return"]]
            require_equal(
                sccp, "int.divmod", pair, wanted, got,
                boundary="rust_sccp", index=index,
            )
            n_folded += sum(v is not None for v in got)
            n_deferred += got.count(None)
        print(f"{len(pairs_and_values)} pairs checked through SCCP: {n_folded} folds, {n_deferred} deferred operations")



if __name__ == "__main__":
    main()
