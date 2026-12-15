# MOLT_ENV: MOLT_CAPABILITIES=net,thread.spawn,thread.shared
"""Purpose: differential coverage for httpclient chunked iter upload."""

import http.client
import socket
import threading


ready = threading.Event()
port_holder: list[int] = []
body_seen: list[str] = []
payload = [b"Wiki", b"pedia"]
payload_size = len(b"".join(payload))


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
    chunks: list[bytes] = []
    while True:
        try:
            part = conn.recv(4096)
        except Exception:
            break
        if not part:
            break
        chunks.append(part)
        # The caller supplies Transfer-Encoding without encode_chunked.
        # There is no terminator. Read the complete application payload
        # across packet boundaries before the client and server time out.
        wire = b"".join(chunks)
        boundary = wire.find(b"\r\n\r\n")
        if boundary >= 0 and len(wire) >= boundary + 4 + payload_size:
            break
    data = b"".join(chunks).decode("latin-1")
    parts = data.split("\r\n\r\n", 1)
    if len(parts) == 2:
        body_seen.append(parts[1])
    conn.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK")
    conn.close()
    srv.close()


t = threading.Thread(target=server)
t.start()
if not ready.wait(timeout=5.0):
    raise TimeoutError("listener did not start")

conn = http.client.HTTPConnection("127.0.0.1", port_holder[0], timeout=1.0)
conn.request("POST", "/", body=payload, headers={"Transfer-Encoding": "chunked"})
resp = conn.getresponse()
resp.read()
conn.close()

t.join()

body = body_seen[0].strip().replace("\r\n", "|")
print("body", body)


# Count bytes on the wire, not elements of a sized iterable. Exercise
# automatic framing separately from caller-supplied framing above.
class Capture(http.client.HTTPConnection):
    def send(self, data):
        sent.append(bytes(data))


sent: list[bytes] = []
capture = Capture("localhost")
capture.request("POST", "/", body=[b"abc", b"", b"de"])
print(b"".join(sent))
capture.close()
