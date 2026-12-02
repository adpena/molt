from contextlib import ExitStack, contextmanager
from pathlib import Path
from threading import Thread

from molt.backend_protocol_generated import LinkPrepareRequest, LinkPrepareResponse
from molt.cli import link_preparation, syntax_facts
from molt.cli.backend_ir_transport import BackendIrProgram
from molt.cli.cache_keys import FunctionDigests


class _Host:
    def __init__(self, binary: Path) -> None:
        del binary
        self.closed = False
        self.released: list[int] = []
        self.requests: list[LinkPrepareRequest] = []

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

    def compile_link(self, request: bytes) -> object:
        assert not self.closed
        return request

    def release_link(self, generation: int) -> None:
        assert not self.closed
        self.released.append(generation)

    def close(self) -> None:
        self.closed = True


def test_second_build_close_waits_for_held_program(monkeypatch, tmp_path):
    slot = syntax_facts._HostSlot()
    monkeypatch.setattr(syntax_facts, "_HOST_SLOT", slot)
    monkeypatch.setattr(syntax_facts, "_StdioHost", _Host)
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
        active = slot.host

        def finish_discovery():
            with syntax_facts._producer_host(producer) as second:
                assert second is active
            syntax_facts.close_producer_host()

        second = Thread(target=finish_discovery)
        second.start()
        second.join(timeout=5)
        assert not second.is_alive()
        assert first.compile(b"commit") == b"commit"
        assert active is slot.host and not active.closed
    assert active.released == [1] and active.closed
    assert slot.host is None


def test_archive_projection_requires_lexical_function_order():
    functions = [{"name": "zeta"}, {"name": "alpha"}]
    assert link_preparation._validated_archive_positions([1, 0], functions) == (1, 0)
    for invalid in ([0, 1], [-1], [2], [True], [1, 1]):
        assert link_preparation._validated_archive_positions(invalid, functions) is None


def test_link_memo_binds_python_symbol_prefixes(monkeypatch, tmp_path):
    slot = syntax_facts._HostSlot()
    monkeypatch.setattr(syntax_facts, "_HOST_SLOT", slot)
    monkeypatch.setattr(syntax_facts, "_StdioHost", _Host)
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
    def prepare():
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
    producer = slot.host
    assert producer is not None
    assert [request.compiled_symbol_prefixes for request in producer.requests] == [
        ("original.",),
        ("changed.",),
    ]
    syntax_facts.close_producer_host()
