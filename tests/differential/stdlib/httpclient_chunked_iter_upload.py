# MOLT_ENV: MOLT_CAPABILITIES=net,thread.spawn,thread.shared
"""Purpose: differential coverage for httpclient chunked iter upload."""

import http.client
import socket
import threading


ready = threading.Event()
port_holder: list[int] = []
body_seen: list[str] = []


def server() -> None:
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", 0))
    port_holder.append(srv.getsockname()[1])
    srv.listen(1)
    srv.settimeout(5.0)
    ready.set()

    conn, _addr = srv.accept()
    conn.settimeout(1.0)
    # A TCP read may split the final chunk at any byte.
    request = b""
    while not request.endswith(b"\r\n0\r\n\r\n"):
        part = conn.recv(4096)
        if not part:
            raise EOFError("incomplete chunked request")
        request += part
    data = request.decode("latin-1")
    parts = data.split("\r\n\r\n", 1)
    if len(parts) == 2:
        body_seen.append(parts[1])
    conn.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK")
    conn.close()
    srv.close()


def gen() -> list[bytes]:
    return [b"Wiki", b"pedia"]


t = threading.Thread(target=server)
t.start()
if not ready.wait(timeout=5.0):
    raise TimeoutError("listener did not start")

conn = http.client.HTTPConnection("127.0.0.1", port_holder[0], timeout=1.0)
# Let the client frame the iterable. Supplying Transfer-Encoding would
# tell it the caller has already encoded the chunks.
conn.request("POST", "/", body=gen())
resp = conn.getresponse()
resp.read()
conn.close()

t.join()

body = body_seen[0].strip().replace("\r\n", "|")
print("body", body)
