"""Integration tests for the backend daemon sequential request handling.

These tests verify that the daemon can process multiple consecutive requests
without stalling.  The original bug report described the daemon hanging when
benchmarks sent several compile requests in sequence.

The tests start a real daemon subprocess, exercise the socket protocol with
sequential requests, and assert that every request completes within a tight
per-request deadline.  A single stall would cause the test to timeout and
surface as a clear regression.
"""

from __future__ import annotations

import json
import socket
import subprocess
import tempfile
import time
from collections.abc import Iterator
from pathlib import Path

import pytest
from molt.backend_protocol import BACKEND_DAEMON_PROTOCOL_VERSION
from molt.backend_daemon_paths import _short_backend_daemon_socket_dir
from molt.cli.syntax_facts import SyntaxFactsProducer

from tests.cli.process_guard import cli_test_popen_kwargs, close_cli_test_process_group


ROOT = Path(__file__).resolve().parents[2]

# How long to wait for a single request round-trip before declaring a stall.
_REQUEST_TIMEOUT_S = 15.0

# How long to wait for the daemon to become ready after spawn.
_STARTUP_TIMEOUT_S = 10.0


def _send_request(
    sock: socket.socket,
    payload: dict,
) -> dict | None:
    """Send a newline-framed JSON request and read the response."""
    data = json.dumps(payload, separators=(",", ":")).encode() + b"\n"
    sock.sendall(data)
    raw = bytearray()
    view = bytearray(65536)
    mv = memoryview(view)
    while True:
        n = sock.recv_into(mv)
        if n == 0:
            break
        raw.extend(mv[:n])
        if b"\n" in raw:
            raw = raw.partition(b"\n")[0]
            break
    if not raw:
        return None
    return json.loads(raw)


def _ping_daemon(socket_path: Path, *, timeout: float) -> bool:
    """Return True if the daemon replies to a ping within *timeout* seconds."""
    try:
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
            sock.settimeout(timeout)
            sock.connect(str(socket_path))
            resp = _send_request(
                sock,
                {"version": BACKEND_DAEMON_PROTOCOL_VERSION, "ping": True},
            )
            return resp is not None and bool(resp.get("ok")) and bool(resp.get("pong"))
    except OSError:
        return False


@pytest.fixture()
def daemon_socket(
    tmp_path: Path, host_syntax_facts: SyntaxFactsProducer
) -> Iterator[Path]:
    """Start a fresh daemon from the native compiler admitted for this session."""
    root = _short_backend_daemon_socket_dir(tmp_path)
    root.mkdir(parents=True, exist_ok=True)
    log_path = tmp_path / "daemon.log"
    with tempfile.TemporaryDirectory(dir=root) as directory:
        socket_path = Path(directory) / "daemon.sock"
        with log_path.open("wb") as log_file:
            proc = subprocess.Popen(
                [
                    str(host_syntax_facts.binary),
                    "--daemon",
                    "--socket",
                    str(socket_path),
                ],
                cwd=ROOT,
                stdout=log_file,
                stderr=subprocess.STDOUT,
                text=True,
                **cli_test_popen_kwargs(),
            )
        try:
            deadline = time.monotonic() + _STARTUP_TIMEOUT_S
            while proc.poll() is None and time.monotonic() < deadline:
                if _ping_daemon(socket_path, timeout=1.0):
                    yield socket_path
                    return
                time.sleep(0.05)
            log = log_path.read_text(errors="replace", encoding="utf-8")
            pytest.fail(
                f"Daemon failed to start (exit={proc.poll()}). Log tail:\n{log[-1000:]}"
            )
        finally:
            close_cli_test_process_group(proc)


class TestDaemonSequentialRequests:
    """Verify that the daemon handles consecutive requests without stalling."""

    def test_ten_sequential_pings(self, daemon_socket: Path) -> None:
        """Ten pings in series must all succeed within the per-request deadline."""
        for i in range(10):
            ok = _ping_daemon(daemon_socket, timeout=_REQUEST_TIMEOUT_S)
            assert ok, f"Ping {i + 1}/10 timed out or failed — daemon stalled"

    def test_sequential_pings_on_same_connection(self, daemon_socket: Path) -> None:
        """The daemon must handle multiple requests on a single persistent connection."""
        payload = {"version": BACKEND_DAEMON_PROTOCOL_VERSION, "ping": True}
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
            sock.settimeout(_REQUEST_TIMEOUT_S)
            sock.connect(str(daemon_socket))
            for i in range(5):
                resp = _send_request(sock, payload)
                assert resp is not None, f"Request {i + 1}/5 got no response"
                assert resp.get("ok"), f"Request {i + 1}/5 reported not ok: {resp}"
                assert resp.get("pong"), f"Request {i + 1}/5 not a pong: {resp}"

    def test_probe_cache_miss_returns_needs_ir(self, daemon_socket: Path) -> None:
        """A probe-cache-only request with no IR must return needs_ir=True, not stall."""
        payload = {
            "version": BACKEND_DAEMON_PROTOCOL_VERSION,
            "jobs": [
                {
                    "id": "probe0",
                    "output": "/tmp/molt-test-probe.o",
                    "cache_key": "non-existent-key-" + str(time.time()),
                    "skip_module_output_if_synced": False,
                    "skip_function_output_if_synced": False,
                    "source": {"kind": "probe", "function_digests": "ab" * 32},
                }
            ],
        }
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
            sock.settimeout(_REQUEST_TIMEOUT_S)
            sock.connect(str(daemon_socket))
            resp = _send_request(sock, payload)

        assert resp is not None, "Daemon returned no response to probe request"
        assert resp.get("ok"), f"Probe request failed: {resp}"
        jobs = resp.get("jobs", [])
        assert jobs, "Response has no jobs"
        assert jobs[0].get("needs_ir"), "Cache miss probe must set needs_ir=True"
        # A cold store lacks the one named body (protocol 4).
        assert jobs[0].get("missing_functions") == [0]
        assert not jobs[0].get("cached"), "Cache miss probe must not set cached=True"

    def test_five_sequential_probe_requests_no_stall(self, daemon_socket: Path) -> None:
        """Five back-to-back probe requests on separate connections must not stall.

        This is the regression test for the original bug: the daemon stalled
        when benchmarks sent several compile requests sequentially.
        """
        for i in range(5):
            payload = {
                "version": BACKEND_DAEMON_PROTOCOL_VERSION,
                "jobs": [
                    {
                        "id": f"probe{i}",
                        "output": f"/tmp/molt-test-probe-{i}.o",
                        "cache_key": f"non-existent-key-{i}-{time.time()}",
                        "skip_module_output_if_synced": False,
                        "skip_function_output_if_synced": False,
                        "source": {"kind": "probe", "function_digests": ""},
                    }
                ],
            }
            try:
                with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
                    sock.settimeout(_REQUEST_TIMEOUT_S)
                    sock.connect(str(daemon_socket))
                    resp = _send_request(sock, payload)
            except OSError as exc:
                pytest.fail(
                    f"Request {i + 1}/5 raised OSError (daemon stalled?): {exc}"
                )

            assert resp is not None, (
                f"Request {i + 1}/5 got no response (daemon stalled?)"
            )
            assert resp.get("ok"), f"Request {i + 1}/5 failed: {resp}"

    def test_health_reported_in_ping_response(self, daemon_socket: Path) -> None:
        """Daemon health stats must be present in ping responses."""
        payload = {
            "version": BACKEND_DAEMON_PROTOCOL_VERSION,
            "ping": True,
            "include_health": True,
        }
        try:
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
                sock.settimeout(_REQUEST_TIMEOUT_S)
                sock.connect(str(daemon_socket))
                resp = _send_request(sock, payload)
        except OSError as exc:
            pytest.fail(f"Health ping failed: {exc}")

        assert resp is not None
        assert resp.get("ok")
        assert resp.get("pong")
        health = resp.get("health")
        assert isinstance(health, dict), f"Expected health dict, got: {health!r}"
        assert health.get("protocol_version") == BACKEND_DAEMON_PROTOCOL_VERSION
        assert isinstance(health.get("requests_total"), int)

    def test_invalid_version_returns_error(self, daemon_socket: Path) -> None:
        """A work request of another protocol version gets an error, not a hang;
        a ping of any version gets this daemon's health, which names its own
        protocol version (invariant I6, HF-998: a client of another compiler
        generation must be able to see and retire the daemon)."""
        responses = []
        for payload in (
            {"version": 999, "include_health": True},
            {"version": 999, "ping": True},
        ):
            try:
                with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
                    sock.settimeout(_REQUEST_TIMEOUT_S)
                    sock.connect(str(daemon_socket))
                    responses.append(_send_request(sock, payload))
            except OSError as exc:
                pytest.fail(f"Version-mismatch request raised OSError: {exc}")
        work, ping = responses

        assert work is not None
        assert not work.get("ok")
        assert "unsupported protocol version 999" in work.get("error", "")
        assert ping is not None
        assert ping.get("ok") and ping.get("pong")
        assert ping["health"]["protocol_version"] == BACKEND_DAEMON_PROTOCOL_VERSION
        assert ping["health"]["protocol_version"] != 999

    def test_daemon_processes_after_closed_probe_connection(
        self, daemon_socket: Path
    ) -> None:
        """Daemon must be responsive after a client closes a probe connection mid-protocol.

        In the probe-then-compile pattern the client opens a connection for the
        probe, and closes it (without sending the full request) when the cache
        hits.  The daemon must not get stuck waiting for the next read after
        that EOF and must serve the next connection normally.
        """
        # Open a connection, send a probe request, read the response, then
        # close WITHOUT sending a follow-up — simulates a cache-hit path.
        probe_payload = {
            "version": BACKEND_DAEMON_PROTOCOL_VERSION,
            "jobs": [
                {
                    "id": "probe-close",
                    "output": "/tmp/molt-test-probe-close.o",
                    "cache_key": f"non-existent-{time.time()}",
                    "skip_module_output_if_synced": False,
                    "skip_function_output_if_synced": False,
                    "source": {"kind": "probe", "function_digests": "ab" * 32},
                }
            ],
        }
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
            sock.settimeout(_REQUEST_TIMEOUT_S)
            sock.connect(str(daemon_socket))
            _send_request(sock, probe_payload)
            # Deliberately close without a follow-up — simulates probe cache-hit.

        # The daemon must now answer a normal ping promptly.
        ok = _ping_daemon(daemon_socket, timeout=_REQUEST_TIMEOUT_S)
        assert ok, (
            "Daemon became unresponsive after a probe connection was closed early"
        )
