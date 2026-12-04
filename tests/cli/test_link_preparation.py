from collections.abc import Generator
from contextlib import ExitStack, contextmanager
import json
from pathlib import Path
from threading import Thread
from typing import cast

import pytest

from molt.backend_protocol_generated import LinkPrepareRequest, LinkPrepareResponse
from molt.cli import link_preparation, syntax_facts
from molt.cli.backend_ir_transport import BackendIrProgram
from molt.cli.cache_keys import FunctionDigests


class _Host:
    def __init__(self, producer: syntax_facts.SyntaxFactsProducer) -> None:
        self._daemon = producer.daemon
        self.closed = False
        self.released: list[int] = []
        self.requests: list[LinkPrepareRequest] = []
        self.commits: list[bytes] = []

    def supports_held_link(self) -> bool:
        return True

    def prepare_link(self, request: LinkPrepareRequest) -> LinkPrepareResponse:
        assert not self.closed and Path(request.ir_path).is_file()
        self.requests.append(request)
        return LinkPrepareResponse(
            generation=len(self.requests),
            missing_functions=(),
            runtime_symbols=(),
            compiled_call_issue=None,
            stdlib_body_positions=(),
        )

    def compile_link(self, request: bytes) -> syntax_facts._Response:
        assert not self.closed
        self.commits.append(request)
        return syntax_facts._Response(ok=True, pong=False)

    def release_link(self, generation: int) -> None:
        assert not self.closed
        self.released.append(generation)

    def close(self) -> None:
        self.closed = True


def test_link_prepare_has_only_requested_observation_environment(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from molt.backend_environment import environment_keys

    host = object.__new__(syntax_facts._CompilerHost)
    host.program_head = None
    messages: list[bytes] = []

    def respond(line: bytes) -> tuple[syntax_facts._Response, int]:
        messages.append(line)
        report = LinkPrepareResponse(
            generation=1,
            missing_functions=(),
            runtime_symbols=(),
            compiled_call_issue=None,
            stdlib_body_positions=(),
        )
        return syntax_facts._Response(ok=True, pong=False, link_prepare=report), 0

    monkeypatch.setattr(host, "_exchange_line", respond)
    for name in environment_keys("observation"):
        monkeypatch.delenv(name, raising=False)
    monkeypatch.setenv("MOLT_ENTRY_MODULE", "ambient")
    request = LinkPrepareRequest(
        ir_path="lease.msgpack",
        target_triple=None,
        compiled_symbol_prefixes=(),
        entry_module="current",
        stdlib_modules=(),
        stdlib_roots=(),
    )
    assert host.prepare_link(request).generation == 1
    assert "env" not in json.loads(messages[0])

    monkeypatch.setenv("MOLT_BACKEND_TIMING", "1")
    assert host.prepare_link(request).generation == 1
    assert json.loads(messages[1])["env"] == {"MOLT_BACKEND_TIMING": "1"}


def test_second_build_close_waits_for_held_program(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    slot = syntax_facts._HostSlot()
    monkeypatch.setattr(syntax_facts, "_HOST_SLOT", slot)
    monkeypatch.setattr(syntax_facts, "_CompilerHost", _Host)
    producer = syntax_facts.SyntaxFactsProducer(tmp_path / "molt-backend", None)
    lease = tmp_path / "lease.msgpack"
    lease.touch()
    with syntax_facts._pinned_link_host(producer) as first:
        report = first.prepare(
            LinkPrepareRequest(
                ir_path=str(lease),
                target_triple=None,
                compiled_symbol_prefixes=("py.",),
                entry_module="main",
                stdlib_modules=(),
                stdlib_roots=(),
            )
        )
        assert report.generation == 1
        active = cast(_Host, slot.host)

        def finish_discovery() -> None:
            with syntax_facts._producer_host(producer) as second:
                assert second is active
            syntax_facts.close_producer_host()

        second = Thread(target=finish_discovery)
        second.start()
        second.join(timeout=5)
        assert not second.is_alive()
        assert first.compile(b"commit").ok
        assert active.commits == [b"commit"]
        assert active is slot.host and not active.closed
    assert active.released == [1] and active.closed
    assert slot.host is None


def test_archive_projection_requires_lexical_function_order() -> None:
    functions = [{"name": "zeta"}, {"name": "alpha"}]
    assert link_preparation._validated_archive_positions([1, 0], functions) == (1, 0)
    for invalid in ([0, 1], [-1], [2], [True], [1, 1]):
        assert link_preparation._validated_archive_positions(invalid, functions) is None


def test_link_memo_binds_python_symbol_prefixes(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    slot = syntax_facts._HostSlot()
    monkeypatch.setattr(syntax_facts, "_HOST_SLOT", slot)
    monkeypatch.setattr(syntax_facts, "_CompilerHost", _Host)
    monkeypatch.setattr(link_preparation, "_build_state_root", lambda _: tmp_path)
    table = syntax_facts.SyntaxFactsTable(
        lambda: syntax_facts.SyntaxFactsProducer(
            tmp_path / "compiler", None, "compiler-fingerprint"
        )
    )
    monkeypatch.setattr(link_preparation, "COMPILED_SYMBOL_PREFIXES", ("original.",))
    program_ir = {
        "functions": [
            {
                "name": "molt_main",
                "params": [],
                "ops": [{"kind": "ret_void"}],
                "return_abi": "void",
            }
        ]
    }
    program = BackendIrProgram(program_ir, FunctionDigests())

    @contextmanager
    def prepare() -> Generator[link_preparation.LinkRequirements | None]:
        with ExitStack() as scope:
            yield link_preparation.prepare_backend_link(
                scope,
                project_root=tmp_path,
                program=program,
                ir=program_ir,
                table=table,
                target_triple=None,
                entry_module="main",
                stdlib_modules=frozenset(),
                cache=True,
            )

    with prepare() as first:
        assert first is not None and first.held is not None
    with prepare() as reused:
        assert reused is not None and reused.held is None
    monkeypatch.setattr(link_preparation, "COMPILED_SYMBOL_PREFIXES", ("changed.",))
    with prepare() as changed:
        assert changed is not None and changed.held is not None
    producer = cast(_Host, slot.host)
    assert [request.compiled_symbol_prefixes for request in producer.requests] == [
        ("original.",),
        ("changed.",),
    ]
    syntax_facts.close_producer_host()


@pytest.mark.parametrize("requested", [(2,), (0,)], ids=["wire-miss", "held-refusal"])
def test_resident_link_sends_only_validated_wire_misses(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    requested: tuple[int, ...],
) -> None:
    import msgspec

    from molt.backend_daemon_custody import BackendDaemonIdentity
    from molt.cli.function_records import FunctionWireSeed
    from molt.source_callable_bodies import PublishedSourceFunction, SourceAssemblyFacts

    def unexpected_body_read() -> bytes:
        pytest.fail("the resident source body must stay on the compiler side")

    initializer = PublishedSourceFunction(
        {"name": "pyinit.provider", "params": [], "return_abi": "void"},
        lambda: msgspec.Raw(unexpected_body_read()),
        SourceAssemblyFacts(0, 0, (), ()),
    )
    functions = [
        initializer,
        {"name": "cached", "params": [], "ops": [{"kind": "ret_void"}]},
        {"name": "missing", "params": [], "ops": [{"kind": "ret_void"}]},
    ]
    ir = {"functions": functions}
    digests = FunctionDigests(
        (FunctionWireSeed(initializer, b"x" * 32, encoded=unexpected_body_read),)
    )
    program = BackendIrProgram(ir, digests)
    socket_path = tmp_path / "compiler.sock"
    backend = tmp_path / "compiler"
    daemon = BackendDaemonIdentity(
        1, socket_path, tmp_path, "release", "test", backend, 0.0
    )
    producer = syntax_facts.SyntaxFactsProducer(backend, None, daemon=daemon)
    table = syntax_facts.SyntaxFactsTable(lambda: producer)
    received: list[list[str]] = []

    class Host(_Host):
        def prepare_link(self, request: LinkPrepareRequest) -> LinkPrepareResponse:
            frame = msgspec.msgpack.decode(Path(request.ir_path).read_bytes())
            received.append(
                [
                    msgspec.msgpack.decode(body)["name"]
                    for body in frame["function_bodies"]
                ]
            )
            return LinkPrepareResponse(
                generation=1 if len(received) > 1 else None,
                missing_functions=requested if len(received) == 1 else (),
                runtime_symbols=(),
                compiled_call_issue=None,
                stdlib_body_positions=(),
            )

    slot = syntax_facts._HostSlot()
    monkeypatch.setattr(syntax_facts, "_HOST_SLOT", slot)
    monkeypatch.setattr(syntax_facts, "_CompilerHost", Host)
    with ExitStack() as scope:
        link_host = scope.enter_context(table.pinned_link_host())

        def prepare() -> link_preparation.LinkRequirements | None:
            return link_preparation.prepare_backend_link(
                scope,
                project_root=tmp_path,
                program=program,
                ir=ir,
                table=table,
                target_triple=None,
                entry_module="main",
                stdlib_modules=frozenset(),
                cache=False,
                link_host=link_host,
            )

        if requested == (0,):
            with pytest.raises(
                syntax_facts.SyntaxFactsError, match="requested an invalid body"
            ):
                prepare()
            assert received == [[]]
        else:
            result = prepare()
            assert result is not None and isinstance(
                result.held, link_preparation.HeldBackendProgram
            )
            assert received == [[], ["missing"]]
    syntax_facts.close_producer_host()
