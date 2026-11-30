# MOLT_ENV: MOLT_CAPABILITIES=thread.spawn,thread.shared
# MOLT_META: backends=jit,llvm,native
"""A compiled literal first reached in another thread behaves as on the main
thread: every thread's evaluation yields an equal object, the one interned
object (call_anatomy.md 4.9; single-threaded cases: literal_cells.py). wasm32
has no threads."""

import threading


def spaced_literal():
    return "two words"


results = []


def worker():
    results.append(spaced_literal())


threads = [threading.Thread(target=worker) for _ in range(8)]
for thread in threads:
    thread.start()
for thread in threads:
    thread.join()
print("threads", len(results), all(value == "two words" for value in results))
print("threads same object", all(value is results[0] for value in results))
