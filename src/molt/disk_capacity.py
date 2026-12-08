"""Read-only disk-capacity admission for build outputs and run scratch."""

from __future__ import annotations

from molt.typed_cache import typed_cache

from collections.abc import Callable, Iterable, Mapping
from dataclasses import dataclass, replace
from enum import StrEnum
import json
import math
import os
from pathlib import Path
from molt.custody_layout import StorageClass, storage_rule
import re
import shutil
import stat
import sys
import threading
from typing import TYPE_CHECKING, Literal, Protocol, assert_never

if TYPE_CHECKING:
    import ctypes

    from molt.default_paths import HotState


_GIB = 1024**3
_MAX_SUPPORTED_BYTES = (1 << 63) - 1
_MAX_CONFIG_TEXT_LENGTH = 256
_POSITIVE_DECIMAL = re.compile(
    r"\+?(?:(?P<integer>[0-9]+)(?:\.(?P<fraction>[0-9]*))?"
    r"|\.(?P<leading_fraction>[0-9]+))"
    r"(?:[eE](?P<exponent>[+-]?[0-9]+))?\Z"
)

DEFAULT_MINIMUM_HEADROOM_BYTES = 25 * _GIB
# A "declared-write" storage class needs its declared bytes plus this reserve.
# The reserve covers what other writers (guard logs, receipts, records) append
# to the same volume during one admission window; it is far above any single
# evidence index and 25x below the build floor.
DECLARED_WRITE_RESERVE_BYTES = 1 * _GIB
DISK_GUARD_HIGH_WATER_ENV = "MOLT_DISK_GUARD_HIGH_WATER_GB"
# Reclaim runs to this free space once it starts: the gap above the build
# floor is the hysteresis that keeps a reclaim from freeing just enough to
# clear the floor and starting again at the next build (kswapd low/high
# watermarks). The disk guard and kache's own recovery both use it.
DEFAULT_RECLAIM_TARGET_BYTES = 40 * _GIB
DISK_GUARD_TARGET_ENV = "MOLT_DISK_GUARD_TARGET_GB"
# A guarded run starts only when its scratch volume has this much free space.
DEFAULT_SCRATCH_BUDGET_BYTES = 4 * _GIB
SCRATCH_BUDGET_ENV = "MOLT_SCRATCH_BUDGET_GB"
DISK_CAPACITY_DIAGNOSTIC_SCHEMA = "molt.disk-capacity.v2"
# A volume whose free space `statvfs` still reports can refuse every file open:
# on 2026-11-18 the USB build volume answered metadata while each open hung
# (Python retries an interrupted open, PEP 475) and three builds stalled
# silently for over an hour. Admission reads one directory entry under this
# deadline, so a stalled volume is refused with a diagnostic at the start.
VOLUME_RESPONSE_DEADLINE_SECONDS = 15.0

FreeSpaceMeasurement = Callable[[Path], int]
CapacityMeasurement = Literal["filesystem", "supplied", "darwin-important-usage"]


@dataclass(frozen=True, slots=True)
class DiskCapacityProbe:
    """One output path and the existing filesystem location measured for it."""

    requested_path: Path
    measured_path: Path | None
    free_bytes: int | None
    required_bytes: int
    error: str | None = None
    important_usage_bytes: int | None = None
    measurement: CapacityMeasurement = "filesystem"

    @property
    def available_bytes(self) -> int | None:
        return (
            self.important_usage_bytes
            if self.measurement == "darwin-important-usage"
            else self.free_bytes
        )

    @property
    def ready(self) -> bool:
        return (
            self.error is None
            and self.available_bytes is not None
            and self.available_bytes >= self.required_bytes
        )

    def as_dict(self) -> dict[str, object]:
        return {
            "requested_path": str(self.requested_path),
            "measured_path": (
                None if self.measured_path is None else str(self.measured_path)
            ),
            "free_bytes": self.free_bytes,
            "important_usage_bytes": self.important_usage_bytes,
            "available_bytes": self.available_bytes,
            "measurement": self.measurement,
            "required_bytes": self.required_bytes,
            "error": self.error,
        }


@dataclass(frozen=True, slots=True)
class DiskCapacityReceipt:
    """Successful admission with a base requirement and per-path observations."""

    required_bytes: int
    probes: tuple[DiskCapacityProbe, ...]

    def as_dict(self) -> dict[str, object]:
        return {
            "schema": DISK_CAPACITY_DIAGNOSTIC_SCHEMA,
            "status": "admitted",
            "required_bytes": self.required_bytes,
            "probes": [probe.as_dict() for probe in self.probes],
        }


class CapacityVolume(StrEnum):
    """The Molt-owned volume a capacity shortfall was measured on."""

    HOT = "hot"
    ARTIFACT = "artifact"


@dataclass(frozen=True, slots=True)
class CapacityRoots:
    """The artifact root of one admission and its bound hot mirror."""

    artifact: Path | None
    hot: HotState | None


@dataclass(frozen=True, slots=True)
class CapacityShortfall:
    """Measured low capacity with every rejection below one Molt-owned root.

    ``artifact_root`` names the custody family the collector governs;
    ``pressure_root`` is the root whose volume is short (the hot mirror or
    the artifact root itself).
    """

    volume: CapacityVolume
    artifact_root: Path
    pressure_root: Path
    required_bytes: int


class DiskCapacityError(ValueError):
    """Capacity admission rejection with a machine-readable diagnostic."""

    def __init__(
        self,
        message: str,
        diagnostic: Mapping[str, object],
        *,
        rejected: tuple[DiskCapacityProbe, ...] = (),
        roots: CapacityRoots | None = None,
    ) -> None:
        self.message = message
        self.diagnostic = dict(diagnostic)
        self.rejected = rejected
        self.roots = roots
        serialized = json.dumps(
            self.diagnostic,
            sort_keys=True,
            separators=(",", ":"),
        )
        super().__init__(f"{message} diagnostic={serialized}")

    def annotated(self, key: str, value: object) -> DiskCapacityError:
        """The same rejection with one more diagnostic fact."""
        return DiskCapacityError(
            self.message,
            {**self.diagnostic, key: value},
            rejected=self.rejected,
            roots=self.roots,
        )

    def shortfall(self) -> CapacityShortfall | None:
        """The Molt-owned root whose volume every rejection measured short.

        None when a probe failed, when no artifact root is bound, or when the
        rejections span roots or fall outside them: nothing Molt owns can
        restore that capacity.
        """
        roots = self.roots
        rejected = self.rejected
        if roots is None or roots.artifact is None or not rejected:
            return None
        if not all(
            probe.error is None
            and (available := probe.available_bytes) is not None
            and available < probe.required_bytes
            for probe in rejected
        ):
            return None
        candidates: tuple[tuple[CapacityVolume, Path], ...] = (
            () if roots.hot is None else ((CapacityVolume.HOT, roots.hot.root),)
        ) + ((CapacityVolume.ARTIFACT, roots.artifact),)
        for volume, root in candidates:
            if all(probe.requested_path.is_relative_to(root) for probe in rejected):
                return CapacityShortfall(
                    volume,
                    roots.artifact,
                    root,
                    max(probe.required_bytes for probe in rejected),
                )
        return None


def _setting_error(
    name: str, default_bytes: int, raw_value: object, reason: str
) -> DiskCapacityError:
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
        f"{default_bytes / _GIB:g} GiB default.",
        diagnostic,
    )


def capacity_bytes_from_gib(value: float) -> int:
    """Convert a caller's non-negative GiB budget to bounded whole bytes."""
    byte_value = value * _GIB
    if (
        not math.isfinite(byte_value)
        or byte_value < 0
        or byte_value > _MAX_SUPPORTED_BYTES
    ):
        raise ValueError(
            f"capacity must be finite and non-negative, at most {_MAX_SUPPORTED_BYTES} bytes"
        )
    return math.ceil(byte_value)


def minimum_headroom_bytes(
    env: Mapping[str, str] | None = None, *, hot: HotState | None = None
) -> int:
    """Return the build floor in bytes, including the selected hot reserve."""
    floor = _gib_setting_bytes(
        env, DISK_GUARD_HIGH_WATER_ENV, DEFAULT_MINIMUM_HEADROOM_BYTES
    )
    return floor if hot is None else max(floor, hot.reserve_bytes)


def reclaim_target_bytes(
    env: Mapping[str, str] | None = None, *, hot: HotState | None = None
) -> int:
    """Return the free space a reclaim restores, never below the build floor."""
    target = _gib_setting_bytes(
        env, DISK_GUARD_TARGET_ENV, DEFAULT_RECLAIM_TARGET_BYTES
    )
    return max(target, minimum_headroom_bytes(env, hot=hot))


def scratch_budget_bytes(env: Mapping[str, str] | None = None) -> int:
    """Return the free space a guarded run's scratch volume needs, in bytes."""

    return _gib_setting_bytes(env, SCRATCH_BUDGET_ENV, DEFAULT_SCRATCH_BUDGET_BYTES)


def _gib_setting_bytes(
    env: Mapping[str, str] | None, name: str, default_bytes: int
) -> int:
    """Parse one GiB setting into bytes.

    The parser is deliberately strict and rounds fractional byte values
    upward. Invalid configuration rejects admission rather than silently
    falling back to the default.
    """

    environment = os.environ if env is None else env
    if name not in environment:
        return default_bytes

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
    numerator = coefficient * _GIB

    if decimal_scale >= len(str(numerator)):
        return 1
    if decimal_scale >= 0:
        denominator = 10**decimal_scale
        quotient, remainder = divmod(numerator, denominator)
        required_bytes = quotient + bool(remainder)
    else:
        decimal_shift = -decimal_scale
        maximum_digits = len(str(_MAX_SUPPORTED_BYTES))
        if len(str(numerator)) + decimal_shift > maximum_digits:
            raise _setting_error(
                name,
                default_bytes,
                raw_value,
                f"value exceeds the supported {_MAX_SUPPORTED_BYTES}-byte range",
            )
        required_bytes = numerator * 10**decimal_shift

    if required_bytes < 1 or required_bytes > _MAX_SUPPORTED_BYTES:
        raise _setting_error(
            name,
            default_bytes,
            raw_value,
            f"value exceeds the supported {_MAX_SUPPORTED_BYTES}-byte range",
        )
    return required_bytes


def _path_sort_key(path: Path) -> str:
    return os.path.normcase(os.fspath(path))


def _nearest_existing_directory(path: Path) -> Path:
    candidate = path
    while True:
        try:
            metadata = candidate.stat()
        except (FileNotFoundError, NotADirectoryError):
            parent = candidate.parent
            if parent == candidate:
                raise FileNotFoundError(
                    f"no existing filesystem ancestor for {path}"
                ) from None
            candidate = parent
            continue
        if stat.S_ISDIR(metadata.st_mode):
            return candidate
        parent = candidate.parent
        if parent == candidate:
            raise NotADirectoryError(f"no existing directory ancestor for {path}")
        candidate = parent


def _default_measure_free_bytes(path: Path) -> int:
    return shutil.disk_usage(path).free


def volumes_under_pressure(
    artifact_root: Path, env: Mapping[str, str]
) -> tuple[CapacityShortfall, ...]:
    """Each Molt-owned volume of ``artifact_root`` below its reclaim target.

    The collector wakes at the reclaim target, above the build floor, so
    reclaim runs ahead of admission refusals (HF-1047; low and high
    watermarks). The bound hot mirror's target covers its reserve. Raw free
    space is the cheap trigger: the collector measures again before and after
    each removal. A volume that cannot be measured is not reported; admission
    refuses it with a diagnostic.
    """
    from molt.default_paths import hot_state

    hot = hot_state(artifact_root)
    candidates: list[tuple[CapacityVolume, Path, int]] = []
    if hot is not None and hot.root.is_dir():
        candidates.append(
            (CapacityVolume.HOT, hot.root, reclaim_target_bytes(env, hot=hot))
        )
    if artifact_root.is_dir():
        candidates.append(
            (CapacityVolume.ARTIFACT, artifact_root, reclaim_target_bytes(env))
        )
    shortfalls = []
    for volume, root, required in candidates:
        try:
            free = _default_measure_free_bytes(root)
        except OSError:
            continue
        if free < required:
            shortfalls.append(CapacityShortfall(volume, artifact_root, root, required))
    return tuple(shortfalls)


@typed_cache(maxsize=None)
def _darwin_capacity_api() -> tuple[ctypes.CDLL, ctypes.c_void_p]:
    """Retain only immutable ABI bindings, never an observed capacity."""
    import ctypes

    pointer = ctypes.c_void_p
    cf = ctypes.CDLL(
        "/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation"
    )
    create = cf.CFURLCreateFromFileSystemRepresentation
    create.argtypes = [pointer, ctypes.c_char_p, ctypes.c_long, ctypes.c_ubyte]
    create.restype = pointer
    copy = cf.CFURLCopyResourcePropertyForKey
    copy.argtypes = [pointer, pointer, ctypes.POINTER(pointer), ctypes.POINTER(pointer)]
    copy.restype = ctypes.c_ubyte
    get_type = cf.CFGetTypeID
    get_type.argtypes = [pointer]
    get_type.restype = ctypes.c_ulong
    number_type = cf.CFNumberGetTypeID
    number_type.argtypes = []
    number_type.restype = ctypes.c_ulong
    number_value = cf.CFNumberGetValue
    number_value.argtypes = [pointer, ctypes.c_long, pointer]
    number_value.restype = ctypes.c_ubyte
    error_code = cf.CFErrorGetCode
    error_code.argtypes = [pointer]
    error_code.restype = ctypes.c_long
    release = cf.CFRelease
    release.argtypes = [pointer]
    release.restype = None
    key = pointer.in_dll(cf, "kCFURLVolumeAvailableCapacityForImportantUsageKey")
    if not key.value:
        raise OSError("Darwin important-usage capacity key is unavailable")
    return cf, key


def _darwin_important_usage_bytes(path: Path) -> int:
    """Read Apple's allocation estimate; never purge or fall back after failure.

    CFURL.h defines this as capacity for explicitly requested, replaceable
    resources, including space the OS expects to purge. A fresh CFURL avoids
    retaining resource-value answers across admission calls.
    """
    import ctypes

    cf, key = _darwin_capacity_api()
    encoded = os.fsencode(path)
    url = cf.CFURLCreateFromFileSystemRepresentation(None, encoded, len(encoded), 1)
    if not url:
        raise OSError("Darwin capacity could not create the volume URL")
    value, error = ctypes.c_void_p(), ctypes.c_void_p()
    try:
        if not cf.CFURLCopyResourcePropertyForKey(
            url, key, ctypes.byref(value), ctypes.byref(error)
        ):
            code = cf.CFErrorGetCode(error) if error.value else None
            raise OSError(
                f"Darwin important-usage capacity query failed: CFError {code}"
            )
        if not value.value or cf.CFGetTypeID(value) != cf.CFNumberGetTypeID():
            raise ValueError("Darwin important-usage capacity is not a CFNumber")
        result = ctypes.c_int64()
        # kCFNumberSInt64Type is 4; GetValue must report an exact conversion.
        if not cf.CFNumberGetValue(value, 4, ctypes.byref(result)):
            raise ValueError("Darwin important-usage capacity is not an exact int64")
        if result.value < 0:
            raise ValueError("Darwin important-usage capacity is negative")
        return result.value
    finally:
        if value.value:
            cf.CFRelease(value)
        if error.value:
            cf.CFRelease(error)
        cf.CFRelease(url)


class VolumeUnresponsiveError(OSError):
    """The volume did not answer a directory read within the deadline."""


def _read_one_entry(directory: Path) -> None:
    from molt.input_report import probe_directory_readable

    probe_directory_readable(directory)


def _require_responsive_volume(
    directory: Path, deadline_seconds: float | None = None
) -> None:
    """Read one entry of ``directory`` within ``deadline_seconds``.

    The read runs on a daemon thread: a volume that never answers leaves the
    thread blocked in the kernel, and admission reports the stall instead of
    joining it. Nothing is created, written or removed.
    """

    if deadline_seconds is None:
        deadline_seconds = VOLUME_RESPONSE_DEADLINE_SECONDS
    outcome: list[BaseException | None] = []

    def read_one_entry() -> None:
        try:
            _read_one_entry(directory)
        except BaseException as exc:  # reported to the admitting thread
            outcome.append(exc)
        else:
            outcome.append(None)

    reader = threading.Thread(
        target=read_one_entry, name="molt-volume-response-probe", daemon=True
    )
    reader.start()
    reader.join(deadline_seconds)
    if not outcome:
        raise VolumeUnresponsiveError(
            f"{directory} did not answer a directory read within "
            f"{deadline_seconds:g} s; I/O on its volume is stalled (a pending "
            "system dialog or a hung device). Answer any open macOS alert, or "
            "eject and reconnect the volume"
        )
    if outcome[0] is not None:
        raise outcome[0]


def _probe_failure(
    requested_path: Path,
    required_bytes: int,
    error: BaseException,
    *,
    measured_path: Path | None = None,
    free_bytes: int | None = None,
    measurement: CapacityMeasurement = "filesystem",
) -> DiskCapacityProbe:
    detail = f"{type(error).__name__}: {error}"
    return DiskCapacityProbe(
        requested_path=requested_path,
        measured_path=measured_path,
        free_bytes=free_bytes,
        required_bytes=required_bytes,
        error=detail,
        measurement=measurement,
    )


def _rejection_message(
    purpose: str, remedy: str, probes: Iterable[DiskCapacityProbe]
) -> str:
    details: list[str] = []
    for probe in probes:
        if probe.error is not None:
            details.append(f"cannot measure {probe.requested_path}: {probe.error}")
        elif (
            probe.available_bytes is not None
            and probe.available_bytes < probe.required_bytes
        ):
            details.append(
                f"{probe.requested_path} has {probe.available_bytes} bytes available "
                f"by {probe.measurement} ({probe.free_bytes} bytes raw free) on "
                f"{probe.measured_path}, below the required "
                f"{probe.required_bytes} bytes"
            )
    joined = "; ".join(details)
    return f"{purpose} capacity admission rejected: {joined}. {remedy}"


_BUILD_REMEDY = (
    "Reclaim verified inactive artifacts or select an explicitly permitted "
    "build output root with enough free capacity before retrying."
)
_SCRATCH_REMEDY = (
    "Free space on that volume, select other scratch storage with "
    "MOLT_SCRATCH_STORAGE, or set MOLT_SCRATCH_BUDGET_GB to the scratch this "
    "run needs."
)


def _capacity_roots(
    env: Mapping[str, str] | None, artifact_root: Path | None
) -> CapacityRoots:
    """The resolved artifact root and its bound hot mirror, if configured."""
    from molt.default_paths import configured_artifact_root_text, hot_state

    if artifact_root is None:
        configured = configured_artifact_root_text(env)
        if configured is None:
            return CapacityRoots(None, None)
        artifact_root = Path(configured)
    artifact = artifact_root.expanduser().resolve()
    hot = hot_state(artifact)
    return CapacityRoots(
        artifact, None if hot is None else replace(hot, root=hot.root.resolve())
    )


def require_build_capacity(
    paths: Iterable[Path],
    *,
    env: Mapping[str, str] | None = None,
    artifact_root: Path | None = None,
    measure_free_bytes: FreeSpaceMeasurement | None = None,
    placement: Iterable[Path] = (),
) -> DiskCapacityReceipt:
    """Require capacity on each output volume, preserving raw hot headroom.

    The one build admission (HF-1047, ``admit_build_capacity``). A refusal
    also names each other root in ``placement`` (the roots a new target of
    the same checkout could take, in the namer's order) with that root's
    projected admission after a reclaim: free bytes and the leases that
    block it. Only the refused root is reclaimed; the others are dry runs.
    """
    result = admit_build_capacity(
        paths,
        env=env,
        artifact_root=artifact_root,
        measure_free_bytes=measure_free_bytes,
    )
    if isinstance(result, DiskCapacityReceipt):
        return result
    others = [
        diagnostic
        for root in placement
        if (
            diagnostic := _projected_admission(
                root,
                env=env,
                artifact_root=artifact_root,
                measure_free_bytes=measure_free_bytes,
                diagnose=True,
            )
        )
        is not None
    ]
    raise result.annotated("placement", others) if others else result


def admit_build_capacity(
    paths: Iterable[Path],
    *,
    env: Mapping[str, str] | None = None,
    artifact_root: Path | None = None,
    measure_free_bytes: FreeSpaceMeasurement | None = None,
) -> DiskCapacityReceipt | DiskCapacityError:
    """Measure; on a shortfall reclaim that root, then measure again.

    A measured shortfall on a Molt-owned root first retires Cargo targets
    there (``molt.artifact_index``); only the second measurement refuses. The
    refusal carries the reclaim's outcome: free bytes and each kept target
    with its lease and size. It returns the rejection; it never raises one.
    """
    outputs = tuple(paths)
    error = build_capacity_shortfall(
        outputs,
        env=env,
        artifact_root=artifact_root,
        measure_free_bytes=measure_free_bytes,
    )
    if isinstance(error, DiskCapacityReceipt):
        return error
    request = _reclaim_request(error, env)
    if request is None:
        return error
    shortfall, required = request
    from molt.artifact_index import (
        CollectionRefused,
        CollectMode,
        collect_cargo_targets,
    )

    try:
        report = collect_cargo_targets(
            (shortfall.pressure_root,),
            mode=CollectMode.APPLY,
            required_free_bytes=required,
            measure_free=measure_free_bytes,
        )
    except CollectionRefused as refused:
        return error.annotated("artifact_reclaim", {"refused": str(refused)})
    second = build_capacity_shortfall(
        outputs,
        env=env,
        artifact_root=artifact_root,
        measure_free_bytes=measure_free_bytes,
    )
    if isinstance(second, DiskCapacityReceipt):
        return second
    return second.annotated(
        "artifact_reclaim", {"root": str(shortfall.pressure_root), **report.refusal()}
    )


def _reclaim_request(
    error: DiskCapacityError, env: Mapping[str, str] | None
) -> tuple[CapacityShortfall, int] | None:
    """The root a reclaim may restore for ``error``, and the free bytes it asks."""
    shortfall = error.shortfall()
    if shortfall is None:
        return None
    hot = None if error.roots is None else error.roots.hot
    return shortfall, max(
        shortfall.required_bytes,
        reclaim_target_bytes(
            env, hot=hot if shortfall.volume is CapacityVolume.HOT else None
        ),
    )


def _projected_admission(
    root: Path,
    *,
    env: Mapping[str, str] | None,
    artifact_root: Path | None,
    measure_free_bytes: FreeSpaceMeasurement | None,
    diagnose: bool,
) -> dict[str, object] | None:
    """None when ``root`` admits a build now or after its reclaim, else why.

    The reclaim is the collector's DRY_RUN: it writes and deletes nothing.
    The refusal is the measured rejection; with ``diagnose`` it adds the dry
    run's kept targets, each with its lease and size. Sizing walks every
    kept target (12 s for 86 GiB on MoltHot), so placement never asks.
    """
    error = build_capacity_shortfall(
        (root,),
        env=env,
        artifact_root=artifact_root,
        measure_free_bytes=measure_free_bytes,
    )
    if isinstance(error, DiskCapacityReceipt):
        return None
    request = _reclaim_request(error, env)
    if request is None:
        return error.diagnostic
    shortfall, required = request
    from molt.artifact_index import CollectMode, collect_cargo_targets

    report = collect_cargo_targets(
        (shortfall.pressure_root,),
        mode=CollectMode.DRY_RUN,
        required_free_bytes=required,
        measure_free=measure_free_bytes,
    )
    if all(
        (probe.available_bytes or 0) + report.retired_bytes >= probe.required_bytes
        for probe in error.rejected
    ):
        return None
    if not diagnose:
        return error.diagnostic
    return {
        **error.diagnostic,
        "artifact_reclaim": {"root": str(shortfall.pressure_root), **report.refusal()},
    }


def place_cargo_target(
    candidates: tuple[Path, ...],
    *,
    env: Mapping[str, str],
    artifact_root: Path,
    measure_free_bytes: FreeSpaceMeasurement | None = None,
) -> Path:
    """The one placement of a checkout's Cargo target, in the namer's order.

    An existing target stays where it is. A new one takes the first candidate
    that admits it now, or would admit it once the collector reclaims that
    root (a DRY_RUN of ``admit_build_capacity``'s reclaim). Placement writes
    and deletes nothing: the Cargo launch's admission applies the reclaim,
    on the root chosen here. When none would admit it takes the first; its
    launch then refuses and names every root. Placement never refuses.
    """
    for candidate in candidates:
        if os.path.lexists(candidate):
            return candidate
    for candidate in candidates:
        if (
            _projected_admission(
                candidate,
                env=env,
                artifact_root=artifact_root,
                measure_free_bytes=measure_free_bytes,
                diagnose=False,
            )
            is None
        ):
            return candidate
    return candidates[0]


def build_capacity_shortfall(
    paths: Iterable[Path],
    *,
    env: Mapping[str, str] | None = None,
    artifact_root: Path | None = None,
    measure_free_bytes: FreeSpaceMeasurement | None = None,
) -> DiskCapacityReceipt | DiskCapacityError:
    """The one build-capacity predicate: the receipt, or the rejection.

    It measures and returns; it never reclaims or raises. Placement (the
    Cargo target namer) and admission both read it.
    """
    try:
        return _require_capacity(
            paths,
            required_bytes=minimum_headroom_bytes(env),
            purpose="build",
            remedy=_BUILD_REMEDY,
            measure_free_bytes=measure_free_bytes,
            roots=_capacity_roots(env, artifact_root),
        )
    except DiskCapacityError as error:
        return error


def require_scratch_capacity(
    paths: Iterable[Path],
    *,
    env: Mapping[str, str] | None = None,
    artifact_root: Path | None = None,
    measure_free_bytes: FreeSpaceMeasurement | None = None,
) -> DiskCapacityReceipt:
    """Require the scratch budget free on every scratch volume before a run.

    Insufficient observed capacity rejects the run before it starts. Admission
    reserves no space; concurrent allocations and estimate changes can still
    cause ENOSPC during the run.
    """

    return _require_capacity(
        paths,
        required_bytes=scratch_budget_bytes(env),
        purpose="scratch",
        remedy=_SCRATCH_REMEDY,
        measure_free_bytes=measure_free_bytes,
        roots=_capacity_roots(env, artifact_root),
    )


def require_storage_capacity(
    paths: Iterable[Path],
    *,
    kind: StorageClass,
    env: Mapping[str, str] | None = None,
    additional_bytes: int = 0,
    measure_free_bytes: FreeSpaceMeasurement | None = None,
) -> DiskCapacityReceipt:
    """Admit a typed state writer on its actual destination volume.

    The class's admission floor (``StorageRule.admission``) selects the base:
    the build headroom for classes that grow without a declared bound, or a
    small fixed reserve for classes whose writer declares its bytes. Evidence
    compaction declares the complete source before it may release any source
    bytes. This is an observation, not a reservation against concurrent
    allocators.
    """
    admission = storage_rule(kind).admission
    if additional_bytes < 0:
        raise ValueError("storage admission requires nonnegative payload bytes")
    match admission:
        case "build-headroom":
            floor = minimum_headroom_bytes(env)
        case "declared-write":
            floor = DECLARED_WRITE_RESERVE_BYTES
        case "never":
            raise ValueError(f"Molt never writes storage class {kind!r}")
        case _:
            assert_never(admission)
    return _require_capacity(
        paths,
        required_bytes=floor + additional_bytes,
        purpose=f"storage:{kind}",
        remedy=_BUILD_REMEDY,
        measure_free_bytes=measure_free_bytes,
    )


def probe_capacity(
    path: Path,
    *,
    required_bytes: int,
    measure_free_bytes: FreeSpaceMeasurement | None = None,
) -> DiskCapacityProbe:
    """Observe capacity for one caller-owned budget without creating any paths.

    Raw free capacity proves admission cheaply. Only insufficient Darwin raw
    capacity needs the OS estimate for important, replaceable resources. A
    failed estimate never falls back to a different measurement. An explicit
    supplied measurement owns the complete answer (including in tests).
    """
    if (
        not isinstance(required_bytes, int)
        or isinstance(required_bytes, bool)
        or not 0 <= required_bytes <= _MAX_SUPPORTED_BYTES
    ):
        raise ValueError("required capacity must be a non-negative int64")
    raw_path = Path(path)
    try:
        resolved = raw_path.expanduser().resolve(strict=False)
    except (OSError, RuntimeError, ValueError) as exc:
        return _probe_failure(raw_path, required_bytes, exc)
    return _measure_capacity(resolved, required_bytes, measure_free_bytes)


def _measure_capacity(
    resolved: Path,
    required_bytes: int,
    measure_free_bytes: FreeSpaceMeasurement | None,
    *,
    allow_purgeable: bool = True,
) -> DiskCapacityProbe:
    try:
        measured_path = _nearest_existing_directory(resolved)
    except (OSError, ValueError) as exc:
        return _probe_failure(resolved, required_bytes, exc)
    measurement: CapacityMeasurement = (
        "filesystem" if measure_free_bytes is None else "supplied"
    )
    measure = (
        _default_measure_free_bytes
        if measure_free_bytes is None
        else measure_free_bytes
    )
    try:
        free_bytes = measure(measured_path)
        if (
            not isinstance(free_bytes, int)
            or isinstance(free_bytes, bool)
            or free_bytes < 0
        ):
            raise ValueError("free-space measurement must be a non-negative integer")
    except Exception as exc:
        return _probe_failure(
            resolved,
            required_bytes,
            exc,
            measured_path=measured_path,
            measurement=measurement,
        )
    if measure_free_bytes is None:
        try:
            _require_responsive_volume(measured_path)
        except OSError as exc:
            return _probe_failure(
                resolved,
                required_bytes,
                exc,
                measured_path=measured_path,
                free_bytes=free_bytes,
                measurement=measurement,
            )
    important_usage_bytes = None
    if (
        allow_purgeable
        and measure_free_bytes is None
        and sys.platform == "darwin"
        and free_bytes < required_bytes
    ):
        measurement = "darwin-important-usage"
        try:
            important_usage_bytes = _darwin_important_usage_bytes(measured_path)
            if (
                not isinstance(important_usage_bytes, int)
                or isinstance(important_usage_bytes, bool)
                or not 0 <= important_usage_bytes <= _MAX_SUPPORTED_BYTES
            ):
                raise ValueError(
                    "Darwin important-usage capacity must be a non-negative int64"
                )
        except Exception as exc:
            return _probe_failure(
                resolved,
                required_bytes,
                exc,
                measured_path=measured_path,
                free_bytes=free_bytes,
                measurement=measurement,
            )
    return DiskCapacityProbe(
        requested_path=resolved,
        measured_path=measured_path,
        free_bytes=free_bytes,
        required_bytes=required_bytes,
        important_usage_bytes=important_usage_bytes,
        measurement=measurement,
    )


def _require_capacity(
    paths: Iterable[Path],
    *,
    required_bytes: int,
    purpose: str,
    remedy: str,
    measure_free_bytes: FreeSpaceMeasurement | None,
    roots: CapacityRoots | None = None,
) -> DiskCapacityReceipt:
    """Require ``required_bytes`` free on the filesystem of every path.

    This function only resolves paths, reads filesystem metadata, and samples
    free space. It never creates directories, reclaims storage, invokes
    another process, or honors a test/runtime bypass.
    """

    resolved_paths: dict[str, Path] = {}
    resolution_failures: list[DiskCapacityProbe] = []
    for requested in paths:
        raw_path = Path(requested)
        try:
            resolved = raw_path.expanduser().resolve(strict=False)
        except (OSError, RuntimeError, ValueError) as exc:
            resolution_failures.append(_probe_failure(raw_path, required_bytes, exc))
            continue
        resolved_paths.setdefault(_path_sort_key(resolved), resolved)

    if not resolved_paths and not resolution_failures:
        diagnostic: dict[str, object] = {
            "schema": DISK_CAPACITY_DIAGNOSTIC_SCHEMA,
            "status": "rejected",
            "required_bytes": required_bytes,
            "probes": [],
            "error": f"no {purpose} paths were supplied",
        }
        raise DiskCapacityError(
            f"{purpose} capacity admission requires at least one path.",
            diagnostic,
        )

    probes = sorted(
        resolution_failures,
        key=lambda probe: _path_sort_key(probe.requested_path),
    )
    hot = None if roots is None else roots.hot
    for resolved in sorted(resolved_paths.values(), key=_path_sort_key):
        on_hot_root = hot is not None and resolved.is_relative_to(hot.root)
        probes.append(
            _measure_capacity(
                resolved,
                max(required_bytes, hot.reserve_bytes)
                if on_hot_root and hot is not None
                else required_bytes,
                measure_free_bytes,
                allow_purgeable=not on_hot_root,
            )
        )

    probes.sort(key=lambda probe: _path_sort_key(probe.requested_path))
    rejected = tuple(probe for probe in probes if not probe.ready)
    if rejected:
        diagnostic = {
            "schema": DISK_CAPACITY_DIAGNOSTIC_SCHEMA,
            "status": "rejected",
            "required_bytes": required_bytes,
            "probes": [probe.as_dict() for probe in probes],
        }
        raise DiskCapacityError(
            _rejection_message(purpose, remedy, rejected),
            diagnostic,
            rejected=rejected,
            roots=roots,
        )

    return DiskCapacityReceipt(required_bytes=required_bytes, probes=tuple(probes))


# The capacity floor (HF-942): every Molt volume keeps at least this fraction
# free. APFS slows sharply near full, and the data volume was 96% full on
# 2026-11-20. Below it, regenerable classes and checkout state give up entries
# idle at least FLOOR_MIN_IDLE_S by last use, rechecked after each removal.
# The headroom above (minimum_headroom_bytes) stays the emergency trigger of
# the disk guard's pressure reclaim; this floor is the standing policy.
FREE_SPACE_FLOOR = 0.20
FLOOR_MIN_IDLE_S = 86400.0


class _VolumeUsage(Protocol):
    @property
    def free(self) -> int: ...
    @property
    def total(self) -> int: ...


def below_free_space_floor(
    path: Path, *, usage: Callable[[Path], _VolumeUsage] = shutil.disk_usage
) -> bool:
    """Whether ``path``'s volume holds less than ``FREE_SPACE_FLOOR`` free."""
    try:
        observed = usage(path)
    except OSError:
        return False
    return observed.free < FREE_SPACE_FLOOR * observed.total
