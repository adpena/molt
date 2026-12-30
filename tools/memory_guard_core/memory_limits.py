from __future__ import annotations

from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass
import os
import threading

from molt import host_capacity
from molt.guard_scope import require_guard_stem


DEFAULT_MAX_RSS_GB = 12.0
DEFAULT_MAX_TOTAL_RSS_GB = 18.0
DEFAULT_MAX_GLOBAL_RSS_GB = 36.0
DEFAULT_HARD_MAX_RSS_GB = 112.0
DEFAULT_HARD_MAX_GLOBAL_RSS_GB = 4096.0
DEFAULT_HARD_MAX_CHILD_RLIMIT_GB = 4096.0
DEFAULT_GLOBAL_FRACTION_OF_USABLE = 0.97
DEFAULT_TOTAL_FRACTION_OF_GLOBAL = 0.60
DEFAULT_PROCESS_FRACTION_OF_TOTAL = 0.90
_RSS_HARD_MARGIN_GB = 0.001


@dataclass(frozen=True, slots=True)
class AdaptiveMemoryBudget:
    max_process_rss_gb: float
    max_total_rss_gb: float
    max_global_rss_gb: float
    reserve_gb: float
    physical_gb: float | None
    available_gb: float | None
    source: str
    accounted_rss_gb: float = 0.0


@dataclass(frozen=True, slots=True)
class ResolvedMemoryLimits:
    max_process_rss_kb: int
    max_total_rss_kb: int | None
    max_global_rss_kb: int | None = None
    adaptive_budget: AdaptiveMemoryBudget | None = None
    dynamic_process_rss: bool = False
    dynamic_total_rss: bool = False
    dynamic_global_rss: bool = False

    @property
    def max_process_rss_gb(self) -> float:
        return self.max_process_rss_kb / (1024 * 1024)

    @property
    def max_total_rss_gb(self) -> float | None:
        if self.max_total_rss_kb is None:
            return None
        return self.max_total_rss_kb / (1024 * 1024)

    @property
    def max_global_rss_gb(self) -> float | None:
        if self.max_global_rss_kb is None:
            return None
        return self.max_global_rss_kb / (1024 * 1024)


def _prefixed_names(prefix: str | None, suffix: str) -> list[str]:
    """``<STEM>_<suffix>`` then the root fallback ``MOLT_<suffix>``."""

    normalized = require_guard_stem(prefix)
    names: list[str] = []
    if normalized:
        names.append(f"{normalized}_{suffix}")
    names.append(f"MOLT_{suffix}")
    return names


def _float_env(environ: Mapping[str, str], names: Sequence[str]) -> float | None:
    for name in names:
        raw = environ.get(name)
        if raw is None or not raw.strip():
            continue
        try:
            value = float(raw)
        except ValueError:
            continue
        if value > 0:
            return value
    return None


def _below_hard_memory_cap(value_gb: float, hard_gb: float) -> float:
    return min(value_gb, hard_gb - _RSS_HARD_MARGIN_GB)


def _gb_from_bytes(value: int | None) -> float | None:
    if value is None or value < 0:
        return None
    return value / (1024 * 1024 * 1024)


def physical_memory_bytes(
    prefix: str | None = None,
    environ: Mapping[str, str] | None = None,
) -> int | None:
    source = os.environ if environ is None else environ
    override = _float_env(
        source,
        _prefixed_names(prefix, "MEMORY_TOTAL_GB"),
    )
    if override is not None:
        return int(override * 1024 * 1024 * 1024)
    return host_capacity.memory_capacity(source).total_bytes


def available_memory_bytes(
    prefix: str | None = None,
    environ: Mapping[str, str] | None = None,
) -> int | None:
    source = os.environ if environ is None else environ
    override = _float_env(
        source,
        _prefixed_names(prefix, "MEMORY_AVAILABLE_GB"),
    )
    if override is not None:
        return int(override * 1024 * 1024 * 1024)
    return host_capacity.memory_capacity(source).available_bytes


def adaptive_memory_budget(
    prefix: str | None = None,
    environ: Mapping[str, str] | None = None,
    *,
    accounted_rss_kb: int = 0,
) -> AdaptiveMemoryBudget:
    source = os.environ if environ is None else environ
    capacity = host_capacity.memory_capacity(source)
    physical_gb = _float_env(source, _prefixed_names(prefix, "MEMORY_TOTAL_GB"))
    if physical_gb is None:
        physical_gb = _gb_from_bytes(capacity.total_bytes)
    available_gb = _float_env(source, _prefixed_names(prefix, "MEMORY_AVAILABLE_GB"))
    if available_gb is None:
        available_gb = _gb_from_bytes(capacity.available_bytes)
    accounted_rss_gb = max(0, accounted_rss_kb) / (1024 * 1024)
    if capacity.kernel_held and (physical_gb, available_gb) == (
        _gb_from_bytes(capacity.total_bytes),
        _gb_from_bytes(capacity.available_bytes),
    ):
        # The kernel holds this tree to its lease's grant, and every other job
        # to its own. The host's live memory limits nothing here.
        limit = capacity.bounded_bytes[0]
        assert limit is not None
        total_gb = _below_hard_memory_cap(limit / 1024**3, DEFAULT_HARD_MAX_RSS_GB)
        return AdaptiveMemoryBudget(
            max_process_rss_gb=total_gb,
            max_total_rss_gb=total_gb,
            max_global_rss_gb=_below_hard_memory_cap(
                DEFAULT_HARD_MAX_GLOBAL_RSS_GB, DEFAULT_HARD_MAX_GLOBAL_RSS_GB
            ),
            reserve_gb=0.0,
            physical_gb=physical_gb,
            available_gb=available_gb,
            source="kernel-held grant",
            accounted_rss_gb=accounted_rss_gb,
        )
    if available_gb is not None and accounted_rss_gb > 0:
        available_gb += accounted_rss_gb
    if physical_gb is not None and available_gb is not None:
        available_gb = min(available_gb, physical_gb)
    reserve_override = _float_env(
        source,
        _prefixed_names(prefix, "MEMORY_RESERVE_GB"),
    )
    if reserve_override is not None:
        reserve_gb = reserve_override
    else:
        # The host capacity authority's reserve, in the guard's GB.
        reserve_gb = (
            host_capacity.reserve_bytes(
                None if physical_gb is None else int(physical_gb * 1024**3)
            )
            / 1024**3
        )

    if available_gb is not None:
        usable_gb = available_gb - reserve_gb
        if usable_gb <= 0:
            usable_gb = max(0.25, available_gb * 0.50)
        source_name = "available"
    elif physical_gb is not None:
        usable_gb = physical_gb * 0.75
        source_name = "physical"
    else:
        total_gb = DEFAULT_MAX_TOTAL_RSS_GB
        process_gb = DEFAULT_MAX_RSS_GB
        global_gb = DEFAULT_MAX_GLOBAL_RSS_GB
        if capacity.tree_limit_bytes is not None:
            total_gb = _below_hard_memory_cap(
                capacity.tree_limit_bytes / 1024**3, DEFAULT_HARD_MAX_RSS_GB
            )
            process_gb = min(
                process_gb,
                total_gb,
                max(0.25, total_gb * DEFAULT_PROCESS_FRACTION_OF_TOTAL),
            )
            global_gb = max(global_gb, total_gb)
        return AdaptiveMemoryBudget(
            max_process_rss_gb=process_gb,
            max_total_rss_gb=total_gb,
            max_global_rss_gb=global_gb,
            reserve_gb=reserve_gb,
            physical_gb=None,
            available_gb=None,
            source="fallback",
            accounted_rss_gb=accounted_rss_gb,
        )

    global_gb = max(0.25, usable_gb * DEFAULT_GLOBAL_FRACTION_OF_USABLE)
    if physical_gb is not None:
        global_gb = min(global_gb, max(0.25, physical_gb - reserve_gb))
    global_gb = _below_hard_memory_cap(
        global_gb,
        DEFAULT_HARD_MAX_GLOBAL_RSS_GB,
    )
    # A parent already admitted this tree. Preserve that allocation through
    # serial wrappers; only host pressure or a narrower grant can reduce it.
    # Allocating the root share again at each level makes budgets geometric.
    if capacity.tree_limit_bytes is None:
        total_gb = min(
            global_gb,
            max(0.25, global_gb * DEFAULT_TOTAL_FRACTION_OF_GLOBAL),
        )
    else:
        total_gb = min(global_gb, capacity.tree_limit_bytes / 1024**3)
    total_gb = _below_hard_memory_cap(total_gb, DEFAULT_HARD_MAX_RSS_GB)
    process_gb = min(
        total_gb,
        max(0.25, total_gb * DEFAULT_PROCESS_FRACTION_OF_TOTAL),
    )
    process_gb = _below_hard_memory_cap(process_gb, DEFAULT_HARD_MAX_RSS_GB)
    return AdaptiveMemoryBudget(
        max_process_rss_gb=process_gb,
        max_total_rss_gb=total_gb,
        max_global_rss_gb=global_gb,
        reserve_gb=reserve_gb,
        physical_gb=physical_gb,
        available_gb=available_gb,
        source=source_name,
        accounted_rss_gb=accounted_rss_gb,
    )


def max_rss_kb_from_gb(value: float) -> int:
    if value <= 0:
        raise ValueError("max RSS must be greater than 0 GB")
    if value >= DEFAULT_HARD_MAX_RSS_GB:
        raise ValueError(f"max RSS must stay below {DEFAULT_HARD_MAX_RSS_GB:g} GB")
    return int(value * 1024 * 1024)


def max_global_rss_kb_from_gb(value: float) -> int:
    if value <= 0:
        raise ValueError("global RSS must be greater than 0 GB")
    if value >= DEFAULT_HARD_MAX_GLOBAL_RSS_GB:
        raise ValueError(
            f"global RSS must stay below {DEFAULT_HARD_MAX_GLOBAL_RSS_GB:g} GB"
        )
    return int(value * 1024 * 1024)


def child_rlimit_kb_from_gb(value: float) -> int:
    if value <= 0:
        raise ValueError("child resource limit must be greater than 0 GB")
    if value >= DEFAULT_HARD_MAX_CHILD_RLIMIT_GB:
        raise ValueError(
            "child resource limit must stay below "
            f"{DEFAULT_HARD_MAX_CHILD_RLIMIT_GB:g} GB"
        )
    return int(value * 1024 * 1024)


def default_child_rlimit_gb(
    *,
    max_process_rss_gb: float,
    max_total_rss_gb: float,
    max_global_rss_gb: float | None = None,
) -> float:
    limit_gb = min(DEFAULT_HARD_MAX_CHILD_RLIMIT_GB - 0.001, max_process_rss_gb)
    limit_gb = min(limit_gb, max_total_rss_gb)
    if max_global_rss_gb is not None:
        limit_gb = min(limit_gb, max_global_rss_gb)
    return limit_gb


def _stop_kb(limit_kb: int, kernel_grant_kb: int | None) -> int:
    """The RSS at which the guard stops, for a limit that may be the kernel's.

    A limit at the grant is the kernel's. The guard's sum counts a shared page
    once for each process, so the guard would stop a tree that the kernel lets
    run. It keeps any other limit, which someone declared. Limits pass through
    decimal gigabytes, so one MiB beside the grant is still the grant.
    """
    if kernel_grant_kb is None or abs(limit_kb - kernel_grant_kb) > 1024:
        return limit_kb
    return _HARD_LIMIT_KB


def resolve_memory_limits(
    *,
    max_process_rss_kb: int,
    max_total_rss_kb: int | None = None,
    max_global_rss_kb: int | None = None,
    adaptive_budget_provider: Callable[[int], AdaptiveMemoryBudget] | None = None,
    dynamic_process_rss: bool = False,
    dynamic_total_rss: bool = False,
    dynamic_global_rss: bool = False,
    accounted_rss_kb: int = 0,
    kernel_grant_kb: int | None = None,
) -> ResolvedMemoryLimits:
    """The limits that a guard stops at now.

    ``kernel_grant_kb`` is the grant that the kernel holds the tree to, if any.
    """
    budget = None
    if adaptive_budget_provider is not None and (
        dynamic_process_rss or dynamic_total_rss or dynamic_global_rss
    ):
        budget = adaptive_budget_provider(max(0, accounted_rss_kb))
    process_kb = max_process_rss_kb
    total_kb = max_total_rss_kb
    global_kb = max_global_rss_kb
    if budget is not None:
        if dynamic_process_rss:
            process_kb = max_rss_kb_from_gb(budget.max_process_rss_gb)
        if dynamic_total_rss:
            total_kb = max_rss_kb_from_gb(budget.max_total_rss_gb)
        if dynamic_global_rss:
            global_kb = max_global_rss_kb_from_gb(budget.max_global_rss_gb)
    return ResolvedMemoryLimits(
        max_process_rss_kb=_stop_kb(process_kb, kernel_grant_kb),
        max_total_rss_kb=(
            None if total_kb is None else _stop_kb(total_kb, kernel_grant_kb)
        ),
        max_global_rss_kb=global_kb,
        adaptive_budget=budget,
        dynamic_process_rss=dynamic_process_rss,
        dynamic_total_rss=dynamic_total_rss,
        dynamic_global_rss=dynamic_global_rss,
    )


_GIB_KB = 1024 * 1024
# The largest kill limit the guard accepts (``max_rss_kb_from_gb``).
_HARD_LIMIT_KB = int(DEFAULT_HARD_MAX_RSS_GB * _GIB_KB) - 1024


class BlockMemoryLedger:
    """One gate block's memory budget, fixed when admission granted it.

    A gate's declared share admits it and sizes its workers. Its kill limit is
    the block budget. Each gate's guard reports its tree RSS every poll
    (``MemoryLease.budget``). A gate over its own share runs on; only when the
    block's trees together exceed the budget is one stopped: the gate furthest
    over its share. Linux and macOS both enforce it through the guard's poll.

    With ``kernel_held`` the kernel stops at the budget, and the ledger only
    records each gate's peak.
    """

    def __init__(self, budget_bytes: int, *, kernel_held: bool = False) -> None:
        self._kernel_held = kernel_held
        self.budget_kb = max(1, min(budget_bytes // 1024, _HARD_LIMIT_KB))
        self._lock = threading.Lock()
        self._rss_kb: dict[str, int] = {}
        self._share_kb: dict[str, int] = {}

    def lease(self, gate: str, share_bytes: int) -> MemoryLease:
        with self._lock:
            self._rss_kb[gate] = 0
            self._share_kb[gate] = max(1, share_bytes // 1024)
        return MemoryLease(self, gate, max(1, share_bytes // 1024))

    def observe(self, gate: str, rss_kb: int) -> int | None:
        """Record ``gate``'s tree RSS; the block total when ``gate`` must stop."""
        with self._lock:
            self._rss_kb[gate] = rss_kb
            total = sum(self._rss_kb.values())
            if self._kernel_held or total <= self.budget_kb:
                return None
            worst = max(
                self._rss_kb, key=lambda name: self._rss_kb[name] - self._share_kb[name]
            )
            return total if worst == gate else None

    def release(self, gate: str) -> None:
        with self._lock:
            self._rss_kb.pop(gate, None)
            self._share_kb.pop(gate, None)


@dataclass(slots=True)
class MemoryLease:
    """One gate's place in a ``BlockMemoryLedger``; ``budget`` is its guard's
    ``adaptive_budget_provider``."""

    ledger: BlockMemoryLedger
    gate: str
    share_kb: int
    peak_kb: int = 0

    def budget(self, rss_kb: int) -> AdaptiveMemoryBudget:
        self.peak_kb = max(self.peak_kb, rss_kb)
        limit_gb = self.ledger.budget_kb / _GIB_KB
        total_gb = limit_gb
        source = "block budget"
        if (block_kb := self.ledger.observe(self.gate, rss_kb)) is not None:
            # Below this tree's RSS: the guard stops this gate now.
            total_gb = max(1, rss_kb - _GIB_KB // 1024) / _GIB_KB
            source = (
                f"block trees {block_kb / _GIB_KB:.2f} GiB over the block budget "
                f"{limit_gb:.2f} GiB; this gate is furthest over its share of "
                f"{self.share_kb / _GIB_KB:.2f} GiB"
            )
        return AdaptiveMemoryBudget(
            max_process_rss_gb=limit_gb,
            max_total_rss_gb=total_gb,
            max_global_rss_gb=limit_gb,
            reserve_gb=0.0,
            physical_gb=None,
            available_gb=None,
            source=source,
            accounted_rss_gb=rss_kb / _GIB_KB,
        )

    def child_rlimit_kb(self) -> int:
        return child_rlimit_kb_from_gb(self.ledger.budget_kb / _GIB_KB)
