from __future__ import annotations


import copy
import hashlib
import json
import shutil
from pathlib import Path

import pytest

from molt.cli import build_inputs as cli_build_inputs
from molt.cli import backend_ir_analysis_cache as cli_backend_ir_analysis_cache
from molt.cli import binary_image_analysis as cli_binary_image_analysis
from molt.cli import module_resolution as cli_module_resolution
from molt.cli.cache_keys import FunctionDigests
from molt.cli import function_records
from molt.cli.syntax_facts import SyntaxFactsError

pytestmark = pytest.mark.usefixtures("host_syntax_facts")


def test_image_capture_events_use_shared_positive_local_operand_facts(
    tmp_path: Path,
) -> None:
    def observe(ops: list[dict[str, object]]) -> dict[str, int]:
        function = {
            "name": "events",
            "return_abi": "void",
            "params": [],
            "execution_context": "inherited",
            "ops": ops,
        }
        return cli_backend_ir_analysis_cache._cached_backend_ir_binary_image_analysis_payload(
            project_root=tmp_path,
            ir={"functions": [function]},
            function_digests=FunctionDigests(),
        ).payload["allocation_ownership"]["events_by_category"]

    for kind in ["add", "index", "get_attr_name"]:
        assert "heap_exposure" in observe([{"kind": kind, "args": ["obj"]}])
    for kind in ["inc_ref", "release", "copy", "is"]:
        assert "heap_exposure" not in observe([{"kind": kind, "args": ["obj"]}])
    assert "heap_exposure" not in observe(
        [{"kind": "call", "s_value": "callee", "args": []}]
    )
    for name in (None, "len", "molt_len"):
        op: dict[str, object] = {
            "kind": "builtin_func",
            "s_value": "molt_len",
            "out": "result",
        }
        if name is not None:
            op.update(builtin_name=name, args=["name"])
        categories = observe([op])
        assert "owned_value_root" in categories
        assert "heap_alloc_root" not in categories
    # The transport refuses an unregistered kind before any local-only proof.
    with pytest.raises(SyntaxFactsError, match="future_callback"):
        observe([{"kind": "future_callback", "args": ["obj"]}])


def _resolve_entry(
    project_root: Path,
    *,
    file_path: str | None = None,
    module: str | None = None,
    build_config: dict[str, object] | None = None,
):
    return cli_build_inputs._resolve_build_entry(
        file_path=file_path,
        module=module,
        project_root=project_root,
        cwd_root=project_root,
        stdlib_root=cli_module_resolution._stdlib_root_path(),
        respect_pythonpath=False,
        json_output=False,
        build_config=build_config,
        source_cwd=project_root,
    )


def test_project_config_entry_file_defines_binary_image_scope(tmp_path: Path) -> None:
    entry = tmp_path / "app.py"
    entry.write_text("value = 1\n", encoding="utf-8")

    resolved, error = _resolve_entry(
        tmp_path,
        build_config={"entry-file": "app.py"},
    )

    assert error is None
    assert resolved is not None
    assert resolved.entry_module == "app"
    assert resolved.image_scope is not None
    assert resolved.image_scope.kind == "project_entry_script"
    assert resolved.image_scope.selector_source == "config:entry-file"
    assert resolved.image_scope.diagnostic_payload()["root_modules"] == ["app"]


def test_project_config_entry_module_package_defines_binary_image_scope(
    tmp_path: Path,
) -> None:
    package = tmp_path / "pkg"
    package.mkdir()
    (package / "__init__.py").write_text("value = 1\n", encoding="utf-8")
    (package / "__main__.py").write_text("from . import value\n", encoding="utf-8")

    resolved, error = _resolve_entry(
        tmp_path,
        build_config={"entry-module": "pkg"},
    )

    assert error is None
    assert resolved is not None
    assert resolved.entry_module == "pkg.__main__"
    assert resolved.image_scope is not None
    assert resolved.image_scope.kind == "project_entry_package"
    assert resolved.image_scope.selector_source == "config:entry-module"


def test_cli_entry_overrides_project_config_entry(tmp_path: Path) -> None:
    config_entry = tmp_path / "configured.py"
    cli_entry = tmp_path / "chosen.py"
    config_entry.write_text("value = 'config'\n", encoding="utf-8")
    cli_entry.write_text("value = 'cli'\n", encoding="utf-8")

    resolved, error = _resolve_entry(
        tmp_path,
        file_path=str(cli_entry),
        build_config={"entry-file": "configured.py"},
    )

    assert error is None
    assert resolved is not None
    assert resolved.entry_module == "chosen"
    assert resolved.image_scope is not None
    assert resolved.image_scope.kind == "entry_script"
    assert resolved.image_scope.selector_source == "cli:file"


def test_project_config_rejects_ambiguous_entry_selectors(tmp_path: Path) -> None:
    (tmp_path / "app.py").write_text("value = 1\n", encoding="utf-8")
    selector, selector_error = cli_build_inputs._resolve_build_entry_selector(
        file_path=None,
        module=None,
        project_root=tmp_path,
        build_config={"entry-file": "app.py", "entry-module": "pkg"},
    )

    resolved, error = _resolve_entry(
        tmp_path,
        build_config={"entry-file": "app.py", "entry-module": "pkg"},
    )

    assert selector is None
    assert selector_error is not None
    assert "multiple entry selectors" in selector_error
    assert resolved is None
    assert error is not None


def test_backend_ir_and_artifact_analysis_attach_to_same_contract(
    tmp_path: Path,
) -> None:
    ir_payload = (
        cli_backend_ir_analysis_cache._cached_backend_ir_binary_image_analysis_payload(
            project_root=tmp_path,
            function_digests=FunctionDigests(),
            ir={
                "functions": [
                    {
                        "name": "app__run",
                        "return_abi": "void",
                        "params": [],
                        "execution_context": "inherited",
                        "source_file": "app.py",
                        "ops": [
                            {
                                "kind": "const",
                                "value": 42,
                                "source_line": 3,
                                "col_offset": 11,
                                "end_col_offset": 12,
                            },
                            {
                                "kind": "call",
                                "s_value": "helper__value",
                                "args": ["input"],
                                "source_line": 4,
                            },
                            {
                                "kind": "object_new_bound",
                                "class_definition": "app.Class",
                                "source_line": 5,
                                "defines_del": True,
                            },
                            {"kind": "borrow", "source_line": 6},
                            {"kind": "release", "source_line": 7},
                            {"kind": "stack_alloc", "source_line": 8},
                        ],
                    }
                ]
            },
        ).payload
    )
    binary = tmp_path / "app_molt"
    obj = tmp_path / "app.o"
    runtime = tmp_path / "libmolt_runtime.a"
    binary.write_bytes(b"binary")
    obj.write_bytes(b"object")
    runtime.write_bytes(b"runtime")
    artifact_payload = (
        cli_binary_image_analysis._native_artifact_binary_image_analysis_payload(
            output_binary=binary,
            output_obj=obj,
            runtime_lib=runtime,
            stdlib_obj_path=None,
            link_skipped=False,
            link_fingerprint={"hash": "abc"},
            link_fingerprint_path=tmp_path / "link.json",
            external_native_artifact_count=0,
        )
    )
    diagnostics: dict[str, object] = {}
    cli_binary_image_analysis._merge_binary_image_analysis_stage(
        diagnostics, "backend_ir", ir_payload
    )
    cli_binary_image_analysis._merge_binary_image_analysis_stage(
        diagnostics, "artifacts", artifact_payload
    )

    analysis_payload = diagnostics["binary_image_analysis"]
    assert analysis_payload["backend_ir"]["backend_ir"]["function_count"] == 1
    assert analysis_payload["backend_ir"]["backend_ir"]["op_count"] == 6
    assert analysis_payload["backend_ir"]["source_sites"]["attributed_op_count"] == 6
    assert analysis_payload["backend_ir"]["source_sites"]["coverage_ratio"] == 1.0
    assert analysis_payload["backend_ir"]["source_sites"]["source_site_digest"]
    assert (
        analysis_payload["backend_ir"]["source_sites"]["top_source_lines_by_ops"][0][
            "source_file"
        ]
        == "app.py"
    )

    allocation = analysis_payload["backend_ir"]["allocation_ownership"]
    assert allocation["source_coverage_ratio"] == 1.0
    assert allocation["events_by_category"]["heap_alloc_root"] == 1
    assert allocation["events_by_category"]["stack_alloc_root"] == 1
    assert "frame_candidate" not in allocation["events_by_category"]
    assert allocation["events_by_category"]["ref_retain"] == 1
    assert allocation["events_by_category"]["ref_release"] == 1
    assert allocation["events_by_category"]["heap_exposure"] == 1
    assert "arena_eligible" not in allocation["events_by_category"]
    assert allocation["events_by_category"]["finalizer_sensitive"] == 1
    assert allocation["allocation_ownership_digest"]
    assert allocation["top_source_lines_by_events"][0]["source_file"] == "app.py"
    assert analysis_payload["backend_ir"]["tir_boundary"]["carrier"] == (
        "backend_ir_json"
    )
    assert analysis_payload["artifacts"]["output_binary"]["size_bytes"] == 6
    assert analysis_payload["artifacts"]["link"]["fingerprint_hash"] == "abc"


def test_backend_ir_analysis_cache_reuses_identical_ir_payload(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    ir = {
        "functions": [
            {
                "name": "app__run",
                "return_abi": "void",
                "params": [],
                "execution_context": "inherited",
                "source_file": "app.py",
                "ops": [
                    {"kind": "const", "value": 42, "source_line": 3},
                    {"kind": "call", "source_line": 4, "s_value": "callee"},
                    {
                        "kind": "object_new_bound",
                        "class_definition": "app.Class",
                        "source_line": 5,
                    },
                ],
            }
        ]
    }
    build_state = tmp_path / "build-state"
    shutil.rmtree(build_state, ignore_errors=True)
    monkeypatch.setenv("MOLT_BUILD_STATE_DIR", str(build_state))

    from molt.compiler_analysis import backend_ir as analysis

    original_hash = analysis.stable_payload_hash

    def bounded_hash(payload):
        assert not (isinstance(payload, dict) and "ir" in payload), (
            "analysis reserializes the complete IR instead of reusing body digests"
        )
        return original_hash(payload)

    monkeypatch.setattr(analysis, "stable_payload_hash", bounded_hash)
    monkeypatch.setattr(
        cli_backend_ir_analysis_cache, "stable_payload_hash", bounded_hash
    )
    monkeypatch.delenv("MOLT_VERIFY_FUNCTION_DIGESTS", raising=False)
    _, seeds = function_records.encode_lowering_record(
        b"", ir["functions"], wire_owners={"app__run"}
    )
    owner = FunctionDigests(seeds)

    def unexpected_encode(_function):
        pytest.fail("analysis encoded an admitted function body again")

    monkeypatch.setattr(function_records, "encode_function_body", unexpected_encode)

    first = (
        cli_backend_ir_analysis_cache._cached_backend_ir_binary_image_analysis_payload(
            project_root=tmp_path,
            ir=ir,
            function_digests=owner,
        )
    )
    second = (
        cli_backend_ir_analysis_cache._cached_backend_ir_binary_image_analysis_payload(
            project_root=tmp_path,
            ir=ir,
            function_digests=owner,
        )
    )

    assert first.cache_hit is False
    assert second.cache_hit is True
    assert second.cache_key == first.cache_key
    assert second.cache_path == first.cache_path
    assert second.cache_path.exists()
    assert second.payload == first.payload


def test_backend_ir_analysis_cache_preserves_order_source_and_header_inputs(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("MOLT_BUILD_STATE_DIR", str(tmp_path / "state"))
    first = {
        "name": "first",
        "params": [],
        "return_abi": "void",
        "execution_context": "inherited",
        "source_file": "app.py",
        "ops": [
            {"kind": "call", "s_value": "callee", "args": ["value"], "source_line": 3}
        ],
    }
    second = {"name": "second", "params": [], "return_abi": "void", "ops": []}
    variants = [
        {"functions": [first, second]},
        {"functions": [second, first]},
        {"functions": [first, second], "profile": {}},
        {"functions": [first, second], "runtime_feedback": {}},
        {"functions": [{**first, "source_file": "changed.py"}, second]},
        {
            "functions": [
                {**first, "ops": [{**first["ops"][0], "source_line": 4}]},
                second,
            ]
        },
        {
            "functions": [
                {**first, "ops": [{"kind": "const", "value": 42, "source_line": 3}]},
                second,
            ]
        },
    ]
    owner = FunctionDigests()
    keys = set()
    for ir in variants:
        result = cli_backend_ir_analysis_cache._cached_backend_ir_binary_image_analysis_payload(
            project_root=tmp_path, ir=ir, function_digests=owner
        )
        assert not result.cache_hit
        keys.add(result.cache_key)
        expected_order = [function["name"] for function in ir["functions"]]
        expected_hash = hashlib.sha256(
            json.dumps(expected_order, separators=(",", ":")).encode()
        ).hexdigest()
        assert result.payload["backend_ir"]["function_order_hash"] == expected_hash
        assert result.payload["backend_ir"]["profile_attached"] == ("profile" in ir)
        assert result.payload["backend_ir"]["runtime_feedback_attached"] == (
            "runtime_feedback" in ir
        )
        # New objects with equal content must read the same cached observation.
        replay = cli_backend_ir_analysis_cache._cached_backend_ir_binary_image_analysis_payload(
            project_root=tmp_path,
            ir=copy.deepcopy(ir),
            function_digests=FunctionDigests(),
        )
        assert replay.cache_hit and replay.payload == result.payload
    assert len(keys) == len(variants)

    # Analysis facts, independently of IR bytes, also invalidate the cache.
    monkeypatch.setattr(
        cli_backend_ir_analysis_cache,
        "backend_ir_binary_image_analysis_authority_hash",
        lambda: "changed-analysis-authority",
    )
    changed = (
        cli_backend_ir_analysis_cache._cached_backend_ir_binary_image_analysis_payload(
            project_root=tmp_path, ir=variants[0], function_digests=owner
        )
    )
    assert not changed.cache_hit and changed.cache_key not in keys
