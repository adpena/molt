# MOLT_ENV: MOLT_CAPABILITIES=fs,env,time,random,thread.spawn,thread.shared
"""Purpose: the states of a `_thread` handle that `threading` never reaches (HF-1490).

A handle exists before its thread, takes one thread, refuses a join by its own
thread, and counts as ended after `_set_done`. An exception that leaves the
thread function goes to `sys.unraisablehook`, and SystemExit ends the thread.
"""
# MOLT_META: backends=llvm,native min_py=3.13

import _thread
import sys


def show(label, action):
    try:
        print(label, action())
    except Exception as exc:
        print(label, type(exc).__name__, exc)


handle = _thread._ThreadHandle()
print(handle.ident, handle.is_done())
show("join new", handle.join)
show("done new", handle._set_done)
show("bad function", lambda: _thread.start_joinable_thread(3))
show("bad handle", lambda: _thread.start_joinable_thread(print, 3))


class NoTruth:
    def __bool__(self):
        raise KeyError("daemon")


show("bad daemon", lambda: _thread.start_joinable_thread(3, daemon=NoTruth()))
for ident in (0, True, 2**64 - 1, -1, 2**70):
    show("ident", lambda: _thread._make_thread_handle(ident).ident)
print("count", _thread._count())

gate = _thread.allocate_lock()
gate.acquire()
print(_thread.start_joinable_thread(gate.acquire, handle=handle) is handle)
print(handle.ident > 0, handle.is_done())
show("restart", lambda: _thread.start_joinable_thread(print, handle))
show("timeout", lambda: handle.join(0.01))
print(handle.is_done(), _thread._count())
gate.release()
show("join", lambda: handle.join(-1))
show("join again", handle.join)
print(handle.is_done())

own = _thread._ThreadHandle()
_thread.start_joinable_thread(lambda: show("join own", own.join), own)
own.join()

main = _thread._make_thread_handle(_thread.get_ident())
print(main.ident == _thread._get_main_thread_ident(), main.is_done())
show("join main", main.join)
main._set_done()
show("join main", main.join)
show("bad ident", lambda: _thread._make_thread_handle("a"))
print(_thread._is_main_interpreter(), _thread.daemon_threads_allowed())


def fail():
    raise ValueError("left the thread")


def leave():
    raise SystemExit


def hook(report):
    print(report.err_msg.partition(" at 0x")[0], repr(report.exc_value), report.object)


sys.unraisablehook = hook
_thread.start_joinable_thread(fail).join()
_thread.start_joinable_thread(leave).join()
_thread._shutdown()
