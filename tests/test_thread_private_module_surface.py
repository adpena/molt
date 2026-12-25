from __future__ import annotations

import sys
from pathlib import Path

from tests.surface_process_guard import run_surface_test_process


REPO_ROOT = Path(__file__).resolve().parents[1]
STDLIB_ROOT = REPO_ROOT / "src" / "molt" / "stdlib"

_PROBE = f"""
import _thread as _host_thread
import importlib.util
import sys
import types
from tests.stdlib_intrinsic_registry import install_registry


class _State:
    next_lock = 0
    locks = {{}}
    rlocks = {{}}
    next_thread = 100
    stack_size = 0


def _lock_new():
    _State.next_lock += 1
    handle = _State.next_lock
    _State.locks[handle] = False
    return handle


def _lock_acquire(handle, blocking, timeout):
    probe = _host_thread.allocate_lock()
    if probe.acquire(blocking, timeout):
        probe.release()
    _State.locks[handle] = True
    return True


def _lock_release(handle):
    _State.locks[handle] = False


def _lock_locked(handle):
    return _State.locks[handle]


def _lock_drop(handle):
    _State.locks.pop(handle, None)


def _rlock_new():
    _State.next_lock += 1
    handle = _State.next_lock
    _State.rlocks[handle] = 0
    return handle


def _rlock_acquire(handle, blocking, timeout):
    probe = _host_thread.RLock()
    if probe.acquire(blocking, timeout):
        probe.release()
    _State.rlocks[handle] += 1
    return True


def _rlock_release(handle):
    if _State.rlocks[handle] == 0:
        raise RuntimeError("cannot release un-acquired lock")
    _State.rlocks[handle] -= 1


def _rlock_release_save(handle):
    count = _State.rlocks[handle]
    _State.rlocks[handle] = 0
    return count


def _rlock_acquire_restore(handle, count):
    _State.rlocks[handle] = count


def _rlock_drop(handle):
    _State.rlocks.pop(handle, None)


def _thread_spawn_shared(fn, args, kwargs):
    _State.next_thread += 1
    fn(*args, **kwargs)
    return _State.next_thread


def _thread_stack_size_set(size):
    _State.stack_size = size
    return size


install_registry({{
    "molt_thread_timeout_max": lambda: _host_thread.TIMEOUT_MAX,
    "molt_lock_new": _lock_new,
    "molt_lock_acquire": _lock_acquire,
    "molt_lock_release": _lock_release,
    "molt_lock_locked": _lock_locked,
    "molt_lock_drop": _lock_drop,
    "molt_rlock_new": _rlock_new,
    "molt_rlock_acquire": _rlock_acquire,
    "molt_rlock_release": _rlock_release,
    "molt_rlock_locked": lambda handle: _State.rlocks[handle] > 0,
    "molt_rlock_is_owned": lambda handle: _State.rlocks[handle] > 0,
    "molt_rlock_release_save": _rlock_release_save,
    "molt_rlock_acquire_restore": _rlock_acquire_restore,
    "molt_rlock_drop": _rlock_drop,
    "molt_thread_spawn_shared": _thread_spawn_shared,
    "molt_thread_ident": lambda handle: handle,
    "molt_thread_current_ident": lambda: 1,
    "molt_thread_current_native_id": lambda: 11,
    "molt_thread_registry_active_count": lambda: 0,
    "molt_thread_excepthook": lambda *fields: None,
    "molt_thread_handle_new": lambda ident: None,
    "molt_thread_handle_start": lambda handle, function, daemon: None,
    "molt_thread_handle_set_done": lambda handle: None,
    "molt_thread_is_alive": lambda handle: True,
    "molt_thread_join": lambda handle, timeout: None,
    "molt_thread_shutdown": lambda: None,
    "molt_thread_main_ident": lambda: 1,
    "molt_thread_stack_size_get": lambda: _State.stack_size,
    "molt_thread_stack_size_set": _thread_stack_size_set,
    "molt_signal_set_interrupt": lambda signum: None,
    "molt_local_new": lambda: {{}},
    "molt_local_get_dict": lambda handle, create: handle,
    "molt_local_forget_dict": lambda handle: None,
    "molt_local_get_attr": lambda local, name, found, base: found[name],
    "molt_local_set_attr": lambda local, name, value, found, base: None,
    "molt_local_del_attr": lambda local, name, found, base: None,
    "molt_local_drop": lambda handle: None,
}})


# Molt's `sys` publishes this constructor of native record types.
sys._struct_sequence_type = lambda name, fields, **_details: types.new_class(name)


def _load_module(name, path_text):
    spec = importlib.util.spec_from_file_location(name, path_text)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


_private = _load_module("_molt_private_thread", {str(STDLIB_ROOT / "_thread.py")!r})

rows = [
    (name, type(getattr(_private, name)).__name__, bool(callable(getattr(_private, name))))
    for name in sorted(dir(_private))
    if not name.startswith("_") and name != "annotations"
]
for name, type_name, is_callable in rows:
    print(f"ROW|{{name}}|{{type_name}}|{{is_callable}}")

box = []
lock = _private.allocate_lock()
lock.acquire()
lock.release()
context_lock = _private.allocate_lock()
lock_context_value = context_lock.__enter__()
context_lock.__exit__(None, None, None)
rlock = _private.RLock()
rlock.acquire()
rlock.acquire()
saved = rlock._release_save()
rlock._acquire_restore(saved)
rlock.release()
rlock.release()
context_rlock = _private.RLock()
rlock_context_value = context_rlock.__enter__()
context_rlock.__exit__(None, None, None)


def _captured_error(call):
    try:
        call()
    except Exception as exc:
        return (type(exc).__name__, str(exc))
    return None


def _acquire_errors(candidate):
    return [
        _captured_error(lambda: candidate.acquire(timeout=None)),
        _captured_error(lambda: candidate.acquire(False, 0)),
        _captured_error(lambda: candidate.acquire(timeout=-2)),
        _captured_error(candidate.release),
    ]


# The fake lock forwards to the host lock, whose texts change with the host version.
rlock_errors = _acquire_errors(rlock)
thread_id = _private.start_new_thread(lambda bucket, value: bucket.append(value), (box, "ok"))
checks = {{
    "behavior": (
        type(lock).__name__ == "lock"
        and lock.locked() is False
        and lock_context_value is True
        and rlock_context_value is True
        and saved == (2, 1)
        and rlock._is_owned() is False
        and thread_id == 101
        and box == ["ok"]
        and _private.get_ident() == 1
        and _private.get_native_id() == 11
        and _private.stack_size() == 0
        and _private.stack_size(4096) == 4096
    ),
    "rlock_errors": rlock_errors
    == _acquire_errors(_host_thread.RLock()),
    "rlock_locked_gated": hasattr(_private.RLock, "locked")
    == (sys.version_info >= (3, 14)),
    "private_handles_hidden": (
        "_lock_new" not in _private.__dict__
        and "_lock_acquire" not in _private.__dict__
        and "_lock_release" not in _private.__dict__
        and "_lock_locked" not in _private.__dict__
        and "_lock_drop" not in _private.__dict__
        and "_rlock_new" not in _private.__dict__
        and "_rlock_acquire" not in _private.__dict__
        and "_rlock_release" not in _private.__dict__
        and "_rlock_locked" not in _private.__dict__
        and "_rlock_is_owned" not in _private.__dict__
        and "_rlock_release_save" not in _private.__dict__
        and "_rlock_acquire_restore" not in _private.__dict__
        and "_rlock_drop" not in _private.__dict__
        and "_thread_spawn_shared" not in _private.__dict__
        and "_thread_ident" not in _private.__dict__
        and "_thread_current_ident" not in _private.__dict__
        and "_thread_current_native_id" not in _private.__dict__
        and "_thread_registry_active_count" not in _private.__dict__
        and "_thread_stack_size_get" not in _private.__dict__
        and "_thread_stack_size_set" not in _private.__dict__
        and "_signal_set_interrupt" not in _private.__dict__
        and "_thread_excepthook" not in _private.__dict__
        and "_struct_sequence_type" not in _private.__dict__
    ),
}}
for key in sorted(checks):
    print(f"CHECK|{{key}}|{{checks[key]}}")
"""


def _run_probe() -> tuple[list[tuple[str, str, str]], dict[str, str]]:
    proc = run_surface_test_process(
        [sys.executable, "-c", _PROBE],
        cwd=REPO_ROOT,
        text=True,
        capture_output=True,
        check=True,
    )
    rows: list[tuple[str, str, str]] = []
    checks: dict[str, str] = {}
    for line in proc.stdout.splitlines():
        prefix, *rest = line.split("|")
        if prefix == "ROW":
            rows.append((rest[0], rest[1], rest[2]))
        elif prefix == "CHECK":
            checks[rest[0]] = rest[1]
    return rows, checks


def test__thread_public_surface_matches_expected_shape() -> None:
    rows, checks = _run_probe()
    joinable = [
        ("daemon_threads_allowed", "function", "True"),
        ("start_joinable_thread", "function", "True"),
    ]
    if sys.version_info < (3, 13):
        joinable = []
    assert rows == [
        ("LockType", "type", "True"),
        ("RLock", "type", "True"),
        ("TIMEOUT_MAX", "float", "False"),
        ("allocate", "function", "True"),
        ("allocate_lock", "function", "True"),
        *joinable[:1],
        ("error", "type", "True"),
        ("exit", "function", "True"),
        ("exit_thread", "function", "True"),
        ("get_ident", "function", "True"),
        ("get_native_id", "function", "True"),
        ("interrupt_main", "function", "True"),
        ("lock", "type", "True"),
        ("stack_size", "function", "True"),
        *joinable[1:],
        ("start_new", "function", "True"),
        ("start_new_thread", "function", "True"),
    ]
    assert checks == {
        "behavior": "True",
        "private_handles_hidden": "True",
        "rlock_errors": "True",
        "rlock_locked_gated": "True",
    }


def test__thread_bootstrap_has_no_runtime_typing_dependency() -> None:
    source = (STDLIB_ROOT / "_thread.py").read_text(encoding="utf-8")
    assert "from typing import" not in source
    assert "return token" not in source
