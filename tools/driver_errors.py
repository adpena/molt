"""Exit statuses and failure types shared by driver adapters and low execution owners."""

from __future__ import annotations

from enum import StrEnum
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from pathlib import Path
    from molt.process_environment import ProcessEnvironment

EXIT_OK = 0
EXIT_FAIL = 1
EXIT_USAGE = 2


class DriverError(Exception):
    """A loud, fatal driver condition. Carries an exit code (default FAIL)."""

    def __init__(
        self,
        message: str,
        code: int = EXIT_FAIL,
        *,
        maintenance_selection: tuple[Path, ProcessEnvironment] | None = None,
    ):
        super().__init__(message)
        self.code = code
        # Only a completed command attaches its captured selection. The CLI
        # publishes this failure before scheduling its independent maintenance.
        self.maintenance_selection = maintenance_selection


# The landing queue attributes a failure to a candidate only when the
# candidate caused it; these name the outcomes it must tell apart.
class StopReason(StrEnum):
    """Why a landing stopped: the candidate, a refusal, or a run that
    could not finish."""

    CANDIDATE = "candidate"  # a check the change's own commits decide
    REFUSED = "refused"  # any other DriverError: a guard, Git, the host
    INCOMPLETE = "incomplete"  # the try run did not run every gate
    RED_MAIN = "red_main"  # main's post-submit failures did not all run
    MAIN_MOVED = "main_moved"  # main moved during every attempt
    LOCK_HELD = "lock_held"  # the integration lock stayed held past its bound


class GateStopped(DriverError):
    """Closed gate work that cannot establish a candidate verdict."""

    def __init__(self, message: str, *, reason: StopReason = StopReason.REFUSED):
        super().__init__(message)
        self.reason = reason


class CandidateFailure(DriverError):
    """The candidate failed a check that its own commits decide."""

    # The failed gates' display forms (`molt_dev_gates.display`); empty when
    # no gate failed (an invalid policy). Postsubmit names each in its RED
    # record, and a landing reruns exactly that gate.
    shown: tuple[str, ...] = ()
    # Postsubmit only: the bound execution record of each gate
    # ``shown`` names, set by molt_dev_queue._run_postsubmit_gates, which
    # holds the selection. Plain data: this low module imports no policy.
    failed_gates: tuple[dict[str, object], ...] = ()
    # Postsubmit only: the pass stopped after main moved past its commit, so
    # ``shown`` names the failures found so far, not every failure.
    incomplete: bool = False


class GateFailure(CandidateFailure):
    """A selected gate failed on the candidate.

    ``clean_closure`` is true only when every other gate of the block either
    passed or was cancelled with a closed tree and no runner fault: then the
    landing may rerun the failed gate alone once (molt_dev_gates).
    """

    clean_closure: bool = False
    # The only closure gaps are cleanups of gates this block's own stop
    # cancelled (Cargo's interrupted-compile inventory is never complete on
    # macOS): the landing may still rerun the failed gate's named tests alone,
    # but never the whole gate.
    stop_cleanup_only: bool = False
    # The failed gate's exit status: a pytest exit 2 is an interrupted run.
    returncode: int | None = None


class RebaseConflict(DriverError):
    """The candidate does not apply to the current upstream."""


class PublicationUnconfirmed(DriverError):
    """The selected candidate has no confirmed publication."""

    def __init__(self, message: str, *, tested_tree: str | None = None):
        super().__init__(message)
        self.tested_tree = tested_tree


class PublicationRace(PublicationUnconfirmed):
    """Upstream moved after the candidate's upstream was selected."""
