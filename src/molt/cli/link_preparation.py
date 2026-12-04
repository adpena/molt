"""Reduce a finalized backend lease to its pre-link decisions in its receiver."""

from __future__ import annotations

from collections.abc import Callable
from contextlib import ExitStack
from dataclasses import dataclass
import hashlib
from pathlib import Path
from typing import Any, Mapping, Sequence

import msgspec

from molt.backend_protocol import BackendAddressedProgramInput, BackendEmissionOrigin
from molt.backend_protocol_generated import LinkPrepareRequest
from molt.cli.backend_execution import _write_backend_ir_lease
from molt.cli.backend_ir_transport import BackendIrProgram
from molt.cli.cache_keys import _cache_payload_digest_for_function_digests
from molt.cli.json_cache import _read_cached_json_object, _write_cached_json_object
from molt.cli.runtime_paths import _build_state_root
from molt.cli.syntax_facts import SyntaxFactsError, SyntaxFactsTable, _PinnedLinkHost
from molt.compiled_symbols import COMPILED_SYMBOL_PREFIXES, module_init_symbol

_SCHEMA = "molt.backend-link-projection.v1"


@dataclass(frozen=True)
class HeldBackendProgram:
    host: _PinnedLinkHost
    generation: int
    expected_input: BackendAddressedProgramInput

    def compile(self, request_line: bytes, output: Path) -> BackendEmissionOrigin:
        result = self.host.compile(request_line)
        if len(result.jobs) != 1 or not isinstance(job := result.jobs[0], dict):
            raise SyntaxFactsError("the compiler omitted its prepared program job")
        if job.get("ok") is not True or job.get("output_written") is not True:
            raise SyntaxFactsError(
                str(job.get("message") or "prepared compilation failed")
            )
        origin = BackendEmissionOrigin.from_payload(job.get("origin"))
        if origin.input != self.expected_input:
            raise SyntaxFactsError("the compiler consumed another prepared program")
        origin.verify_output(output)
        return origin


@dataclass(frozen=True)
class LinkRequirements:
    runtime_symbols: frozenset[str]
    compiled_call_issue: str | None
    stdlib_body_positions: tuple[int, ...]
    held: HeldBackendProgram | Callable[[], HeldBackendProgram] | None = None


def _validated_archive_positions(
    positions: Sequence[object], functions: Sequence[Mapping[str, object]]
) -> tuple[int, ...] | None:
    indices: list[int] = []
    names: list[str] = []
    for position in positions:
        if type(position) is not int or not 0 <= position < len(functions):
            return None
        name = functions[position].get("name")
        if not isinstance(name, str):
            return None
        indices.append(position)
        names.append(name)
    if len(indices) != len(set(indices)) or names != sorted(names):
        return None
    return tuple(indices)


def _read_projection(
    path: Path, functions: Sequence[Mapping[str, object]]
) -> LinkRequirements | None:
    data = _read_cached_json_object(path)
    if data is None or data.get("schema") != _SCHEMA:
        return None
    symbols = data.get("runtime_symbols")
    positions = data.get("stdlib_body_positions")
    if (
        not isinstance(symbols, list)
        or not all(isinstance(symbol, str) for symbol in symbols)
        or not isinstance(positions, list)
        or (indices := _validated_archive_positions(positions, functions)) is None
    ):
        return None
    return LinkRequirements(frozenset(symbols), None, indices)


def prepare_backend_link(
    scope: ExitStack,
    *,
    project_root: Path,
    program: BackendIrProgram,
    ir: Mapping[str, Any],
    table: SyntaxFactsTable,
    target_triple: str | None,
    entry_module: str,
    stdlib_modules: frozenset[str],
    cache: bool,
    link_host: _PinnedLinkHost | None = None,
) -> LinkRequirements | None:
    """Prepare once on a miss. A memo hit never loads bodies in the receiver."""
    modules = tuple(sorted(stdlib_modules))
    scope_request = LinkPrepareRequest(
        ir_path="",
        target_triple=target_triple,
        compiled_symbol_prefixes=COMPILED_SYMBOL_PREFIXES,
        entry_module=entry_module,
        stdlib_modules=modules,
        stdlib_roots=("molt_main", *map(module_init_symbol, modules)),
    )
    functions = ir["functions"]
    positions_to_ship = program.positions_to_ship_for_link() if link_host else None

    def prepare(host: _PinnedLinkHost) -> LinkRequirements:
        shipped = () if host.uses_resident_daemon else positions_to_ship
        for attempt in range(3 if host.uses_resident_daemon else 1):
            lease = _write_backend_ir_lease(
                project_root, program, shipped=shipped, bind_input=True
            )
            try:
                answer = host.prepare(
                    msgspec.structs.replace(scope_request, ir_path=str(lease.path))
                )
            finally:
                lease.path.unlink(missing_ok=True)
            requested = answer.missing_functions
            if not requested:
                break
            if not host.uses_resident_daemon:
                raise SyntaxFactsError(
                    "a complete prepared program has missing functions"
                )
            eligible = (
                range(len(functions))
                if positions_to_ship is None
                else set(positions_to_ship)
            )
            already_sent = set(shipped or ())
            if len(set(requested)) != len(requested) or any(
                index not in eligible or index in already_sent for index in requested
            ):
                raise SyntaxFactsError(
                    "the resident compiler requested an invalid body"
                )
            # Retry the exact misses; concurrent eviction must converge on one
            # complete wire lease without making Rust-owned bodies editable.
            shipped = requested if attempt == 0 else positions_to_ship
        else:
            raise SyntaxFactsError(
                "the resident compiler could not complete the program"
            )
        positions = _validated_archive_positions(
            answer.stdlib_body_positions, functions
        )
        if positions is None:
            raise SyntaxFactsError(
                "the compiler projected invalid standard library positions"
            )
        held = None
        if answer.compiled_call_issue is None:
            if answer.generation is None or lease.expected_input is None:
                raise SyntaxFactsError("the compiler omitted the held program identity")
            held = HeldBackendProgram(host, answer.generation, lease.expected_input)
        return LinkRequirements(
            frozenset(answer.runtime_symbols),
            answer.compiled_call_issue,
            positions,
            held,
        )

    def retain_memo(
        host: _PinnedLinkHost, saved: LinkRequirements
    ) -> HeldBackendProgram:
        checked = prepare(host)
        if (
            checked.compiled_call_issue is not None
            or checked.stdlib_body_positions != saved.stdlib_body_positions
            or checked.runtime_symbols != saved.runtime_symbols
            or not isinstance(checked.held, HeldBackendProgram)
        ):
            raise SyntaxFactsError(
                "prepared program changed its cached link projection"
            )
        program.release_serialized_bodies()
        return checked.held

    memo = None
    if cache and (compiler := table.compiler_cache_fingerprint()) is not None:
        header = {
            name: ir[name]
            for name in ("module_catalog", "module_registry", "profile", "code_slots")
            if name in ir
        }
        digests = program.digests
        identity = _cache_payload_digest_for_function_digests(
            header, function_count=len(digests), function_digests=digests
        )
        authority = hashlib.sha256(
            msgspec.json.encode((_SCHEMA, compiler, identity, scope_request))
        ).hexdigest()
        memo = (
            _build_state_root(project_root)
            / "backend_link_projections"
            / authority[:2]
            / (authority + ".json")
        )
        if (saved := _read_projection(memo, functions)) is not None:
            if link_host is not None and positions_to_ship is not None:
                pinned = link_host
                result = saved
                return LinkRequirements(
                    saved.runtime_symbols,
                    None,
                    saved.stdlib_body_positions,
                    lambda: retain_memo(pinned, result),
                )
            return saved
    if link_host is None:
        with ExitStack() as pending:
            link_host = pending.enter_context(table.pinned_link_host())
            if not link_host.supports_held_link():
                return None
            scope.enter_context(pending.pop_all())
    prepared = prepare(link_host)
    if memo is not None and prepared.compiled_call_issue is None:
        _write_cached_json_object(
            memo,
            {
                "schema": _SCHEMA,
                "runtime_symbols": sorted(prepared.runtime_symbols),
                "stdlib_body_positions": prepared.stdlib_body_positions,
            },
        )
    return prepared
