from __future__ import annotations

from molt.typed_cache import typed_cache

from typing import Any

import msgspec

from molt.backend_protocol_generated import ImageObservation

from molt.compiler_analysis.hashing import stable_payload_hash
from molt.compiler_analysis.schema import (
    ALLOCATION_OWNERSHIP_CARRIER,
    SCHEMA_VERSION,
    SOURCE_SITE_CARRIER,
    TIR_BOUNDARY_CARRIER,
)
from molt.frontend.lowering import op_kinds_generated as op_kind_facts

BACKEND_IR_BINARY_IMAGE_ANALYSIS_CACHE_KEY_SCHEMA = (
    "backend-ir-binary-image-analysis-cache-key-v4"
)


def backend_ir_binary_image_analysis_payload(
    observation: ImageObservation, *, profile: bool, runtime_feedback: bool
) -> dict[str, Any]:
    """Attach the public report's carriers and ratios to the compiler counts."""
    operations = observation.backend_ir
    sites = observation.source_sites
    ownership = observation.allocation_ownership
    # The public report uses JSON arrays, including on the first observation.
    # msgspec.to_builtins preserves tuples in the frozen transport types.
    report = msgspec.json.decode(msgspec.json.encode(observation))
    return {
        "schema_version": SCHEMA_VERSION,
        "backend_ir": {
            **report["backend_ir"],
            "profile_attached": profile,
            "runtime_feedback_attached": runtime_feedback,
        },
        "source_sites": {
            **report["source_sites"],
            "carrier": SOURCE_SITE_CARRIER,
            "coverage_ratio": round(sites.attributed_op_count / operations.op_count, 6)
            if operations.op_count
            else 1.0,
        },
        "allocation_ownership": {
            **report["allocation_ownership"],
            "carrier": ALLOCATION_OWNERSHIP_CARRIER,
            "source_coverage_ratio": round(
                ownership.source_attributed_event_count / ownership.event_count, 6
            )
            if ownership.event_count
            else 1.0,
            "events_by_category": {
                item.category: item.events for item in ownership.events_by_category
            },
        },
        "tir_boundary": {
            "carrier": TIR_BOUNDARY_CARRIER,
            "semantic_role": "frontend-to-TIR/backend input",
        },
    }


def _sorted_strings(values: frozenset[str]) -> tuple[str, ...]:
    return tuple(sorted(values))


@typed_cache(maxsize=1)
def backend_ir_binary_image_analysis_authority_hash() -> str:
    return stable_payload_hash(
        {
            "schema": BACKEND_IR_BINARY_IMAGE_ANALYSIS_CACHE_KEY_SCHEMA,
            "analysis_schema_version": SCHEMA_VERSION,
            "source_site_carrier": SOURCE_SITE_CARRIER,
            "allocation_ownership_carrier": ALLOCATION_OWNERSHIP_CARRIER,
            "tir_boundary_carrier": TIR_BOUNDARY_CARRIER,
            "canonical_kind": dict(sorted(op_kind_facts.CANONICAL_KIND.items())),
            "heap_alloc_root_kinds": _sorted_strings(
                op_kind_facts.BINARY_IMAGE_HEAP_ALLOC_ROOT_KINDS
            ),
            "owned_value_root_kinds": _sorted_strings(
                op_kind_facts.BINARY_IMAGE_OWNED_VALUE_ROOT_KINDS
            ),
            "stack_alloc_root_kinds": _sorted_strings(
                op_kind_facts.BINARY_IMAGE_STACK_ALLOC_ROOT_KINDS
            ),
            "ref_retain_kinds": _sorted_strings(
                op_kind_facts.BINARY_IMAGE_REF_RETAIN_KINDS
            ),
            "ref_release_kinds": _sorted_strings(
                op_kind_facts.BINARY_IMAGE_REF_RELEASE_KINDS
            ),
            "local_only_operand_kinds": _sorted_strings(
                op_kind_facts.BINARY_IMAGE_LOCAL_ONLY_OPERAND_KINDS
            ),
        }
    )
