from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
from typing import Any, Mapping

from molt.cli.backend_ir_transport import BackendIrProgram
from molt.cli.syntax_facts import SyntaxFactsTable, default_syntax_facts_table
from molt.cli.json_cache import _read_cached_json_object, _write_cached_json_object
from molt.cli.cache_keys import FunctionDigests, _cache_payload_digest
from molt.cli.runtime_paths import _build_state_root
from molt.compiler_analysis.backend_ir import (
    BACKEND_IR_BINARY_IMAGE_ANALYSIS_CACHE_KEY_SCHEMA,
    backend_ir_binary_image_analysis_authority_hash,
    backend_ir_binary_image_analysis_payload,
)
from molt.compiler_analysis.hashing import stable_payload_hash

_BACKEND_IR_ANALYSIS_CACHE_SCHEMA_VERSION = 1


@dataclass(frozen=True)
class _BackendIrAnalysisCacheResult:
    payload: dict[str, Any]
    cache_hit: bool
    cache_key: str
    cache_path: Path
    observed_bodies: int
    reused_bodies: int


def _backend_ir_analysis_cache_path(project_root: Path, cache_key: str) -> Path:
    return (
        _build_state_root(project_root)
        / "backend_ir_binary_image_analysis"
        / cache_key[:2]
        / f"{cache_key}.json"
    )


def _cached_backend_ir_binary_image_analysis_payload(
    *,
    project_root: Path,
    ir: Mapping[str, Any],
    function_digests: FunctionDigests,
    table: SyntaxFactsTable | None = None,
) -> _BackendIrAnalysisCacheResult:
    # Analysis observes function order. Share body hashes with artifact setup,
    # but retain the original order rather than its sorted cache projection.
    cache_key = stable_payload_hash(
        {
            "schema": BACKEND_IR_BINARY_IMAGE_ANALYSIS_CACHE_KEY_SCHEMA,
            "authority": backend_ir_binary_image_analysis_authority_hash(),
            "ir_digest": _cache_payload_digest(ir, function_digests),
        }
    )
    cache_path = _backend_ir_analysis_cache_path(project_root, cache_key)
    cached = _read_cached_json_object(cache_path)
    if (
        cached is not None
        and cached.get("schema_version") == _BACKEND_IR_ANALYSIS_CACHE_SCHEMA_VERSION
        and cached.get("cache_key") == cache_key
        and isinstance(cached.get("payload"), dict)
    ):
        return _BackendIrAnalysisCacheResult(
            payload=dict(cached["payload"]),
            cache_hit=True,
            cache_key=cache_key,
            cache_path=cache_path,
            observed_bodies=0,
            reused_bodies=0,
        )
    if table is None:
        table = default_syntax_facts_table()
    observation = table.observe_image(
        project_root, BackendIrProgram(ir, function_digests)
    )
    payload = backend_ir_binary_image_analysis_payload(
        observation, profile="profile" in ir, runtime_feedback="runtime_feedback" in ir
    )
    try:
        _write_cached_json_object(
            cache_path,
            {
                "schema_version": _BACKEND_IR_ANALYSIS_CACHE_SCHEMA_VERSION,
                "cache_key": cache_key,
                "payload": payload,
            },
        )
    except OSError:
        pass
    return _BackendIrAnalysisCacheResult(
        payload=payload,
        cache_hit=False,
        observed_bodies=observation.observed_bodies,
        reused_bodies=observation.reused_bodies,
        cache_key=cache_key,
        cache_path=cache_path,
    )
