"""The typed storage settings: one value per threshold, one unit per type.

``docs/design/storage_authority.md``, "Artifact-level retirement and typed
storage settings", ``HOST_STORAGE`` owns the host budgets and
the thresholds for volumes awaiting cutover. Every environment override of a
setting here is parsed by ``gib_override`` or ``minutes_override``.
"""

from __future__ import annotations

from collections.abc import Mapping
from dataclasses import dataclass
import os
import re
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from molt.disk_capacity import DiskCapacityError

GIB = 1024**3
MAX_SUPPORTED_BYTES = (1 << 63) - 1
_MAX_CONFIG_TEXT_LENGTH = 256
_POSITIVE_DECIMAL = re.compile(
    r"\+?(?:(?P<integer>[0-9]+)(?:\.(?P<fraction>[0-9]*))?"
    r"|\.(?P<leading_fraction>[0-9]+))"
    r"(?:[eE](?P<exponent>[+-]?[0-9]+))?\Z"
)


@dataclass(frozen=True, slots=True)
class ByteSize:
    """A size in bytes."""

    bytes: int

    @classmethod
    def gib(cls, value: int) -> ByteSize:
        return cls(value * GIB)


@dataclass(frozen=True, slots=True)
class Duration:
    """A span in seconds."""

    seconds: float

    @classmethod
    def minutes(cls, value: float) -> Duration:
        return cls(value * 60.0)

    @classmethod
    def days(cls, value: float) -> Duration:
        return cls(value * 86400.0)


@dataclass(frozen=True, slots=True)
class FarmBudget:
    """One host allocation, in usable device bytes and decimal image bytes."""

    device: ByteSize
    image: ByteSize
    filesystem: ByteSize
    reserve: ByteSize

    def store_cap(self, slots: int) -> ByteSize:
        remaining = self.device.bytes - slots * self.image.bytes - self.reserve.bytes
        if (
            slots < 1
            or remaining <= 0
            or not 0 < self.filesystem.bytes <= self.image.bytes
        ):
            raise ValueError(f"invalid farm budget for {slots} slots: {self}")
        return ByteSize(remaining)


@dataclass(frozen=True, slots=True)
class StorageSettings:
    wsl: FarmBudget
    # Disk admission refuses a build below this free space
    # (MOLT_DISK_GUARD_HIGH_WATER_GB).
    build_floor: ByteSize
    # Reclaim runs to this free space once it starts; kache recovers to it
    # too. The gap above the floor is the hysteresis (kswapd low/high
    # watermarks) (MOLT_DISK_GUARD_TARGET_GB).
    reclaim_target: ByteSize
    # A declared-write storage class needs its bytes plus this reserve for
    # what other writers append during one admission window.
    declared_write_reserve: ByteSize
    # A guarded run starts only when its scratch volume has this much free
    # (MOLT_SCRATCH_BUDGET_GB).
    scratch_budget: ByteSize
    # The standing floor (HF-942): every Molt volume keeps this fraction
    # free; below it, entries idle at least standing_floor_idle retire.
    standing_free_fraction: float
    standing_floor_idle: Duration
    # The disk guard never touches a directory modified within this
    # (MOLT_DISK_GUARD_MIN_IDLE_MIN).
    reclaim_min_idle: Duration
    # The wall-clock ceiling on one ensure_free reclaim.
    reclaim_budget: Duration
    # A Cargo toolchain partition other than its target's newest retires
    # once idle this long.
    toolchain_partition_idle: Duration
    # kache evicts its own entries to this cap.
    kache_cap: ByteSize
    # A farm host's default and least proof_build_gb: one proof build.
    farm_proof_build: ByteSize


HOST_STORAGE = StorageSettings(
    wsl=FarmBudget(
        device=ByteSize(196_000_000_000),
        image=ByteSize(36_000_000_000),
        filesystem=ByteSize(35_115_700_224),
        reserve=ByteSize(52_000_000_000),
    ),
    build_floor=ByteSize.gib(25),
    reclaim_target=ByteSize.gib(40),
    declared_write_reserve=ByteSize.gib(1),
    scratch_budget=ByteSize.gib(4),
    standing_free_fraction=0.20,
    standing_floor_idle=Duration.days(1),
    reclaim_min_idle=Duration.minutes(15),
    reclaim_budget=Duration(20.0),
    toolchain_partition_idle=Duration.days(7),
    kache_cap=ByteSize.gib(40),
    farm_proof_build=ByteSize.gib(20),
)


def minutes_override(env: Mapping[str, str], name: str, default: Duration) -> Duration:
    """A positive number of minutes from ``name``; unset, empty, malformed or
    non-positive keeps ``default``."""
    raw = str(env.get(name, "")).strip()
    if not raw:
        return default
    try:
        value = float(raw)
    except ValueError:
        return default
    return Duration.minutes(value) if value > 0 else default


def _setting_error(
    name: str, default_bytes: int, raw_value: object, reason: str
) -> DiskCapacityError:
    from molt.disk_capacity import DISK_CAPACITY_DIAGNOSTIC_SCHEMA, DiskCapacityError

    diagnostic: dict[str, object] = {
        "schema": DISK_CAPACITY_DIAGNOSTIC_SCHEMA,
        "status": "invalid-configuration",
        "environment_variable": name,
        "configured_value": raw_value,
        "error": reason,
    }
    return DiskCapacityError(
        f"invalid {name} value {raw_value!r}: {reason}. "
        f"Set it to a positive finite number of GiB, or unset it to use the "
        f"{default_bytes / GIB:g} GiB default.",
        diagnostic,
    )


def gib_override(
    env: Mapping[str, str] | None, name: str, default: ByteSize
) -> ByteSize:
    """Parse the GiB setting ``name`` into bytes, or ``default`` when unset.

    The parser is deliberately strict and rounds fractional byte values
    upward. Invalid configuration rejects admission rather than silently
    falling back to the default.
    """

    environment = os.environ if env is None else env
    if name not in environment:
        return default
    default_bytes = default.bytes

    raw_value = environment[name]
    if not isinstance(raw_value, str):
        raise _setting_error(
            name, default_bytes, raw_value, "expected a string containing GiB"
        )
    text = raw_value.strip()
    if not text or len(text) > _MAX_CONFIG_TEXT_LENGTH:
        raise _setting_error(
            name,
            default_bytes,
            raw_value,
            "expected a positive finite decimal number of GiB",
        )
    match = _POSITIVE_DECIMAL.fullmatch(text)
    if match is None:
        raise _setting_error(
            name,
            default_bytes,
            raw_value,
            "expected a positive finite decimal number of GiB",
        )

    integer = match.group("integer")
    if integer is None:
        fractional = match.group("leading_fraction") or ""
        digits = fractional
    else:
        fractional = match.group("fraction") or ""
        digits = integer + fractional
    significant_digits = digits.lstrip("0")
    if not significant_digits:
        raise _setting_error(
            name,
            default_bytes,
            raw_value,
            "expected a positive finite decimal number of GiB",
        )
    coefficient = int(significant_digits)
    exponent = int(match.group("exponent") or "0")
    decimal_scale = len(fractional) - exponent
    numerator = coefficient * GIB

    if decimal_scale >= len(str(numerator)):
        return ByteSize(1)
    if decimal_scale >= 0:
        denominator = 10**decimal_scale
        quotient, remainder = divmod(numerator, denominator)
        required_bytes = quotient + bool(remainder)
    else:
        decimal_shift = -decimal_scale
        maximum_digits = len(str(MAX_SUPPORTED_BYTES))
        if len(str(numerator)) + decimal_shift > maximum_digits:
            raise _setting_error(
                name,
                default_bytes,
                raw_value,
                f"value exceeds the supported {MAX_SUPPORTED_BYTES}-byte range",
            )
        required_bytes = numerator * 10**decimal_shift

    if required_bytes < 1 or required_bytes > MAX_SUPPORTED_BYTES:
        raise _setting_error(
            name,
            default_bytes,
            raw_value,
            f"value exceeds the supported {MAX_SUPPORTED_BYTES}-byte range",
        )
    return ByteSize(required_bytes)
