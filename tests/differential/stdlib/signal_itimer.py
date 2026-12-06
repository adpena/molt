# MOLT_ENV: MOLT_CAPABILITIES=signal.signal,signal.alarm
# MOLT_META: backends=llvm,native platforms=posix
"""Purpose: differential coverage for signal.setitimer and signal.getitimer.

CPython's signalmodule.c converts `which` as a C int and the seconds as
`_PyTime` values rounded toward +inf, reads timers back as float pairs, and
raises ItimerError (an OSError; named `itimer_error` before 3.13) from errno
(HF-1053). The `_PyTime` protocol and messages change in 3.13, 3.14 and 3.15.
"""

import signal
import threading
import time

print("constants", signal.ITIMER_REAL, signal.ITIMER_VIRTUAL, signal.ITIMER_PROF)

error = signal.ItimerError
print(
    "itimer-error",
    error.__name__,
    error.__qualname__,
    error.__module__,
    issubclass(error, OSError),
    repr(error),
)

for which in (signal.ITIMER_REAL, signal.ITIMER_VIRTUAL, signal.ITIMER_PROF):
    print("idle", which, signal.getitimer(which))

# Arm a long timer, read the interval back, then disarm it. The remaining
# value varies with time, so print only its range.
print("arm", signal.setitimer(signal.ITIMER_REAL, 30, 0.5))
value, interval = signal.getitimer(signal.ITIMER_REAL)
print("armed", 0.0 < value <= 30.0, interval)
previous = signal.setitimer(signal.ITIMER_REAL, 0)
print("disarm", 0.0 < previous[0] <= 30.0, previous[1])
print("disarmed", signal.getitimer(signal.ITIMER_REAL))

# Sub-microsecond intervals round up to one microsecond.
signal.setitimer(signal.ITIMER_VIRTUAL, 100, 1e-9)
print("ceiling", signal.setitimer(signal.ITIMER_VIRTUAL, 0)[1])


def show(label, call, *args):
    try:
        result = call(*args)
    except Exception as exc:
        print(label, type(exc).__name__, exc, getattr(exc, "errno", None))
    else:
        print(label, "ok", result)


show("bad-which", signal.setitimer, 99, 1.0)
show("bad-which-get", signal.getitimer, 99)
show("negative", signal.setitimer, signal.ITIMER_REAL, -1.0)
show("nan", signal.setitimer, signal.ITIMER_REAL, float("nan"))
show("str-seconds", signal.setitimer, signal.ITIMER_REAL, "1")
show("float-overflow", signal.setitimer, signal.ITIMER_REAL, 1e300)
show("int-overflow", signal.setitimer, signal.ITIMER_REAL, 10**30)
show("str-which", signal.setitimer, "0", 1.0)
show("float-which", signal.setitimer, 1.5, 1.0)
show("big-which", signal.setitimer, 2**40, 1.0)
show("bad-interval", signal.setitimer, signal.ITIMER_REAL, 0, "x")

try:
    signal.getitimer(99)
except signal.ItimerError as exc:
    print("caught", type(exc) is error, exc.errno, exc.strerror)

class FloatOnly:
    def __float__(self):
        return 0.0


class IndexOnly:
    def __index__(self):
        return 0


# The `_PyTime` argument protocol and its messages differ by release: 3.15
# reads __index__ first and then accepts __float__.
show("float-only", signal.setitimer, signal.ITIMER_REAL, FloatOnly())
show("index-only", signal.setitimer, signal.ITIMER_REAL, IndexOnly())
show("none-seconds", signal.setitimer, signal.ITIMER_REAL, None)

# time.sleep and lock timeouts share the conversion (with timeout rounding).
for value in ("1", 1e300, 10**30, -1, float("nan"), FloatOnly(), IndexOnly()):
    show("sleep", time.sleep, value)

lock = threading.Lock()
for value in ("1", 1e300, 10**30, FloatOnly()):
    show("lock-timeout", lock.acquire, True, value)
    if lock.locked():
        lock.release()

# A real timer delivers SIGALRM to the handler.
fired = []
signal.signal(signal.SIGALRM, lambda signum, frame: fired.append(signum))
signal.setitimer(signal.ITIMER_REAL, 0.01)
deadline = time.monotonic() + 5.0
while not fired and time.monotonic() < deadline:
    pass
print("fired", fired == [signal.SIGALRM], signal.getitimer(signal.ITIMER_REAL))
