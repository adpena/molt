# MOLT_META: backends=llvm,native
# MOLT_ENV: MOLT_CAPABILITIES=net,env.read,thread.spawn,thread.shared
"""Purpose: differential coverage for xmlrpc basic."""

from xmlrpc.server import SimpleXMLRPCServer
from xmlrpc.client import ServerProxy
import threading

server = SimpleXMLRPCServer(("127.0.0.1", 0), logRequests=False)
server.register_function(lambda x, y: x + y, "add")
thread = threading.Thread(target=server.serve_forever)
thread.daemon = True
thread.start()

try:
    host, port = server.server_address
    proxy = ServerProxy(f"http://{host}:{port}")
    print(proxy.add(2, 3))
finally:
    server.shutdown()
    thread.join(timeout=5.0)
    server.server_close()
    if thread.is_alive():
        raise TimeoutError("server did not stop after shutdown")
