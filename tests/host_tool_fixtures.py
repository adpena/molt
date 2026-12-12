"""Session-owned compiler tools share host products under the pytest guard."""

from __future__ import annotations

import os
from pathlib import Path
from collections.abc import Iterator
from contextlib import contextmanager
from typing import TYPE_CHECKING

import pytest

if TYPE_CHECKING:
    from molt.cli.syntax_facts import SyntaxFactsProducer
    from tests.conftest import _SyntaxFactsGate


@contextmanager
def host_tool_admission(gate: _SyntaxFactsGate) -> Iterator[None]:
    """Use the host store snapshot taken before the first test isolated its outputs."""
    from molt.cargo_execution_policy import RUST_COMPILER_CACHE_ENV
    from molt.cli.runtime_paths import _build_state_root_cached
    from molt.dx import (
        ARTIFACT_ROOT_ENV,
        EXTERNAL_ARTIFACT_ROOTS_ENV,
        SCRATCH_STORAGE_ENV,
    )
    from molt.memory_guard_paths import STATE_ROOT_ENV

    from tests.conftest import _HOST_ENVIRONMENT

    # The session guard binds its root after the autouse gate took its snapshot.
    # A cold nested Cargo guard must stay there even under host product placement.
    environment = gate.environment.copy()
    environment[STATE_ROOT_ENV] = os.environ[STATE_ROOT_ENV]
    environment.pop(SCRATCH_STORAGE_ENV, None)
    for key in (
        ARTIFACT_ROOT_ENV,
        EXTERNAL_ARTIFACT_ROOTS_ENV,
        "CARGO_TARGET_DIR",
        RUST_COMPILER_CACHE_ENV,
    ):
        if key in _HOST_ENVIRONMENT:
            environment[key] = _HOST_ENVIRONMENT[key]
        else:
            environment.pop(key, None)
    with pytest.MonkeyPatch.context() as patch:
        for module, name, value in gate.placement:
            patch.setattr(module, name, value)
        for key in os.environ.keys() - environment.keys():
            patch.delenv(key)
        for key, value in environment.items():
            if os.environ.get(key) != value:
                patch.setenv(key, value)
        # The cache holds roots the test's placement resolved; it must
        # hold none of the host's after admission either.
        _build_state_root_cached.cache_clear()
        try:
            yield
        finally:
            _build_state_root_cached.cache_clear()


@pytest.fixture(scope="session")
def host_ir_verifier(_host_syntax_facts_gate: _SyntaxFactsGate) -> Iterator[None]:
    from tools.rust_ir_verifier import (
        close_process_local_verifier,
        start_process_local_verifier,
    )

    with host_tool_admission(_host_syntax_facts_gate):
        start_process_local_verifier()
    try:
        yield
    finally:
        close_process_local_verifier()


@pytest.fixture
def host_build_syntax_facts(
    host_syntax_facts: SyntaxFactsProducer, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Use the session's real compiler with each frontend build's own cache.

    Tests stopping at frontend materialization share the admitted producer.
    Their private product stores cannot prove provenance of a sibling's
    Cargo Fresh result, and the host store is read-only inside a test.
    """
    from dataclasses import replace

    from molt.cli import frontend_pipeline
    from molt.cli.syntax_facts import SyntaxFactsTable
    from molt.default_paths import syntax_facts_store_root

    def table(*, cache_root: Path, **_options: object) -> SyntaxFactsTable:
        producer = replace(host_syntax_facts, store=syntax_facts_store_root(cache_root))
        return SyntaxFactsTable(lambda: producer)

    monkeypatch.setattr(frontend_pipeline, "build_syntax_facts_table", table)
