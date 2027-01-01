# MOLT_META: expect_fail=molt expect_fail_reason=open_finding finding=HF-1336 expect_molt_returncode=1 expect_molt_stdout_sha256=e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 expect_molt_error=at%20<module>%20in%20_socket.py%0AAttributeError:%20partially%20initialized%20module%20'socket'%20has%20no%20attribute%20'error'%20(most%20likely%20due%20to%20a%20circular%20import)
# MOLT_ENV: MOLT_CAPABILITIES=fs,env,time,random,net.socket
"""Purpose: differential coverage for capability-gated I/O + network errors."""

import socket


def show(label: str, thunk) -> None:
    try:
        result = thunk()
        print(label, "ok", result)
    except Exception as exc:
        print(label, type(exc).__name__, exc)


def read_self() -> int:
    with open(__file__, "r", encoding="utf-8") as handle:
        return len(handle.readline())


def create_socket() -> str:
    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    sock.close()
    return "closed"


show("open", read_self)
show("socket", create_socket)
