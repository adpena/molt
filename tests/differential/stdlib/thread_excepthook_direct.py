"""Purpose: `_thread._excepthook`, which `threading` binds at import (HF-1490).

Without it `threading` imports `traceback`, `re` and `_sre` for its own copy.
"""

import _thread
import io
import sys

Args = _thread._ExceptHookArgs


class Named:
    pass


class BadName:
    @property
    def name(self):
        raise KeyError("k")


class Leave(SystemExit):
    pass


def show(label, call):
    try:
        print(label, call())
    except Exception as error:
        print(label, type(error).__name__, error)


def report(thread, exc=ValueError("v"), stream=True):
    kept = sys.stderr
    text = sys.stderr = io.StringIO() if stream else None
    try:
        _thread._excepthook(Args((type(exc), exc, None, thread)))
    finally:
        sys.stderr = kept
    return text and repr(text.getvalue().replace(str(_thread.get_ident()), "IDENT"))


class Stream:
    """A stream that records its calls and fails at one of them."""

    def __init__(self, fail):
        self.calls = []
        self.fail = fail

    def record(self, call):
        self.calls.append(call)
        if call == self.fail:
            raise OSError(call)

    def write(self, text):
        self.record(text)

    def flush(self):
        self.record("FLUSH")


def failing(fail):
    kept = sys.stderr
    stream = sys.stderr = Stream(fail)
    try:
        _thread._excepthook(Args((ValueError, ValueError("v"), None, named)))
    except OSError as error:
        return error, stream.calls
    finally:
        sys.stderr = kept


named = Named()
named.name = "worker"
print(Args.__module__, Args.__name__, Args.__match_args__, repr(Args.__doc__))
print(Args((1, 2, 3, 4)))
show("short", lambda: Args((1, 2)))
show("not args", lambda: _thread._excepthook((1, 2, 3, 4)))
show("name", lambda: report(named))
show("no name", lambda: report(Named()))
show("no thread", lambda: report(None))
show("bad name", lambda: report(BadName()))
show("exit", lambda: report(named, SystemExit(1)))
show("exit subclass", lambda: report(named, Leave("s")))
show("no stream", lambda: report(None, stream=False))
show("no _stderr", lambda: report(named, stream=False))
named._stderr = None
show("_stderr None", lambda: report(named, stream=False))
for fail in ("Exception in thread ", "worker", ":\n"):
    show("stream fails", lambda: failing(fail))
show("flush fails", lambda: failing("FLUSH")[0])
