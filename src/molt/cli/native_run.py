"""Project the selected cold native guest to its launcher-owned guard."""

from __future__ import annotations

import json
from collections.abc import Generator
from contextlib import ExitStack, contextmanager
from contextvars import ContextVar
from dataclasses import dataclass
import os
from pathlib import Path
import socket
import sys

from msgspec.structs import asdict

from molt import build_record, build_record_handoff, checkout_state, temporary_artifacts
from molt.build_output_selection import BuildOutputSelection
from molt.build_record_schema_generated import Handoff
from molt.build_products import BuildProducts
from molt.cli.command_runtime import _load_cli_harness_memory_guard
from molt.cli.output import json_payload
from molt.default_paths import _default_molt_cache, hot_state
from molt.host_tool_products import HostToolProduct
from molt.input_report import stat_token
from molt.memory_guard_paths import memory_guard_state_root
from molt.process_environment import ProcessEnvironment


@dataclass(frozen=True, slots=True)
class _Recording:
    path: Path
    key: bytes
    ledger: build_record.InputLedger
    inputs: ExitStack
    nested_receipt: Path


_RECORDING: ContextVar[_Recording | None] = ContextVar(
    "native_run_recording", default=None
)


@contextmanager
def recording_native_run() -> Generator[None]:
    handoff = build_record_handoff.current()
    if not build_record_handoff.has_native_run_channel() or not isinstance(
        handoff, Handoff
    ):
        yield
        return
    from molt.cli.build_command import _record_target

    cache = _default_molt_cache()
    target = _record_target(handoff, cache)
    if isinstance(target, str):
        yield
        return
    parent = build_record.transient_root(cache)
    with ExitStack() as custody:
        try:
            inputs = custody.enter_context(ExitStack())
            ledger = inputs.enter_context(build_record.recording(parent))
            transfer = custody.enter_context(
                temporary_artifacts.OwnedTemporaryDirectory(prefix="run-", dir=parent)
            )
        except OSError:
            custody.close()
            yield
            return
        state = _RECORDING.set(
            _Recording(
                target, handoff.key, ledger, inputs, Path(transfer) / "build.json"
            )
        )
        try:
            build_record.report_python_startup()
            yield
        finally:
            _RECORDING.reset(state)


def export_nested_certificate(env: ProcessEnvironment) -> ProcessEnvironment:
    recording = _RECORDING.get()
    if recording is None:
        return env
    from molt.cli.build_command import _report_executed_code

    recording.inputs.close()
    _report_executed_code(recording.ledger)
    return env.updated(
        {build_record_handoff.PUBLICATION_VARIABLE: os.fspath(recording.nested_receipt)}
    )


def _publish_run(plan: dict[str, object], products: BuildProducts, cwd: Path) -> None:
    recording = _RECORDING.get()
    if recording is None or not recording.nested_receipt.is_file():
        return
    try:
        proof = json.loads(recording.nested_receipt.read_bytes())
        plan = {**plan, "build_certificate": proof}
        layout = BuildOutputSelection.capture(
            None, products.consumer, out_dir=None, project_root=cwd
        )
        ledger = recording.ledger
        ledger.products = products
        ledger.result_json = json.dumps(
            json_payload(
                "build",
                "ok",
                data=dict(
                    output=os.fspath(products.consumer),
                    consumer_output=os.fspath(products.consumer),
                    artifacts={},
                    cache=dict(hit=False),
                    native_run=plan,
                ),
            ),
            default=os.fspath,
        )
        build_record.resolve_observed(
            ledger,
            (recording.path.parent.parent, recording.nested_receipt.parent),
            published_outputs=products.paths(),
        )
        refusal = build_record.write_record(
            recording.path, recording.key, ledger, output=layout
        )
    except (OSError, TypeError, ValueError) as error:
        refusal = str(error)
    if refusal and "--verbose" in sys.argv:
        print(f"Native run record not written: {refusal}", file=sys.stderr)


def launch_native(
    products: BuildProducts,
    arguments: list[str],
    env: ProcessEnvironment,
    cwd: Path,
    compiler: Path,
    *,
    presentation: dict[str, bool],
    duration: float,
) -> int | None:
    fd = build_record_handoff.take_native_run_channel()
    if fd is None:
        return None
    with socket.socket(fileno=fd) as channel:
        suffix = len(sys.argv) - 1 - len(arguments)
        if suffix < 2 or sys.argv[suffix + 1 :] != arguments:
            return None
        scratch, artifact, _alternate = temporary_artifacts._scratch_placement(
            compiler, env
        )
        bound = hot_state(artifact) if artifact is not None else None
        reserve = (
            bound.reserve_bytes
            if bound is not None and scratch.is_relative_to(bound.root)
            else 0
        )
        command = (str(products.consumer), *arguments)
        roots = checkout_state.checkout_state_command_roots(
            compiler, env, command, cwd=cwd
        )
        uses, locks = checkout_state._state_lock_plan(
            (*roots, (Path(sys.prefix), None))
        )
        resources = []
        for coordinate, _owner in uses:
            metadata = checkout_state._state_metadata_root(coordinate.root)
            owner = metadata / checkout_state.OWNER_RECORD
            token = stat_token(owner)
            stamp = metadata / checkout_state.LAST_USE_STAMP
            if token is None or not stamp.is_file():
                return None
            resources.append(
                dict(
                    root=coordinate.root,
                    owner=owner,
                    owner_token=asdict(build_record._wire_token(token)),
                    stamp=stamp,
                )
            )
        guard = _load_cli_harness_memory_guard(cwd, guard_source_root=compiler)
        sentinel = guard.process_sentinel
        plan = dict(
            version="v1",
            cwd=cwd,
            guest_arguments_from=suffix,
            compiler_root=compiler,
            guard_state_root=memory_guard_state_root(compiler, env),
            scratch_root=scratch,
            scratch_reserve_bytes=reserve,
            artifact_paths=guard.memory_guard.command_artifact_scope(
                compiler, command, env, cwd=cwd
            ).paths,
            checkout_use=dict(
                resources=resources,
                locks=sorted(
                    locks, key=lambda path: (len(locks[path].parts), str(locks[path]))
                ),
            ),
            repo_scope=dict(
                roots=sentinel._normalized_repo_tokens(compiler),
                entrypoints=sentinel.guarded_entrypoint_tokens(),
                tool_products=[product.value for product in HostToolProduct],
            ),
            presentation=presentation,
        )
        request = dict(
            consumer=products.consumer,
            selected=dict(
                plan=plan,
                products=[
                    (path, asdict(build_record._wire_token(token)))
                    for path, token in products.publication_tokens
                ],
            ),
            environment=env.child_block(),
            build_elapsed_ns=int(duration * 1_000_000_000),
        )
        try:
            payload = json.dumps(request, default=os.fspath, ensure_ascii=False).encode(
                "utf-8"
            )
        except UnicodeError:
            return None
        if len(payload) > 1024 * 1024:
            return None
        sys.stdout.flush()
        sys.stderr.flush()
        channel.sendall(len(payload).to_bytes(4, "big") + payload)
        with channel.makefile("rb") as reply:
            response = json.loads(reply.readline(1024 * 1024))
        if "error" in response:
            raise ValueError(response["error"])
        if response.get("unsupported"):
            return None
        if (ready := response.get("plan")) is not None:
            _publish_run(ready, products, cwd)
        return int(response["code"])
