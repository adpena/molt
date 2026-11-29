# MOLT_ENV: MOLT_CAPABILITIES=signal.signal,signal.alarm
# MOLT_META: backends=llvm,native platforms=posix
"""A signal reaches a fused generator chain whose body makes no call.

After fusion the consumer's loop runs inside the generator's loops: the
`*iterables` tuple loop unrolls and each range loop is a counted loop. The
generator's back edges keep their polls, so a pending signal is still
serviced there, as CPython checks pending calls on every back edge.
"""

import signal


def chain(*iterables):
    for it in iterables:
        for elem in it:
            yield elem


fired = False


def record(signum, frame):
    global fired
    fired = True


def keyboard(signum, frame):
    raise KeyboardInterrupt


def raising(signum, frame):
    raise ValueError("signal in chain")


def spin_until_fired() -> bool:
    for x in chain(range(10**12), range(10**12)):
        if fired:
            return True
    return False


def sum_forever() -> int:
    total = 0
    for x in chain(range(10**12), range(10**12)):
        total += x
    return total


old = signal.signal(signal.SIGALRM, record)
try:
    signal.alarm(1)
    print("handler in fused chain", spin_until_fired())

    signal.signal(signal.SIGALRM, keyboard)
    signal.alarm(1)
    try:
        sum_forever()
        print("keyboard handler missing")
    except KeyboardInterrupt:
        print("KeyboardInterrupt in fused chain")

    signal.signal(signal.SIGALRM, raising)
    signal.alarm(1)
    try:
        sum_forever()
        print("raising handler missing")
    except ValueError as exc:
        print(type(exc).__name__, exc)
finally:
    signal.alarm(0)
    signal.signal(signal.SIGALRM, old)
