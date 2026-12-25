from __future__ import annotations
import threading
import time
from types import SimpleNamespace
from typing import IO, TYPE_CHECKING

import pytest

from tools.memory_guard_core import process_custody

if TYPE_CHECKING:
    import subprocess
    from collections.abc import Callable, Mapping

# A wait's bound detects a hang; it never asserts speed. Presubmit runs these
# tests beside builds, where a slow thread or child is not a stuck one. The
# properties under test are orderings, which the events assert; negative
# waits (``assert not ...wait(...)``) keep their short windows.
_HANG_BOUND_S = 300.0


def _kqueue_api(queue_type):
    return SimpleNamespace(
        kqueue=queue_type,
        kevent=lambda *args, **kwargs: kwargs,
        KQ_FILTER_PROC=1,
        KQ_EV_ADD=2,
        KQ_EV_ONESHOT=4,
        KQ_NOTE_EXIT=8,
        KQ_EV_ERROR=16,
    )


def _exit_event(pid, *, flags=0, data=0):
    # A kevent record: ident, flags (EV_ERROR=16 here), NOTE_EXIT fflags, data.
    return SimpleNamespace(ident=pid, flags=flags, fflags=8, data=data)


def _owned_handle():
    return SimpleNamespace(
        pid=123,
        args=["owned"],
        returncode=None,
        wait=lambda: None,
        _waitpid_lock=threading.Lock(),
    )


def test_reserved_reap_cannot_signal_reused_pid_before_publication(monkeypatch):
    reaped = threading.Event()
    publish = threading.Event()
    attempted_signal = threading.Event()
    kills = []

    def wait4(pid, flags):
        reaped.set()
        assert publish.wait(timeout=_HANG_BOUND_S)
        return pid, 0, SimpleNamespace(ru_maxrss=123, ru_utime=0.0, ru_stime=0.0)

    os_api = SimpleNamespace(
        name="posix",
        waitid=lambda *args: None,
        wait4=wait4,
        WNOWAIT=1,
        WEXITED=2,
        P_PID=3,
        WNOHANG=4,
        waitstatus_to_exitcode=lambda status: 0,
        kill=lambda *args: kills.append(args),
    )
    monkeypatch.setattr(process_custody, "os", os_api)
    proc = SimpleNamespace(
        pid=123,
        args=["owned"],
        returncode=None,
        wait=lambda: None,
        _waitpid_lock=threading.Lock(),
    )
    clock = process_custody.ChildExecutionClock(proc, time.perf_counter())
    assert reaped.wait(timeout=_HANG_BOUND_S)

    def signal():
        attempted_signal.set()
        proc.send_signal(15)

    worker = threading.Thread(target=signal)
    worker.start()
    assert attempted_signal.wait(timeout=_HANG_BOUND_S)
    assert not kills and proc.poll() is None
    publish.set()
    worker.join(timeout=_HANG_BOUND_S)
    assert not worker.is_alive() and proc.wait(timeout=_HANG_BOUND_S) == 0
    assert not kills and clock.done.is_set()


def test_blocking_reserved_exit_wait_does_not_block_owned_signal(monkeypatch):
    awaiting = threading.Event()
    killed = threading.Event()
    calls = []

    def waitid(*args):
        awaiting.set()
        assert killed.wait(timeout=_HANG_BOUND_S)

    def kill(pid, sig):
        calls.append((pid, sig))
        killed.set()

    os_api = SimpleNamespace(
        name="posix",
        waitid=waitid,
        wait4=lambda pid, flags: (
            pid,
            0,
            SimpleNamespace(ru_maxrss=123, ru_utime=0.0, ru_stime=0.0),
        ),
        WNOWAIT=1,
        WEXITED=2,
        P_PID=3,
        WNOHANG=4,
        waitstatus_to_exitcode=lambda status: 0,
        kill=kill,
    )
    monkeypatch.setattr(process_custody, "os", os_api)
    proc = SimpleNamespace(
        pid=123,
        args=["owned"],
        returncode=None,
        wait=lambda: None,
        _waitpid_lock=threading.Lock(),
    )
    clock = process_custody.ChildExecutionClock(proc, time.perf_counter())
    assert awaiting.wait(timeout=_HANG_BOUND_S)
    proc.send_signal(15)
    assert proc.wait(timeout=_HANG_BOUND_S) == 0 and calls == [(123, 15)]
    proc.send_signal(9)
    assert calls == [(123, 15)] and clock.done.is_set()


def test_kqueue_registration_race_only_reaps_owned_reserved_child(monkeypatch):
    import errno

    closed = []
    kills = []
    waits = []

    class Queue:
        def control(self, *args):
            raise ProcessLookupError(errno.ESRCH, "child already exited")

        def close(self):
            closed.append(True)

    def wait4(pid, flags):
        # ESRCH at attach means exiting; WNOHANG cannot reap until the child
        # is a zombie, so only the blocking reap (flags 0) succeeds.
        waits.append(flags)
        return (
            (pid, 0, SimpleNamespace(ru_maxrss=64, ru_utime=0.0, ru_stime=0.0))
            if flags == 0
            else (0, 0, None)
        )

    monkeypatch.setattr(
        process_custody,
        "os",
        SimpleNamespace(
            name="posix",
            wait4=wait4,
            WNOHANG=1,
            waitstatus_to_exitcode=lambda status: 0,
            kill=lambda *args: kills.append(args),
        ),
    )
    monkeypatch.setattr(process_custody, "select", _kqueue_api(Queue))
    proc = _owned_handle()
    clock = process_custody.ChildExecutionClock(proc, time.perf_counter())
    assert proc.wait(timeout=_HANG_BOUND_S) == 0 and clock.posix_kqueue
    proc.send_signal(15)
    assert waits == [0] and closed == [True] and not kills


def test_kqueue_unknown_registration_failure_disables_signaling(monkeypatch):
    import errno

    closed = []
    kills = []

    class Queue:
        def control(self, *args):
            raise PermissionError(errno.EPERM, "unknown")

        def close(self):
            closed.append(True)

    monkeypatch.setattr(
        process_custody,
        "os",
        SimpleNamespace(
            name="posix",
            wait4=lambda *args: (0, 0, None),
            WNOHANG=1,
            waitstatus_to_exitcode=lambda status: 0,
            kill=lambda *args: kills.append(args),
        ),
    )
    monkeypatch.setattr(
        process_custody,
        "select",
        SimpleNamespace(
            kqueue=Queue,
            kevent=lambda *args, **kwargs: kwargs,
            KQ_FILTER_PROC=1,
            KQ_EV_ADD=2,
            KQ_EV_ONESHOT=4,
            KQ_NOTE_EXIT=8,
            KQ_EV_ERROR=16,
        ),
    )
    proc = SimpleNamespace(
        pid=123,
        args=["owned"],
        returncode=None,
        wait=lambda: None,
        _waitpid_lock=threading.Lock(),
    )
    clock = process_custody.ChildExecutionClock(proc, time.perf_counter())
    assert clock.done.wait(timeout=_HANG_BOUND_S)

    with pytest.raises(PermissionError):
        proc.wait(timeout=_HANG_BOUND_S)
    with pytest.raises(PermissionError):
        proc.send_signal(15)
    assert closed == [True] and not kills and clock.finished is None


def test_kqueue_blocking_exit_watch_does_not_hold_signal_lock(monkeypatch):
    awaiting = threading.Event()
    killed = threading.Event()
    waits = []

    class Queue:
        def control(self, *args):
            awaiting.set()
            assert killed.wait(timeout=_HANG_BOUND_S)
            return [_exit_event(123)]

        def close(self):
            pass

    def wait4(pid, flags):
        waits.append(flags)
        return (
            (pid, 0, SimpleNamespace(ru_maxrss=64, ru_utime=0.0, ru_stime=0.0))
            if flags == 0
            else (0, 0, None)
        )

    monkeypatch.setattr(
        process_custody,
        "os",
        SimpleNamespace(
            name="posix",
            wait4=wait4,
            WNOHANG=1,
            waitstatus_to_exitcode=lambda status: 0,
            kill=lambda *args: killed.set(),
        ),
    )
    monkeypatch.setattr(
        process_custody,
        "select",
        SimpleNamespace(
            kqueue=Queue,
            kevent=lambda *args, **kwargs: kwargs,
            KQ_FILTER_PROC=1,
            KQ_EV_ADD=2,
            KQ_EV_ONESHOT=4,
            KQ_NOTE_EXIT=8,
            KQ_EV_ERROR=16,
        ),
    )
    proc = SimpleNamespace(
        pid=123,
        args=["owned"],
        returncode=None,
        wait=lambda: None,
        _waitpid_lock=threading.Lock(),
    )
    clock = process_custody.ChildExecutionClock(proc, time.perf_counter())
    assert awaiting.wait(timeout=_HANG_BOUND_S)
    proc.send_signal(15)
    assert proc.wait(timeout=_HANG_BOUND_S) == 0 and clock.finished is not None
    assert waits == [0]


def test_kqueue_exit_notification_before_zombie_waits_for_reapable_child(
    monkeypatch,
):
    # XNU posts NOTE_EXIT from proc_exit() before the child is a zombie; under
    # load wait4(WNOHANG) still returns 0 then. The reap must wait for the
    # zombie, never report the certain exit as unreapable.
    waits = []

    class Queue:
        def control(self, *args):
            return [_exit_event(123)]

        def close(self):
            pass

    def wait4(pid, flags):
        waits.append(flags)
        return (
            (pid, 0, SimpleNamespace(ru_maxrss=64, ru_utime=0.0, ru_stime=0.0))
            if flags == 0
            else (0, 0, None)
        )

    monkeypatch.setattr(
        process_custody,
        "os",
        SimpleNamespace(
            name="posix",
            wait4=wait4,
            WNOHANG=1,
            waitstatus_to_exitcode=lambda status: 0,
            kill=lambda *args: None,
        ),
    )
    monkeypatch.setattr(process_custody, "sys", SimpleNamespace(platform="darwin"))
    monkeypatch.setattr(process_custody, "select", _kqueue_api(Queue))
    proc = _owned_handle()
    clock = process_custody.ChildExecutionClock(proc, time.perf_counter())
    assert proc.wait(timeout=_HANG_BOUND_S) == 0
    assert clock.error is None and clock.finished is not None
    assert clock.usage is not None and clock.usage.max_rss_kb > 0
    assert waits == [0]


def test_kqueue_error_event_is_registration_evidence_not_exit(monkeypatch):
    import errno

    for code in (errno.ESRCH, errno.EPERM):
        waits = []

        class Queue:
            def control(self, *args):
                # kevent returns a changelist error as an EV_ERROR record.
                return [_exit_event(123, flags=16, data=code)]

            def close(self):
                pass

        def wait4(pid, flags):
            waits.append(flags)
            return (
                (pid, 0, SimpleNamespace(ru_maxrss=64, ru_utime=0.0, ru_stime=0.0))
                if flags == 0
                else (0, 0, None)
            )

        monkeypatch.setattr(
            process_custody,
            "os",
            SimpleNamespace(
                name="posix",
                wait4=wait4,
                WNOHANG=1,
                waitstatus_to_exitcode=lambda status: 0,
                kill=lambda *args: None,
            ),
        )
        monkeypatch.setattr(process_custody, "select", _kqueue_api(Queue))
        proc = _owned_handle()
        clock = process_custody.ChildExecutionClock(proc, time.perf_counter())
        assert clock.done.wait(timeout=_HANG_BOUND_S)
        if code == errno.ESRCH:
            # The unreaped child keeps its PID: ESRCH is exit evidence.
            assert proc.wait(timeout=_HANG_BOUND_S) == 0 and waits == [0]
        else:
            # Unknown registration failure: never block on a possibly live
            # child, and never mistake the record for an exit.
            with pytest.raises(OSError) as caught:
                proc.wait(timeout=_HANG_BOUND_S)
            assert caught.value.errno == errno.EPERM
            assert waits == [1] and clock.finished is None


def test_reaper_failure_never_raises_from_popen_lifecycle(monkeypatch):
    import errno
    import sys

    class Queue:
        def control(self, *args):
            return [_exit_event(123)]

        def close(self):
            pass

    def wait4(pid, flags):
        if flags == 0:
            raise ChildProcessError(errno.ECHILD, "No child processes")
        return (0, 0, None)

    monkeypatch.setattr(
        process_custody,
        "os",
        SimpleNamespace(
            name="posix",
            wait4=wait4,
            WNOHANG=1,
            waitstatus_to_exitcode=lambda status: 0,
            kill=lambda *args: None,
        ),
    )
    monkeypatch.setattr(process_custody, "select", _kqueue_api(Queue))
    proc = _owned_handle()
    clock = process_custody.ChildExecutionClock(proc, time.perf_counter())
    assert clock.done.wait(timeout=_HANG_BOUND_S)
    # Popen.__del__ and subprocess._cleanup reach the reaper only here.
    assert proc._internal_poll(_deadstate=sys.maxsize) is None
    with pytest.raises(ChildProcessError, match="reaped outside its"):
        proc.poll()


def test_actual_posix_owned_signal_keeps_child_reserved_until_reap():
    import os
    import sys
    import subprocess

    if os.name != "posix":
        pytest.skip("Native POSIX exit/signal coordinate; Windows mocks are not credit")
    proc = subprocess.Popen(
        [sys.executable, "-c", "import time; time.sleep(0.25)"],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    clock = process_custody.ChildExecutionClock(proc, time.perf_counter())
    try:
        assert clock.posix_reserved_wait, (
            "Missing native unreaped exit observation capability"
        )
        proc.terminate()
        assert proc.wait(timeout=_HANG_BOUND_S) is not None
        assert clock.finished is not None and clock.usage is not None
        proc.send_signal(15)  # Closed owned capability must perform no PID signal.
    finally:
        if proc.returncode is None and clock.error is None:
            proc.terminate()
            proc.wait(timeout=_HANG_BOUND_S)


def test_locked_reap_failure_published_before_unwind_sender(monkeypatch):
    for path in ("waitid", "commit"):
        released = threading.Event()
        continue_unwind = threading.Event()
        actual_lock = threading.Lock()
        failure = ChildProcessError("owned reap failed")
        kills = []
        sender_errors = []
        waiter_errors = []

        class PausedUnwindLock:
            def __enter__(self):
                actual_lock.acquire()
                return self

            def __exit__(self, exc_type, exc, tb):
                actual_lock.release()
                if exc is failure and threading.current_thread() is worker:
                    released.set()
                    assert continue_unwind.wait(timeout=_HANG_BOUND_S)

        def wait4(*args):
            raise failure

        monkeypatch.setattr(
            process_custody,
            "os",
            SimpleNamespace(
                waitid=lambda *args: None,
                P_PID=1,
                WEXITED=2,
                WNOWAIT=4,
                WNOHANG=8,
                wait4=wait4,
                kill=lambda *args: kills.append(args),
            ),
        )
        clock = process_custody.ChildExecutionClock.__new__(
            process_custody.ChildExecutionClock
        )
        clock.proc = SimpleNamespace(pid=123, returncode=None)
        clock.reap_signal_lock = PausedUnwindLock()
        clock.error = None
        clock.finished = None
        clock.usage = None
        clock.done = threading.Event()
        clock.exit_census = None
        clock.exit_census_samples = None
        clock.exit_census_error = None
        clock.posix_kqueue = False
        clock.posix_waitid = True

        def reap():
            try:
                if path == "waitid":
                    clock._reap()
                else:
                    clock._commit_reserved_exit(finished=None)
            except BaseException as exc:
                waiter_errors.append(exc)

        worker = threading.Thread(target=reap)
        worker.start()
        assert released.wait(timeout=_HANG_BOUND_S)
        try:
            with pytest.raises(ChildProcessError) as caught:
                clock.send_signal(15)
            sender_errors.append(caught.value)
            assert clock.error is failure and not kills
        finally:
            continue_unwind.set()
            worker.join(timeout=_HANG_BOUND_S)
        assert not worker.is_alive() and sender_errors == [failure]
        assert waiter_errors == ([] if path == "waitid" else [failure])


def _census_os(events, *, waitid=True):
    def wait4(pid, flags):
        # After waitid(WNOWAIT) the child is a zombie, so WNOHANG reaps it.
        # A kqueue NOTE_EXIT can precede the zombie: only flags 0 reaps then.
        events.append(f"wait4:{flags}")
        reaped = waitid or flags == 0
        return (
            (pid, 0, SimpleNamespace(ru_maxrss=64, ru_utime=0.0, ru_stime=0.0))
            if reaped
            else (0, 0, None)
        )

    api = SimpleNamespace(
        name="posix",
        wait4=wait4,
        WNOHANG=1,
        waitstatus_to_exitcode=lambda status: 0,
        kill=lambda *args: None,
    )
    if waitid:
        api.waitid = lambda *args: events.append("waitid")
        api.WNOWAIT = 2
        api.WEXITED = 4
        api.P_PID = 8
    return api


def test_waitid_exit_census_precedes_the_reap(monkeypatch):
    # Until the reap the child's PID, and the group it leads, stay reserved;
    # a census after the reap could see a reused group ID (HF-146).
    events = []
    census = {7: "member"}
    monkeypatch.setattr(process_custody, "os", _census_os(events))

    def take():
        events.append("census")
        return census

    proc = _owned_handle()
    process_custody.ChildExecutionClock(proc, time.perf_counter(), exit_census=take)
    assert proc.wait(timeout=_HANG_BOUND_S) == 0
    assert events == ["waitid", "census", "wait4:1"]
    assert process_custody.take_child_exit_census(proc) == (census, None)
    assert process_custody.take_child_exit_census(proc) == (None, None)


def test_kqueue_exit_census_precedes_the_reap(monkeypatch):
    import errno

    for exit_evidence in ("note_exit", "attach_esrch", "ev_error_esrch"):
        events = []

        class Queue:
            def control(self, *args):
                if exit_evidence == "attach_esrch":
                    raise ProcessLookupError(errno.ESRCH, "child already exited")
                if exit_evidence == "ev_error_esrch":
                    return [_exit_event(123, flags=16, data=errno.ESRCH)]
                return [_exit_event(123)]

            def close(self):
                pass

        monkeypatch.setattr(process_custody, "os", _census_os(events, waitid=False))
        monkeypatch.setattr(process_custody, "select", _kqueue_api(Queue))

        def take():
            events.append("census")
            return {}

        proc = _owned_handle()
        clock = process_custody.ChildExecutionClock(
            proc, time.perf_counter(), exit_census=take
        )
        assert proc.wait(timeout=_HANG_BOUND_S) == 0 and clock.posix_kqueue
        # No WNOHANG reap may precede the census, even for a child that had
        # already exited when the watch began.
        assert events == ["census", "wait4:0"], exit_evidence


def test_exit_census_drains_survivors_of_a_reserved_group_kill(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    # A member forked while the guard's group SIGKILL landed can survive it.
    # The unreaped root still reserves the group: SIGKILL it again, observe
    # again, and admit the last census only.
    import signal

    kill_signal = getattr(signal, "SIGKILL", signal.SIGTERM)
    events = []
    api = _census_os(events)
    armed = threading.Event()

    def waitid(*_args: object) -> None:
        assert armed.wait(timeout=_HANG_BOUND_S)
        events.append("waitid")

    api.waitid = waitid
    api.killpg = lambda pgid, signum: events.append(f"killpg:{pgid}:{signum}")
    monkeypatch.setattr(process_custody, "os", api)
    survivor = SimpleNamespace(pid=7, pgid=123)
    censuses = iter([{7: survivor}, {}])

    def take() -> dict[int, SimpleNamespace]:
        events.append("census")
        return next(censuses)

    proc = _owned_handle()
    clock = process_custody.ChildExecutionClock(
        proc, time.perf_counter(), exit_census=take
    )
    clock.group_killed = True
    armed.set()
    assert proc.wait(timeout=_HANG_BOUND_S) == 0
    assert events == [
        "waitid",
        "census",
        f"killpg:123:{int(kill_signal)}",
        "census",
        "wait4:1",
    ]
    assert clock.reserved_group_kills == 1
    assert process_custody.take_child_exit_census(proc) == ({}, None)


def test_uncertain_exit_takes_no_census(monkeypatch):
    import errno

    events = []

    class Queue:
        def control(self, *args):
            return [_exit_event(123, flags=16, data=errno.EPERM)]

        def close(self):
            pass

    monkeypatch.setattr(process_custody, "os", _census_os(events, waitid=False))
    monkeypatch.setattr(process_custody, "select", _kqueue_api(Queue))
    proc = _owned_handle()
    clock = process_custody.ChildExecutionClock(
        proc, time.perf_counter(), exit_census=lambda: events.append("census")
    )
    assert clock.done.wait(timeout=_HANG_BOUND_S)
    assert events == ["wait4:1"]
    assert process_custody.take_child_exit_census(proc) == (None, None)


def test_exit_census_failure_is_recorded_and_the_child_is_still_reaped(monkeypatch):
    events = []
    monkeypatch.setattr(process_custody, "os", _census_os(events))

    def broken():
        raise RuntimeError("process table unavailable")

    proc = _owned_handle()
    clock = process_custody.ChildExecutionClock(
        proc, time.perf_counter(), exit_census=broken
    )
    assert proc.wait(timeout=_HANG_BOUND_S) == 0 and clock.error is None
    assert events == ["waitid", "wait4:1"]
    assert process_custody.take_child_exit_census(proc) == (
        None,
        "RuntimeError: process table unavailable",
    )


# The enforcer's signal (HF-417) names a target without observing the host:
# the child's own group, only while its clock holds the child unreaped.
_BLOCK_UNTIL_SIGNALLED = "import threading\nthreading.Event().wait()\n"


def _reserved_session_leader(
    code: str,
    *args: str,
    exit_census: Callable[[], Mapping[int, process_custody.ProcessSample]]
    | None = None,
    stdout: IO[bytes] | int | None = None,
) -> tuple[
    subprocess.Popen[bytes],
    process_custody.ChildExecutionClock,
    process_custody.GuardedChildProcess,
]:
    """A raw POSIX session leader that its ChildExecutionClock holds unreaped."""
    import subprocess
    import sys

    proc = subprocess.Popen(
        [sys.executable, "-c", code, *args], start_new_session=True, stdout=stdout
    )
    clock = process_custody.ChildExecutionClock(
        proc, time.perf_counter(), exit_census=exit_census
    )
    child = process_custody.GuardedChildProcess(
        pid=proc.pid,
        pgid=proc.pid,
        sid=proc.pid,
        command=(sys.executable, "-c", code, *args),
        started_at="2026-10-21T00:00:00Z",
    )
    return proc, clock, child


def _end_reserved_child(proc, clock) -> None:
    if proc.returncode is None and clock.error is None:
        proc.kill()
    assert clock.done.wait(timeout=_HANG_BOUND_S)


def test_root_group_signal_ends_with_the_childs_pid_reservation(monkeypatch):
    import dataclasses
    import os
    import signal

    from tests.process_guard_common import install_module_view

    if os.name != "posix":
        pytest.skip("POSIX process-group identity rests on the reap")
    sent: list[tuple[int, int]] = []
    install_module_view(
        monkeypatch,
        "os",
        os,
        process_custody,
        killpg=lambda pgid, signum: sent.append((pgid, signum)),
    )
    # A live, unreaped root: its own group is signalled, TERM then KILL.
    proc, clock, child = _reserved_session_leader(_BLOCK_UNTIL_SIGNALLED)
    try:
        signal_root = process_custody.owned_root_group_signal(proc, clock, child)
        assert signal_root is not None
        signalled, report = signal_root("timeout", 0.0)
        assert signalled and report is not None
        assert sent == [
            (proc.pid, signal.SIGTERM),
            (proc.pid, process_custody.fallback_kill_signal()),
        ]
    finally:
        _end_reserved_child(proc, clock)
    # Once reaped, the PID could name another process: no signal at all.
    sent.clear()
    assert signal_root("timeout", 0.0) == (False, None)
    assert sent == []
    # A root that does not lead its own group has no observation-free signal.
    not_leader = dataclasses.replace(child, pgid=None)
    assert process_custody.owned_root_group_signal(proc, clock, not_leader) is None


def test_root_group_signal_kills_a_root_that_outlives_its_grace(tmp_path):
    import os
    import signal

    if os.name != "posix":
        pytest.skip("POSIX process-group identity rests on the reap")
    ready = tmp_path / "ready"
    code = (
        "import pathlib, signal, sys\n"
        "signal.signal(signal.SIGTERM, signal.SIG_IGN)\n"
        "pathlib.Path(sys.argv[1]).write_text('ready', encoding='utf-8')\n"
        + _BLOCK_UNTIL_SIGNALLED
    )
    proc, clock, child = _reserved_session_leader(code, str(ready))
    try:
        deadline = time.monotonic() + _HANG_BOUND_S  # A hang guard for the handshake.
        while not ready.exists():
            assert time.monotonic() < deadline
            time.sleep(0.01)
        signal_root = process_custody.owned_root_group_signal(proc, clock, child)
        assert signal_root is not None
        signalled, report = signal_root("timeout", 0.2)
        assert signalled and report is not None
        assert [
            (action.target_id, action.signal_name, action.result)
            for action in report.actions
        ] == [(proc.pid, "SIGTERM", "sent"), (proc.pid, "SIGKILL", "sent")]
        assert clock.done.wait(timeout=_HANG_BOUND_S)
        assert proc.returncode == -signal.SIGKILL
    finally:
        _end_reserved_child(proc, clock)


@pytest.mark.parametrize("census_works", [True, False])
def test_an_aborted_root_takes_its_group_with_it(census_works: bool) -> None:
    # The abort ends the root alone, and the reap frees the group's name. A
    # compiler of 19 GiB outlived its aborted client this way until the outer
    # guard stopped the whole gate (land140, 2026-12-24).
    import os
    import select
    import signal
    import subprocess

    if os.name != "posix":
        pytest.skip("POSIX process-group identity rests on the reap")

    def census() -> Mapping[int, process_custody.ProcessSample]:
        if not census_works:
            raise RuntimeError("process table unavailable")
        return process_custody._process_model.sample_processes()

    # The alarm ends a survivor that a defective guard leaves behind.
    code = (
        "import os, signal\n"
        "survivor = os.fork()\n"
        f"signal.alarm({2 * int(_HANG_BOUND_S)})\n"
        "if survivor:\n"
        "    os.write(1, b'1')\n" + _BLOCK_UNTIL_SIGNALLED
    )
    proc, clock, child = _reserved_session_leader(
        code, exit_census=census, stdout=subprocess.PIPE
    )
    assert proc.stdout is not None
    group = proc.stdout.fileno()
    try:
        # Both members hold the pipe, so its end proves that both are gone.
        assert os.read(group, 1) == b"1"
        signal_root = process_custody.owned_root_group_signal(
            proc, clock, child, python_timeout_dump_wait_s=_HANG_BOUND_S
        )
        assert signal_root is not None
        signalled, report = signal_root("timeout", 0.0)
        assert signalled and report is not None
        assert [action.signal_name for action in report.actions] == ["SIGABRT"]
        assert proc.returncode == -signal.SIGABRT
        assert select.select([group], [], [], _HANG_BOUND_S)[0]
        assert os.read(group, 1) == b""
    finally:
        _end_reserved_child(proc, clock)
        proc.stdout.close()
