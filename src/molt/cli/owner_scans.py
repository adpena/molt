"""Decode complete Rust transfers for deferred bodies in the discovery queue."""

from __future__ import annotations

from collections.abc import Iterable
import re

import msgspec
from dataclasses import dataclass, field
from pathlib import Path
from typing import TYPE_CHECKING, cast, get_args

from molt.backend_protocol_generated import (
    DeferredOwnerQuery,
    OwnerCallOperand,
    OwnerScanAnswer,
    OwnerScanArgument,
    OwnerScanPremise,
    OwnerTransfer,
    SourceKey,
)
from molt.compiler_analysis.python_binding_facts import (
    PythonActivationPartition,
    PythonFunctionResult,
    PythonSourceArgument,
    PythonSourceCall,
    PythonSourceCallDispatch,
    PythonSourceCallableDeclaration,
    PythonSourceElement,
)
from molt.compiler_analysis.python_function_kind import FunctionKind
from molt.compiler_analysis.python_identity_catalog_generated import (
    INTRINSIC_NATIVE_INITIALIZERS,
    PythonElementProtocol,
    SourceDemandPhase,
)
from molt.compiler_analysis.python_import_scan import ResidentPremiseRead
from molt.compiler_analysis.python_imports import (
    SourceAllExports,
    SourceAttributeWrite,
    SourceExportStatus,
    SourceImportCall,
    SourceImportSite,
    StaticImportPlan,
    _ImportScanRequests,
    _SourceValueDemand,
    _SourceValueSummary,
)
from molt.compiler_analysis.python_namespace_writes import python_package_name
from molt.compiler_analysis.python_source_keys import decode_python_source_key
from molt.compiler_analysis.python_value_identity import source_callable_mask

if TYPE_CHECKING:
    from molt.cli.syntax_facts import SyntaxFactsTable
    from molt.compiler_analysis.python_namespace_graph import PythonNamespacePremise
    from molt.compiler_analysis.python_source_keys import PythonSourceKey
    from molt.compiler_analysis.python_string_facts import SourceStringArguments
    from molt.target_python import TargetPythonVersion


def _wire_key(key: PythonSourceKey) -> SourceKey:
    line, col, end_line, end_col, kind = key
    return SourceKey(line=line, col=col, end_line=end_line, end_col=end_col, kind=kind)


def _member_words(mask: int) -> tuple[int, ...]:
    if mask < 0 or mask.bit_length() > 192:
        raise ValueError("invalid canonical member mask")
    word = (1 << 64) - 1
    return tuple((mask >> shift) & word for shift in (0, 64, 128))


def identity_words(mask: int) -> tuple[int, ...]:
    if mask < 0 or mask.bit_length() > 256:
        raise ValueError("invalid canonical identity mask")
    word = (1 << 64) - 1
    return tuple((mask >> shift) & word for shift in (0, 64, 128, 192))


def wire_owner_scan_premise(premise: PythonNamespacePremise) -> OwnerScanPremise:
    return OwnerScanPremise(
        foreign_writes=premise.foreign_writes,
        foreign_universe=None
        if premise.foreign_universe is None
        else tuple(sorted(premise.foreign_universe)),
        normal_none_intrinsics=identity_words(premise.normal_none_intrinsics),
        member_writes=_member_words(premise.member_writes),
        entry_member_writes=_member_words(premise.entry_member_writes),
        noncanonical_imports=premise.noncanonical_imports,
        code_rebinding=premise.code_rebinding,
        opaque_activation_sources=None
        if premise.opaque_activation_sources is None
        else tuple(map(_wire_key, premise.opaque_activation_sources)),
    )


def _identity(words: tuple[int, ...]) -> int:
    if len(words) != 4 or any(w < 0 or w.bit_length() > 64 for w in words):
        raise ValueError("invalid canonical identity mask")
    return sum(word << (i * 64) for i, word in enumerate(words))


def _decode(
    keys: tuple[PythonSourceKey, ...], row: OwnerTransfer
) -> _ImportScanRequests:
    def key(index: int) -> PythonSourceKey:
        if not 0 <= index < len(keys):
            raise ValueError("invalid source key index in resident owner transfer")
        return keys[index]

    def maybe(index: int | None) -> PythonSourceKey | None:
        return None if index is None else key(index)

    def origins(indices: tuple[int, ...]) -> frozenset[PythonSourceKey]:
        return frozenset(map(key, indices))

    def operand(item: OwnerCallOperand) -> PythonSourceArgument:
        if item.position is not None and (
            item.position < 0 or item.keyword is not None
        ):
            raise ValueError("invalid call argument selector")
        selector = item.position if item.keyword is None else item.keyword
        return selector, origins(item.direct), origins(item.exposed)

    opaque = StaticImportPlan((), (), True, True)
    result = row.result
    functions = (
        ()
        if result is None
        else (
            PythonFunctionResult(
                key(result.owner),
                origins(result.returned),
                origins(result.returned_exposed),
                origins(result.yielded),
                origins(result.yielded_exposed),
                result.returns_calls_only,
            ),
        )
    )
    values = _SourceValueSummary(
        functions=functions,
        calls=tuple(
            PythonSourceCall(
                key(c.owner),
                origins(c.callees),
                source_callable_mask(_identity(c.intrinsic_result), allow_other=True),
                tuple(map(operand, c.arguments)),
                c.argument_strings,
                c.bound_update_keys,
                c.unbound_update_keys,
                PythonSourceCallDispatch(c.dispatch),
                maybe(c.frame),
            )
            for c in row.calls
        ),
        call_imports=tuple(
            SourceImportCall(
                source_callable_mask(_identity(c.identities)),
                SourceImportSite(key(c.site), None, opaque, opaque),
                c.returned_modules,
                origins(c.returned_sources),
                origins(c.returned_exposed),
            )
            for c in row.runtime_calls
        ),
        declarations=tuple(
            PythonSourceCallableDeclaration(
                key(d.owner),
                FunctionKind(d.kind),
                tuple(map(key, d.positional)),
                maybe(d.vararg),
                tuple((kw.name, key(kw.key)) for kw in d.keywords),
                maybe(d.kwarg),
                origins(d.required),
            )
            for d in row.declarations
        ),
        attributes=tuple(
            (key(a.owner), a.name, origins(a.receivers)) for a in row.attributes
        ),
        elements=tuple(
            PythonSourceElement(
                key(e.owner),
                PythonElementProtocol(e.protocol),
                origins(e.origins),
                e.key,
            )
            for e in row.elements
        ),
        callables=tuple(
            (key(c.owner), source_callable_mask(_identity(c.identity_words)))
            for c in row.callables
        ),
        completions=tuple((key(c.owner), origins(c.origins)) for c in row.completions),
        attribute_writes=tuple(
            SourceAttributeWrite(
                key(w.source),
                maybe(w.owner),
                origins(w.receivers),
                w.names,
            )
            for w in row.attribute_writes
        ),
        activation_partitions=tuple(
            PythonActivationPartition(
                key(p.owner),
                tuple(
                    None if c.strings is None else frozenset(c.strings)
                    for c in p.classes
                ),
            )
            for p in row.partitions
        ),
    )
    if any(d.phase not in get_args(SourceDemandPhase) for d in row.demands):
        raise ValueError("invalid source demand phase")
    exports = row.exports
    return _ImportScanRequests(
        imports=(),
        source_executions=(),
        source_values=values,
        source_demands=tuple(
            _SourceValueDemand(
                key(d.source),
                cast("SourceDemandPhase", d.phase),
                d.argument_count,
                maybe(d.owner),
                maybe(d.argument_call),
            )
            for d in row.demands
        ),
        all_exports=SourceAllExports(
            cast("SourceExportStatus", exports.status), exports.names, exports.reason
        ),
    )


@dataclass(slots=True, frozen=True)
class ResidentTransfer:
    requests: _ImportScanRequests
    answer: OwnerScanAnswer
    premise_read: ResidentPremiseRead | None

    @classmethod
    def decode(
        cls, answer: OwnerScanAnswer, premise_read: ResidentPremiseRead | None = None
    ) -> ResidentTransfer | None:
        if answer.transfer is None:
            return None
        keys = tuple(
            decode_python_source_key(
                (key.line, key.col, key.end_line, key.end_col, key.kind)
            )
            for key in answer.keys
        )
        requests = _decode(keys, answer.transfer)
        if any(
            identities & intrinsic
            for _, identities in requests.source_values.callables
            for intrinsic in INTRINSIC_NATIVE_INITIALIZERS
        ):
            return None
        return cls(requests, answer, premise_read)


_PERSISTED_ANSWER = msgspec.msgpack.Decoder(OwnerScanAnswer)
_RECORD_MARKER = b"molt.deferred-owner.v1\0"
_SURROGATE = re.compile(r"[\ud800-\udfff]")


def encode_owner_record(identity: bytes, answer: OwnerScanAnswer) -> bytes:
    return _RECORD_MARKER + identity + msgspec.msgpack.encode(answer)


def is_owner_record(raw: bytes) -> bool:
    return raw.startswith(_RECORD_MARKER)


def read_owner_record(raw: bytes, identity: bytes) -> _ImportScanRequests | None:
    prefix = _RECORD_MARKER + identity
    if not raw.startswith(prefix):
        return None
    try:
        resident = ResidentTransfer.decode(
            _PERSISTED_ANSWER.decode(memoryview(raw)[len(prefix) :])
        )
    except (ValueError, IndexError, RecursionError, msgspec.DecodeError):
        return None
    return None if resident is None else resident.requests


@dataclass(slots=True)
class _OwnerWave:
    text: str
    premise: PythonNamespacePremise
    wire_premise: OwnerScanPremise | None = None
    answers: dict[
        tuple[PythonSourceKey, SourceStringArguments],
        tuple[OwnerScanAnswer, ResidentPremiseRead],
    ] = field(default_factory=dict)


class ResidentOwnerScans:
    def __init__(self) -> None:
        self._waves: dict[tuple[Path, str, bool, int, str | None], _OwnerWave] = {}

    def query(
        self,
        table: SyntaxFactsTable,
        text: str,
        path: Path,
        target: TargetPythonVersion,
        platform: str | None,
        module: str,
        is_package: bool,
        premise: PythonNamespacePremise | None,
        owner: PythonSourceKey,
        arguments: SourceStringArguments,
        queued: Iterable[PythonSourceKey],
    ) -> ResidentTransfer | None:
        candidates = table.candidate_owners(text, target)
        if (
            (arguments and any(_SURROGATE.search(value) for _, value in arguments))
            or owner not in candidates
            or premise is None
            or premise.foreign_writes is None
            or (
                premise.code_rebinding
                or premise.frame_locals_writer
                or premise.cell_writer
                or premise.instance_class_writer
                or premise.exact_receivers
                or premise.resolved_initializers
                or premise.initializer_refusals
            )
        ):
            return None
        slot = path, module, is_package, target.feature_version[1], platform
        wave = self._waves.get(slot)
        if wave is None or wave.text != text:
            wave = self._waves[slot] = _OwnerWave(text, premise)
        elif wave.premise != premise:
            # Keep a queued transfer only while its bound reads still hold. A
            # declined request is cheap to retry when its policy changes.
            decisions: dict[int, bool] = {}
            for job, (answer, reads) in tuple(wave.answers.items()):
                identity = id(reads)
                if identity not in decisions:
                    decisions[identity] = reads.holds_under(premise)
                if answer.transfer is None or not decisions[identity]:
                    del wave.answers[job]
            wave.premise = premise
            wave.wire_premise = None
        query = (owner, arguments)

        def consume(
            answer: OwnerScanAnswer, reads: ResidentPremiseRead
        ) -> ResidentTransfer | None:
            resident = ResidentTransfer.decode(answer, reads)
            if resident is not None:
                table.stats.owner_consumed += 1
            return resident

        if query in wave.answers:
            return consume(*wave.answers.pop(query))
        package = python_package_name(module, is_package=is_package)
        jobs = [query]
        for pending in queued:
            if (
                pending != owner
                and pending in candidates
                and (pending, ()) not in wave.answers
            ):
                jobs.append((pending, ()))
                if len(jobs) == 64:
                    break
        if wave.wire_premise is None:
            wave.wire_premise = wire_owner_scan_premise(premise)
        response = table.scan_owners(
            text,
            path,
            target,
            platform,
            module,
            is_package,
            package,
            wave.wire_premise,
            tuple(
                DeferredOwnerQuery(
                    owner=_wire_key(site),
                    arguments=tuple(
                        OwnerScanArgument(slot=index, value=value)
                        for index, value in args
                    ),
                )
                for site, args in jobs
            ),
        )
        foreign_slots = frozenset(response.foreign_slots)
        normal_results = _identity(response.normal_result_reads)
        certificates = {
            observed: ResidentPremiseRead(
                premise, foreign_slots, observed, normal_results
            )
            for observed in (False, True)
        }
        for site, answer in zip(jobs, response.answers, strict=True):
            wave.answers[site] = answer, certificates[answer.read_opaque]
        return consume(*wave.answers.pop(query))
