# MOLT_ENV: MOLT_CAPABILITIES=
# MOLT_META: expect_fail=molt expect_fail_reason=open_finding finding=HF-1336 expect_molt_returncode=1 expect_molt_stdout_sha256=e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 expect_molt_error=at%20<module>%20in%20_socket.py%0AAttributeError:%20partially%20initialized%20module%20'socket'%20has%20no%20attribute%20'error'%20(most%20likely%20due%20to%20a%20circular%20import)
"""Purpose: differential coverage for net capability denied socket."""

import socket


try:
    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    sock.bind(("127.0.0.1", 0))
    sock.close()
    print("ok")
except Exception as exc:
    print(type(exc).__name__)
