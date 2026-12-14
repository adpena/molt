# MOLT_ENV: MOLT_CAPABILITIES=net
"""Purpose: distinguish orderly peer EOF from a locally closed socket."""

import errno
import socket


listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
listener.bind(("127.0.0.1", 0))
listener.listen(1)
client = socket.create_connection(listener.getsockname())
peer, _ = listener.accept()
listener.close()

# A close with unread bytes can reset the connection. Drain the write first.
client.sendall(b"ping")
client.shutdown(socket.SHUT_WR)
received = b""
while chunk := peer.recv(4):
    received += chunk
print(received)
peer.close()
print(client.recv(1))
client.close()
try:
    client.recv(1)
except OSError as exc:
    print(exc.errno == errno.EBADF)
else:
    raise AssertionError("recv succeeded after local close")
