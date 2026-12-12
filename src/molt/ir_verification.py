"""The standalone verifier and its admission probe consume the same typed reply."""

from typing import Annotated, Literal

import msgspec

_Count = Annotated[int, msgspec.Meta(ge=0)]


class Diagnostic(msgspec.Struct, frozen=True, forbid_unknown_fields=True):
    function: str
    op_index: int
    # Display text from simple_verify::diagnostic (impl ToString), including
    # invalid input spellings that cannot be a member of the closed OpKind.
    kind: str
    message: str

    def __str__(self) -> str:
        return (
            f"  [{self.kind}] function {self.function!r}, "
            f"op #{self.op_index}: {self.message}"
        )


class VerificationResult(msgspec.Struct, frozen=True, forbid_unknown_fields=True):
    errors: list[Diagnostic]
    warnings: list[Diagnostic]
    functions_checked: _Count
    ops_checked: _Count
    verifier_pid: int | None
    verifier_cpu_seconds: Annotated[float, msgspec.Meta(ge=0)]
    verifier_lifetime_peak_rss_bytes: _Count

    @property
    def ok(self) -> bool:
        return not self.errors


class _Response(msgspec.Struct, forbid_unknown_fields=True):
    schema: Literal["molt.simple-ir-verification.v2"]
    id: _Count | None = None
    report: VerificationResult | None = None
    transport_error: str | None = None


_RESPONSE = msgspec.json.Decoder(_Response)


def decode_verification(
    data: bytes | str, request_id: int, *, pid: int | None = None
) -> VerificationResult:
    try:
        reply = _RESPONSE.decode(data)
    except msgspec.DecodeError as exc:
        raise RuntimeError(f"Invalid IR verifier response: {exc}") from exc
    if reply.transport_error is not None and reply.id is None and reply.report is None:
        raise ValueError(f"invalid SimpleIR transport: {reply.transport_error}")
    report = reply.report
    if reply.transport_error is not None or reply.id != request_id or report is None:
        raise RuntimeError(f"Invalid IR verifier response for request {request_id}")
    if (
        not report.verifier_pid
        or report.verifier_pid < 0
        or (pid is not None and report.verifier_pid != pid)
    ):
        raise RuntimeError("Rust IR verifier process identity mismatch")
    return report
