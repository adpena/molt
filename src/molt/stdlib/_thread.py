"""Intrinsic-backed _thread module for Molt.

Low-level thread primitives.  The higher-level ``threading`` module builds on
top of this module.  All behaviour is backed by Rust runtime intrinsics; no
CPython fallback is used.
"""

from __future__ import annotations

from _intrinsics import require_intrinsic as _require_intrinsic
import sys as _sys
from sys import _struct_sequence_type

# ---------------------------------------------------------------------------
# Load intrinsics (require_intrinsic raises RuntimeError if unavailable)
# ---------------------------------------------------------------------------

_lock_new = _require_intrinsic("molt_lock_new")
_lock_acquire = _require_intrinsic("molt_lock_acquire")
_lock_release = _require_intrinsic("molt_lock_release")
_lock_locked = _require_intrinsic("molt_lock_locked")
_lock_drop = _require_intrinsic("molt_lock_drop")
_rlock_new = _require_intrinsic("molt_rlock_new")
_rlock_acquire = _require_intrinsic("molt_rlock_acquire")
_rlock_release = _require_intrinsic("molt_rlock_release")
_rlock_locked = _require_intrinsic("molt_rlock_locked")
_rlock_is_owned = _require_intrinsic("molt_rlock_is_owned")
_rlock_release_save = _require_intrinsic("molt_rlock_release_save")
_rlock_acquire_restore = _require_intrinsic("molt_rlock_acquire_restore")
_rlock_drop = _require_intrinsic("molt_rlock_drop")

_thread_spawn_shared = _require_intrinsic("molt_thread_spawn_shared")
_thread_ident = _require_intrinsic("molt_thread_ident")
_thread_current_ident = _require_intrinsic("molt_thread_current_ident")
_thread_current_native_id = _require_intrinsic("molt_thread_current_native_id")
_thread_registry_active_count = _require_intrinsic("molt_thread_registry_active_count")
_thread_stack_size_get = _require_intrinsic("molt_thread_stack_size_get")
_thread_stack_size_set = _require_intrinsic("molt_thread_stack_size_set")
_signal_set_interrupt = _require_intrinsic("molt_signal_set_interrupt")

# ---------------------------------------------------------------------------
# Constants
# ---------------------------------------------------------------------------

TIMEOUT_MAX: float = _require_intrinsic("molt_thread_timeout_max")()
"""Maximum whole-second timeout for the compiled target's timed-lock API."""

error = RuntimeError
"""The standard _thread.error exception type (alias for RuntimeError)."""


# ---------------------------------------------------------------------------
# __all__
# ---------------------------------------------------------------------------

__all__ = [
    "LockType",
    "RLock",
    "TIMEOUT_MAX",
    "_count",
    "allocate",
    "allocate_lock",
    "error",
    "exit",
    "exit_thread",
    "get_ident",
    "get_native_id",
    "interrupt_main",
    "lock",
    "stack_size",
    "start_new",
    "start_new_thread",
]


# ---------------------------------------------------------------------------
# LockType
# ---------------------------------------------------------------------------


class LockType:
    """Low-level lock object backed by Molt runtime intrinsics."""

    def __init__(self, _lock_new_intrinsic=_lock_new) -> None:
        self._handle: object | None = _lock_new_intrinsic()

    # -- acquire / release / locked -----------------------------------------

    def acquire(
        self,
        blocking: bool = True,
        timeout: float = -1.0,
        _lock_acquire_intrinsic=_lock_acquire,
    ) -> bool:
        """Acquire the lock.

        *blocking* controls whether the call blocks.  *timeout* (seconds) is
        only meaningful when *blocking* is ``True``; a value of ``-1`` means
        wait forever.
        """
        if self._handle is None:
            raise RuntimeError("lock is not initialized")
        return bool(_lock_acquire_intrinsic(self._handle, bool(blocking), timeout))

    def release(self, _lock_release_intrinsic=_lock_release) -> None:
        """Release the lock."""
        if self._handle is None:
            raise RuntimeError("lock is not initialized")
        _lock_release_intrinsic(self._handle)

    def locked(self, _lock_locked_intrinsic=_lock_locked) -> bool:
        """Return whether the lock is currently held."""
        if self._handle is None:
            return False
        return bool(_lock_locked_intrinsic(self._handle))

    # -- context manager protocol -------------------------------------------

    def __enter__(self) -> bool:
        return self.acquire()

    def __exit__(self, _exc_type: object, _exc: object, _tb: object) -> None:
        self.release()

    # -- handle lifecycle ---------------------------------------------------

    def _drop(self, _lock_drop_intrinsic=_lock_drop) -> None:
        handle = getattr(self, "_handle", None)
        if handle is None:
            return
        object.__setattr__(self, "_handle", None)
        _lock_drop_intrinsic(handle)

    def __del__(self) -> None:
        if getattr(self, "_handle", None) is None:
            return
        self._drop()

    # -- repr ---------------------------------------------------------------

    def __repr__(self) -> str:
        status = "locked" if self.locked() else "unlocked"
        return f"<{status} _thread.lock object>"


LockType.__name__ = "lock"
LockType.__qualname__ = "lock"

# Alias: ``_thread.lock`` is the same type as ``_thread.LockType``.
lock = LockType


class RLock:
    """Low-level reentrant lock backed by Molt runtime intrinsics."""

    def __init__(self, _rlock_new_intrinsic=_rlock_new) -> None:
        self._handle: object | None = _rlock_new_intrinsic()

    def acquire(
        self,
        blocking: bool = True,
        timeout: float = -1.0,
        _rlock_acquire_intrinsic=_rlock_acquire,
    ) -> bool:
        if self._handle is None:
            raise RuntimeError("rlock is not initialized")
        return bool(_rlock_acquire_intrinsic(self._handle, bool(blocking), timeout))

    def release(self, _rlock_release_intrinsic=_rlock_release) -> None:
        if self._handle is None:
            raise RuntimeError("rlock is not initialized")
        _rlock_release_intrinsic(self._handle)

    def _is_owned(self, _rlock_is_owned_intrinsic=_rlock_is_owned) -> bool:
        if self._handle is None:
            return False
        return bool(_rlock_is_owned_intrinsic(self._handle))

    if _sys.version_info >= (3, 14):

        def locked(self, _rlock_locked_intrinsic=_rlock_locked) -> bool:
            if self._handle is None:
                return False
            return bool(_rlock_locked_intrinsic(self._handle))

    def _release_save(
        self, _rlock_release_save_intrinsic=_rlock_release_save
    ) -> tuple[int, int]:
        if self._handle is None:
            raise RuntimeError("rlock is not initialized")
        count = int(_rlock_release_save_intrinsic(self._handle))
        return (count, get_ident())

    def _acquire_restore(
        self,
        state: tuple[int, int],
        _rlock_acquire_restore_intrinsic=_rlock_acquire_restore,
    ) -> None:
        if self._handle is None:
            raise RuntimeError("rlock is not initialized")
        if not isinstance(state, tuple) or len(state) != 2:
            raise TypeError("internal lock state must be a 2-tuple")
        _rlock_acquire_restore_intrinsic(self._handle, int(state[0]))

    def __enter__(self) -> bool:
        return self.acquire()

    def __exit__(self, _exc_type: object, _exc: object, _tb: object) -> bool:
        self.release()
        return False

    def _drop(self, _rlock_drop_intrinsic=_rlock_drop) -> None:
        handle = getattr(self, "_handle", None)
        if handle is None:
            return
        object.__setattr__(self, "_handle", None)
        _rlock_drop_intrinsic(handle)

    def __del__(self) -> None:
        if getattr(self, "_handle", None) is None:
            return
        self._drop()


# ---------------------------------------------------------------------------
# Module-level functions
# ---------------------------------------------------------------------------


def allocate_lock() -> LockType:
    """Allocate a new lock object.  Equivalent to ``_thread.allocate_lock()``."""
    return LockType()


# Alias used by some CPython internals.
allocate = allocate_lock



def start_new_thread(
    function: object,
    args: tuple[object, ...] = (),
    kwargs: dict[str, object] | None = None,
    _thread_spawn_shared_intrinsic=_thread_spawn_shared,
    _thread_ident_intrinsic=_thread_ident,
) -> int:
    """Start a new thread and return its identifier.

    The thread executes *function(*args, **kwargs)*.  The return value is the
    thread identity (an integer).
    """
    if not callable(function):
        raise TypeError("first arg must be callable")
    if not isinstance(args, tuple):
        raise TypeError("2nd arg must be a tuple")
    if kwargs is not None and not isinstance(kwargs, dict):
        raise TypeError("3rd arg must be a dict")
    if kwargs is None:
        kwargs = {}
    handle = _thread_spawn_shared_intrinsic(function, args, kwargs)
    ident = _thread_ident_intrinsic(handle)
    if ident is None:
        raise RuntimeError("thread started without publishing an identity")
    return int(ident)


# Aliases matching CPython's _thread module.
start_new = start_new_thread


def exit() -> None:
    """Raise ``SystemExit`` to exit the current thread."""
    raise SystemExit


# Alias matching CPython's _thread module.
exit_thread = exit


def get_ident(_thread_current_ident_intrinsic=_thread_current_ident) -> int:
    """Return the thread identifier of the current thread."""
    return int(_thread_current_ident_intrinsic())


def get_native_id(_thread_current_native_id_intrinsic=_thread_current_native_id) -> int:
    """Return the native integral thread ID of the current thread."""
    return int(_thread_current_native_id_intrinsic())


def _count(
    _thread_registry_active_count_intrinsic=_thread_registry_active_count,
) -> int:
    """Return the number of live threads that Python started, without the main one."""
    return _thread_registry_active_count_intrinsic()


def stack_size(
    size: int = 0,
    _thread_stack_size_get_intrinsic=_thread_stack_size_get,
    _thread_stack_size_set_intrinsic=_thread_stack_size_set,
) -> int:
    """Get or set the thread stack size (in bytes).

    With no argument (or *size* == 0), return the current stack size.
    Otherwise, set the stack size for newly created threads and return the
    previous value.
    """
    if not isinstance(size, int):
        raise TypeError(
            f"'{type(size).__name__}' object cannot be interpreted as an integer"
        )
    if size == 0:
        return int(_thread_stack_size_get_intrinsic())
    return int(_thread_stack_size_set_intrinsic(size))


def interrupt_main(
    signum: int = 2, _signal_set_interrupt_intrinsic=_signal_set_interrupt
) -> None:
    """Simulate the effect of a signal arriving in the main thread.

    The default *signum* is ``SIGINT`` (2). No OS signal is raised; a signal
    not handled by Python (``SIG_DFL`` or ``SIG_IGN``) is ignored.
    """
    _signal_set_interrupt_intrinsic(int(signum))


# ---------------------------------------------------------------------------
# The report of an exception that leaves ``threading.Thread.run``
# ---------------------------------------------------------------------------

_thread_excepthook = _require_intrinsic("molt_thread_excepthook")

_ExceptHookArgs = _struct_sequence_type(
    "_ExceptHookArgs",
    ("exc_type", "exc_value", "exc_traceback", "thread"),
    module="_thread",
    static_origin=False,
    docs=("Exception type", "Exception value", "Exception traceback", "Thread"),
    doc=(
        "ExceptHookArgs\n\n"
        "Type used to pass arguments to threading.excepthook."
    ),
)


def _excepthook(
    args, /, *, _args_type=_ExceptHookArgs, _report=_thread_excepthook
) -> None:
    """Handle uncaught Thread.run() exception."""
    if type(args) is not _args_type:
        raise TypeError("_thread.excepthook argument type must be ExceptHookArgs")
    _report(*args)


# ---------------------------------------------------------------------------
# Thread-local data
# ---------------------------------------------------------------------------

_local_new = _require_intrinsic("molt_local_new")
_local_get_dict = _require_intrinsic("molt_local_get_dict")
_local_forget_dict = _require_intrinsic("molt_local_forget_dict")
_local_get_attr = _require_intrinsic("molt_local_get_attr")
_local_set_attr = _require_intrinsic("molt_local_set_attr")
_local_del_attr = _require_intrinsic("molt_local_del_attr")
_local_drop = _require_intrinsic("molt_local_drop")


class _LocalData:
    """The dictionaries of one ``_local`` and the arguments of its ``__init__``."""

    __slots__ = ("handle", "args", "kwargs")

    def __init__(self, args, kwargs, _new=_local_new) -> None:
        self.handle = _new()
        self.args = args
        self.kwargs = kwargs

    def _drop(self, _local_drop_intrinsic=_local_drop) -> None:
        handle = getattr(self, "handle", None)
        if handle is None:
            return
        object.__setattr__(self, "handle", None)
        _local_drop_intrinsic(handle)

    def __del__(self) -> None:
        if getattr(self, "handle", None) is None:
            return
        self._drop()


def _local_dict(
    local,
    _get_field=object.__getattribute__,
    _get=_local_get_dict,
    _forget=_local_forget_dict,
):
    """The dictionary of this thread. The first use in a thread runs ``__init__``."""
    data = _get_field(local, "_molt_local_data")
    found = _get(data.handle, False)
    if found is None:
        found = _get(data.handle, True)
        try:
            type(local).__init__(local, *data.args, **data.kwargs)
        except BaseException:
            _forget(data.handle)
            raise
    return found


class _local:
    """Thread-local data"""

    __slots__ = ("_molt_local_data", "__weakref__")

    def __new__(
        cls,
        /,
        *args,
        _molt_data=_LocalData,
        _molt_get=_local_get_dict,
        **kwargs,
    ):
        if (args or kwargs) and cls.__init__ is object.__init__:
            raise TypeError("Initialization arguments are not supported")
        self = object.__new__(cls)
        data = _molt_data(args, kwargs)
        # The call of the class runs ``__init__`` for the thread that makes it.
        _molt_get(data.handle, True)
        object.__setattr__(self, "_molt_local_data", data)
        return self

    def __getattribute__(self, name, /, *, _dict=_local_dict, _get=_local_get_attr):
        found = _dict(self)
        if name == "__dict__":
            return found
        return _get(self, name, found, _local)

    def __setattr__(
        self, name, value, /, *, _dict=_local_dict, _set=_local_set_attr
    ) -> None:
        _set(self, name, value, _dict(self), _local)

    def __delattr__(self, name, /, *, _dict=_local_dict, _del=_local_del_attr) -> None:
        _del(self, name, _dict(self), _local)


# ---------------------------------------------------------------------------
# Joinable threads: the interface that ``threading`` reads
# ---------------------------------------------------------------------------

if _sys.version_info >= (3, 13):
    _thread_handle_new = _require_intrinsic("molt_thread_handle_new")
    _thread_handle_start = _require_intrinsic("molt_thread_handle_start")
    _thread_handle_set_done = _require_intrinsic("molt_thread_handle_set_done")
    _thread_is_alive = _require_intrinsic("molt_thread_is_alive")
    _thread_join = _require_intrinsic("molt_thread_join")
    _thread_shutdown = _require_intrinsic("molt_thread_shutdown")
    _thread_main_ident = _require_intrinsic("molt_thread_main_ident")

    class _ThreadHandle:
        """The identity and the end of one thread, which can start later."""

        __slots__ = ("_handle",)

        def __init__(self, *_args, _new=_thread_handle_new, **_kwargs) -> None:
            self._handle = _new(None)

        @property
        def ident(self, _ident=_thread_ident) -> int:
            return _ident(self._handle)

        def join(self, timeout=None, /, *, _join=_thread_join) -> None:
            _join(self._handle, timeout)

        def is_done(self, *, _alive=_thread_is_alive) -> bool:
            return not _alive(self._handle)

        def _set_done(self, *, _set=_thread_handle_set_done) -> None:
            _set(self._handle)

        def __repr__(self) -> str:
            return f"<_thread._ThreadHandle object: ident={self.ident}>"

    def start_joinable_thread(
        function, handle=None, daemon=True, *, _start=_thread_handle_start
    ) -> _ThreadHandle:
        """Start a thread that runs *function* and return its handle."""
        daemon = bool(daemon)
        if not callable(function):
            raise TypeError("thread function must be callable")
        if handle is None:
            handle = _ThreadHandle()
        elif type(handle) is not _ThreadHandle:
            raise TypeError("'handle' must be a _ThreadHandle")
        _start(handle._handle, function, daemon)
        return handle

    def _make_thread_handle(ident, /, *, _new=_thread_handle_new) -> _ThreadHandle:
        if not isinstance(ident, int):
            raise TypeError("ident must be an integer")
        handle = _ThreadHandle()
        handle._handle = _new(ident)
        return handle

    def _get_main_thread_ident(*, _ident=_thread_main_ident) -> int:
        return _ident()

    def _is_main_interpreter() -> bool:
        return True

    def daemon_threads_allowed() -> bool:
        return True

    def _shutdown(*, _join_all=_thread_shutdown) -> None:
        _join_all()


# ---------------------------------------------------------------------------
# Namespace cleanup — remove names that are not part of CPython's _thread API.
# ---------------------------------------------------------------------------
for _name in (
    "_lock_new",
    "_lock_acquire",
    "_lock_release",
    "_lock_locked",
    "_lock_drop",
    "_rlock_new",
    "_rlock_acquire",
    "_rlock_release",
    "_rlock_locked",
    "_rlock_is_owned",
    "_rlock_release_save",
    "_rlock_acquire_restore",
    "_rlock_drop",
    "_thread_spawn_shared",
    "_thread_ident",
    "_thread_current_ident",
    "_thread_current_native_id",
    "_thread_registry_active_count",
    "_thread_stack_size_get",
    "_thread_stack_size_set",
    "_thread_handle_new",
    "_thread_handle_start",
    "_thread_handle_set_done",
    "_thread_is_alive",
    "_thread_join",
    "_thread_shutdown",
    "_thread_main_ident",
    "_signal_set_interrupt",
    "_thread_excepthook",
    "_struct_sequence_type",
    "_local_new",
    "_local_get_dict",
    "_local_forget_dict",
    "_local_get_attr",
    "_local_set_attr",
    "_local_del_attr",
    "_local_drop",
    "_local_dict",
    "_LocalData",
):
    globals().pop(_name, None)

globals().pop("_require_intrinsic", None)
globals().pop("_sys", None)
