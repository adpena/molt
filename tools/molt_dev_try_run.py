"""The phases of a landing's try run, and the one clock that bounds them.

A try waits for a busy host, is admitted, then runs. The run budget bounds
only the landing's own work. The wait has its own bound and its own record.
See "Farm run lifecycle" in docs/design/trunk_loop.md.
"""

from __future__ import annotations

import json
import os
import threading
import time
from collections.abc import Callable
from dataclasses import dataclass, field
from enum import StrEnum
from pathlib import Path
from typing import Self

# The longest a farm run queues for a worker slot, and the longest one try
# waits in all. Past it the slots hang rather than work.
WORKER_SLOT_WAIT_S = 3 * 3600
# The time before the host itself reports: routing, transfer and launch.
PLACEMENT_WAIT = "placement and launch"
# The worker and its executor publish the run's phase here, in the stage.
PHASE_RECORD = "try-phase.json"


class TryPhase(StrEnum):
    """What a try does now. Only its host moves it past ``WAITING``."""

    # Another job holds what this try needs, or no host has admitted it yet.
    WAITING = "waiting"
    # The host granted a slot. The try prepares its environment.
    ADMITTED = "admitted"
    # Its gates run.
    RUNNING = "running"


# Reports a phase, and for ``WAITING`` the holder this try waits for.
type ReportPhase = Callable[[TryPhase, str], None]


def ignore_phase(_phase: TryPhase, _holder: str) -> None:
    """The reporter of a run that no try owns."""


@dataclass(frozen=True)
class PhaseRecord:
    """The run's current phase on its host. One process writes at a time: the
    worker until its executor starts, then the executor."""

    path: Path

    def report(self, phase: TryPhase, holder: str) -> None:
        partial = self.path.with_suffix(".partial")
        partial.write_text(
            json.dumps({"phase": phase, "holder": holder}), encoding="utf-8"
        )
        os.replace(partial, self.path)


@dataclass(frozen=True)
class PhaseObservation:
    """One read of a ``PhaseRecord``; ``text`` is what the next read must differ from."""

    text: str
    phase: TryPhase
    holder: str

    @classmethod
    def decode(cls, text: str) -> Self:
        value = json.loads(text)
        return cls(text, TryPhase(value["phase"]), str(value["holder"]))


@dataclass
class TryArm:
    """One admitted part of a try: a farm run, or the gates of this host.

    It starts ``WAITING``. Closing it removes it from its clock."""

    clock: TryRunClock
    name: str
    holder: str
    phase: TryPhase = TryPhase.WAITING

    def report(self, phase: TryPhase, holder: str = "") -> None:
        self.clock._move(self, phase, holder)

    def close(self) -> None:
        self.clock._close(self)

    def __enter__(self) -> Self:
        return self

    def __exit__(self, *_exc: object) -> None:
        self.close()


@dataclass
class TryRunClock:
    """Bounds one try: its run by ``seconds``, its wait by ``wait_seconds``.

    The arms of a try can overlap. Time is wait only while every open arm
    waits, so one arm's queue never hides another arm's work. The clock stands
    still before the first arm opens. Between arms the last phase holds: the
    landing's own comparison work counts as run."""

    label: str
    seconds: float
    clock: Callable[[], float] = time.monotonic
    wait_seconds: float = WORKER_SLOT_WAIT_S
    phase: TryPhase = field(init=False, default=TryPhase.WAITING)
    ran: float = field(init=False, default=0.0)
    waited: float = field(init=False, default=0.0)
    _since: float | None = field(init=False, default=None)
    _arms: list[TryArm] = field(init=False, default_factory=list)
    # Seconds each arm waited for each holder.
    _waits: dict[tuple[str, str], float] = field(init=False, default_factory=dict)
    # The first bound reached stays: a sibling's later phase cannot clear it.
    _ended: TryPhase | None = field(init=False, default=None)
    _lock: threading.RLock = field(
        init=False, default_factory=threading.RLock, repr=False
    )

    def arm(self, name: str, holder: str = PLACEMENT_WAIT) -> TryArm:
        with self._lock:
            if self._since is None:
                self._since = self.clock()
            self._settle()
            arm = TryArm(self, name, holder)
            self._arms.append(arm)
            self._derive()
            return arm

    def _move(self, arm: TryArm, phase: TryPhase, holder: str) -> None:
        with self._lock:
            self._settle()
            arm.phase, arm.holder = phase, holder
            self._derive()

    def _close(self, arm: TryArm) -> None:
        with self._lock:
            self._settle()
            self._arms = [other for other in self._arms if other is not arm]
            self._derive()

    def _derive(self) -> None:
        if self._arms:
            order = list(TryPhase)
            self.phase = max((arm.phase for arm in self._arms), key=order.index)

    def _settle(self) -> None:
        if self._since is None:
            return
        now = self.clock()
        spent, self._since = now - self._since, now
        if self.phase is TryPhase.WAITING:
            self.waited += spent
        else:
            self.ran += spent
        for arm in self._arms:
            if arm.phase is TryPhase.WAITING:
                key = (arm.name, arm.holder)
                self._waits[key] = self._waits.get(key, 0.0) + spent
        if self._ended is None:
            if self.ran >= self.seconds:
                self._ended = (
                    TryPhase.RUNNING if self.phase is TryPhase.WAITING else self.phase
                )
            elif (
                self.phase is TryPhase.WAITING
                and self._arms
                and self.waited >= self.wait_seconds
            ):
                self._ended = TryPhase.WAITING

    def ended(self) -> TryPhase | None:
        """The phase whose bound this try reached, or None while it may go on."""
        with self._lock:
            self._settle()
            return self._ended

    def expired(self) -> bool:
        return self.ended() is not None

    def remaining(self) -> float:
        """Seconds left in the bound of the current phase."""
        with self._lock:
            if self.expired():
                return 0.0
            if self.phase is TryPhase.WAITING:
                return self.wait_seconds - self.waited
            return self.seconds - self.ran

    def limit_text(self) -> str:
        """Which bound ended the try, for its refusal."""
        with self._lock:
            if self.ended() is TryPhase.WAITING:
                holders = "; ".join(
                    dict.fromkeys(
                        holder
                        for (_, holder), seconds in self._waits.items()
                        if seconds >= 1
                    )
                )
                return (
                    f"{self.wait_seconds:g} s wait bound reached after "
                    f"{self.waited:.0f} s, before admission; waited for {holders}"
                )
            return (
                f"{self.seconds:g} s ran out in the {self._ended or self.phase} phase, "
                f"after {self.waited:.0f} s of wait outside that budget"
            )

    def record(self) -> dict[str, object] | None:
        """The receipt's admission block; None when no part of the try ran."""
        with self._lock:
            self._settle()
            if self._since is None:
                return None
            return {
                "phase": (self._ended or self.phase).value,
                "bound_reached": self._ended is not None,
                "waited_seconds": round(self.waited, 1),
                "wait_limit_seconds": self.wait_seconds,
                "ran_seconds": round(self.ran, 1),
                "run_limit_seconds": self.seconds,
                "waits": [
                    {"run": name, "holder": holder, "seconds": round(seconds, 1)}
                    for (name, holder), seconds in self._waits.items()
                    if seconds >= 1
                ],
            }
