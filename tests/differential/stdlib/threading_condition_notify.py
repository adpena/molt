# MOLT_ENV: MOLT_CAPABILITIES=fs,env,time,random,thread.spawn,thread.shared
"""Purpose: differential coverage for threading condition notify."""

import threading


cond = threading.Condition()
order: list[str] = []


def waiter() -> None:
    with cond:
        cond.wait(timeout=0.5)
        order.append("woke")


t = threading.Thread(target=waiter)
t.start()
with cond:
    cond.notify()

t.join()
print(order)


class NotifyOnRelease:
    def __init__(self) -> None:
        self.lock = threading.Lock()
        self.callback = None

    def acquire(self) -> bool:
        return self.lock.acquire()

    def release(self) -> None:
        self.lock.release()

    def locked(self) -> bool:
        return self.lock.locked()

    def _is_owned(self) -> bool:
        return self.locked()

    def _release_save(self) -> None:
        if self.callback is not None:
            self.callback()
        self.release()

    def _acquire_restore(self, state: None) -> None:
        self.acquire()


lock = NotifyOnRelease()
early = threading.Condition(lock)
lock.callback = early.notify
early.acquire()
try:
    print(early.wait(timeout=0))
    lock.callback = None
    print(early.wait(timeout=0))
finally:
    early.release()
