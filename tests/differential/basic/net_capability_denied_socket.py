# MOLT_ENV: MOLT_CAPABILITIES=
# MOLT_META: verified_subset_scope=capability_policy expect_fail=molt expect_fail_reason=requires_network_capability expect_molt_returncode=1 expect_molt_stdout_sha256=e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 expect_molt_error=AttributeError:%20partially%20initialized%20module%20'socket'%20has%20no%20attribute%20'error'%20(most%20likely%20due%20to%20a%20circular%20import)
"""Purpose: differential coverage for net capability denied socket."""

import socket


try:
    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    sock.bind(("127.0.0.1", 0))
    sock.close()
    print("ok")
except Exception as exc:
    print(type(exc).__name__)
