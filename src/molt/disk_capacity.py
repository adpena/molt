"""Disk-capacity admission for build outputs and run scratch."""

from __future__ import annotations

from molt.typed_cache import typed_cache

from collections.abc import Callable, Generator, Iterable, Iterator, Mapping, Sequence
from contextlib import ExitStack, contextmanager
from dataclasses import dataclass, replace
from enum import StrEnum
import json
import math
import os
import re
from pathlib import Path
from molt.custody_layout import StorageClass, storage_rule
from molt.storage_settings import (
    GIB,
    HOST_STORAGE,
    MAX_SUPPORTED_BYTES,
    gib_override,
)
import shutil
import stat
import sys
import threading
from typing import TYPE_CHECKING, Literal, Protocol, assert_never

if TYPE_CHECKING:
    import ctypes

    from molt.default_paths import HotState


# The thresholds and their overrides: molt.storage_settings.
DISK_GUARD_HIGH_WATER_ENV = "MOLT_DISK_GUARD_HIGH_WATER_GB"
DISK_GUARD_TARGET_ENV = "MOLT_DISK_GUARD_TARGET_GB"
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

    def below_reclaim_target(self, path: Path, env: Mapping[str, str]) -> bool:
        """Use the admitted volume observation without another disk probe."""
        return any(
            probe.requested_path == path
            and probe.available_bytes is not None
            and probe.available_bytes < reclaim_target_bytes(env)
            for probe in self.probes
        )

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


def capacity_bytes_from_gib(value: float) -> int:
    """Convert a caller's non-negative GiB budget to bounded whole bytes."""
    byte_value = value * GIB
    if (
        not math.isfinite(byte_value)
        or byte_value < 0
        or byte_value > MAX_SUPPORTED_BYTES
    ):
        raise ValueError(
            f"capacity must be finite and non-negative, at most {MAX_SUPPORTED_BYTES} bytes"
        )
    return math.ceil(byte_value)


def minimum_headroom_bytes(
    env: Mapping[str, str] | None = None, *, hot: HotState | None = None
) -> int:
    """Return the build floor in bytes, including the selected hot reserve."""
    floor = gib_override(env, DISK_GUARD_HIGH_WATER_ENV, HOST_STORAGE.build_floor).bytes
    return floor if hot is None else max(floor, hot.reserve_bytes)


def reclaim_target_bytes(
    env: Mapping[str, str] | None = None, *, hot: HotState | None = None
) -> int:
    """Return the free space a reclaim restores, never below the build floor."""
    target = gib_override(env, DISK_GUARD_TARGET_ENV, HOST_STORAGE.reclaim_target).bytes
    return max(target, minimum_headroom_bytes(env, hot=hot))


def scratch_budget_bytes(env: Mapping[str, str] | None = None) -> int:
    """Return the free space a guarded run's scratch volume needs, in bytes."""

    return gib_override(env, SCRATCH_BUDGET_ENV, HOST_STORAGE.scratch_budget).bytes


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
    committed_bytes: int = 0,
    growth_bytes: int | None = None,
) -> DiskCapacityReceipt:
    """Require capacity on each output volume, preserving raw hot headroom.

    The one build admission (HF-1047, ``admit_build_capacity``). A refusal
    also names each other root in ``placement`` (the roots a new target of
    the same checkout could take, in the namer's order) with that root's
    measured capacity. Only the selected root is reclaimed.
    """
    result = admit_build_capacity(
        paths,
        env=env,
        artifact_root=artifact_root,
        measure_free_bytes=measure_free_bytes,
        committed_bytes=committed_bytes,
        growth_bytes=growth_bytes,
    )
    if isinstance(result, DiskCapacityReceipt):
        return result
    others = [
        shortfall.diagnostic
        for root in placement
        if (
            shortfall := build_capacity_shortfall(
                (root,),
                env=env,
                artifact_root=artifact_root,
                measure_free_bytes=measure_free_bytes,
            )
        )
        if isinstance(shortfall, DiskCapacityError)
    ]
    raise result.annotated("placement", others) if others else result


def admit_build_capacity(
    paths: Iterable[Path],
    *,
    env: Mapping[str, str] | None = None,
    artifact_root: Path | None = None,
    measure_free_bytes: FreeSpaceMeasurement | None = None,
    committed_bytes: int = 0,
    growth_bytes: int | None = None,
) -> DiskCapacityReceipt | DiskCapacityError:
    """Measure; on a shortfall reclaim that root, then measure again.

    A measured shortfall on a Molt-owned root first retires Cargo targets
    there (``molt.artifact_index``); only the second measurement refuses. The
    refusal carries the reclaim's outcome: free bytes and each kept target
    with its lease. It returns the rejection for the caller to handle.
    """
    outputs = tuple(paths)
    error = build_capacity_shortfall(
        outputs,
        env=env,
        artifact_root=artifact_root,
        measure_free_bytes=measure_free_bytes,
        committed_bytes=committed_bytes,
        growth_bytes=growth_bytes,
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
            refusal_bytes=shortfall.required_bytes,
        )
    except CollectionRefused as refused:
        return error.annotated("artifact_reclaim", {"refused": str(refused)})
    for decision in report.decisions:
        if decision.retire is not None:
            print(
                f"disk admission: retired {decision.record.path} "
                f"({decision.size_bytes} bytes, {decision.retire.value}, lease "
                f"{decision.record.lease}) for {shortfall.required_bytes} bytes "
                f"free on {shortfall.pressure_root}",
                file=sys.stderr,
            )
    second = build_capacity_shortfall(
        outputs,
        env=env,
        artifact_root=artifact_root,
        measure_free_bytes=measure_free_bytes,
        committed_bytes=committed_bytes,
        growth_bytes=growth_bytes,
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


def place_cargo_target(
    candidates: tuple[Path, ...],
    *,
    env: Mapping[str, str],
    artifact_root: Path,
    measure_free_bytes: FreeSpaceMeasurement | None = None,
) -> Path:
    """The one placement of a checkout's Cargo target, in the namer's order.

    An existing target stays where it is. A new one takes the first candidate
    with enough measured free space, then the first tier with a pending
    tombstone or eligible reclaimable target. Build admission measures the gain.
    """
    for candidate in candidates:
        if os.path.lexists(candidate):
            return candidate
    pressure = []
    for candidate in candidates:
        result = build_capacity_shortfall(
            (candidate,),
            env=env,
            artifact_root=artifact_root,
            measure_free_bytes=measure_free_bytes,
        )
        if isinstance(result, DiskCapacityReceipt):
            return candidate
        if (request := _reclaim_request(result, env)) is not None:
            shortfall, required = request
            pressure.append((candidate, shortfall, required))
    if pressure:
        from molt.artifact_index import CollectMode, collect_cargo_targets

        for candidate, shortfall, required in pressure:
            report = collect_cargo_targets(
                (shortfall.pressure_root,),
                mode=CollectMode.ELIGIBILITY,
                required_free_bytes=required,
                measure_free=measure_free_bytes,
            )
            if (
                report.free_after >= shortfall.required_bytes
                or report.pending_tombstones
                or any(decision.retire is not None for decision in report.decisions)
            ):
                return candidate
    return candidates[0]


def build_capacity_shortfall(
    paths: Iterable[Path],
    *,
    env: Mapping[str, str] | None = None,
    artifact_root: Path | None = None,
    measure_free_bytes: FreeSpaceMeasurement | None = None,
    committed_bytes: int = 0,
    growth_bytes: int | None = None,
) -> DiskCapacityReceipt | DiskCapacityError:
    """The one build-capacity predicate: the receipt, or the rejection.

    It measures and returns; it never reclaims or raises. Placement (the
    Cargo target namer) and admission both read it. A build with a measured
    ``growth_bytes`` pays that plus the declared-write reserve; an unmeasured
    one pays the build floor.
    """
    charge = (
        minimum_headroom_bytes(env)
        if growth_bytes is None
        else HOST_STORAGE.declared_write_reserve.bytes + growth_bytes
    )
    try:
        return _require_capacity(
            paths,
            required_bytes=charge + committed_bytes,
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
            floor = HOST_STORAGE.declared_write_reserve.bytes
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


def build_volume_cache_root() -> Path:
    """All participants in one device reservation must use the host binding."""
    from molt.default_paths import _default_molt_cache

    return _default_molt_cache(environ={})


class BuildVolumeHeld(DiskCapacityError):
    """Only contention for the live volume lock ends when its holder exits."""

    def __init__(self, device: int, lock: Path) -> None:
        self.lock = lock
        super().__init__(
            f"build volume {device} is reserved by a live Cargo build or another Lima admission",
            {"schema": DISK_CAPACITY_DIAGNOSTIC_SCHEMA, "device": device},
        )


@dataclass(frozen=True, order=True, slots=True)
class BuildVolume:
    """The filesystem or APFS container that supplies build capacity."""

    device: int

    @classmethod
    def at(cls, path: Path) -> BuildVolume:
        directory = _nearest_existing_directory(path.resolve())
        device = directory.stat().st_dev
        if sys.platform != "darwin":
            return cls(device)

        import plistlib
        import subprocess

        try:
            filesystem = (
                subprocess.check_output(
                    ["/bin/df", "-P", str(directory)],
                    timeout=VOLUME_RESPONSE_DEADLINE_SECONDS,
                )
                .splitlines()[1]
                .split()[0]
            )
            if not filesystem.startswith(b"/dev/disk"):
                return cls(device)
            info = plistlib.loads(
                subprocess.check_output(
                    ["/usr/sbin/diskutil", "info", "-plist", os.fsdecode(filesystem)],
                    timeout=VOLUME_RESPONSE_DEADLINE_SECONDS,
                )
            )
            container = info.get("APFSContainerReference")
            if isinstance(container, str) and re.fullmatch(r"disk[0-9]+", container):
                return cls((Path("/dev") / container).stat().st_rdev)
            if container is not None or info.get("FilesystemType") == "apfs":
                raise ValueError("APFS container identity is absent or invalid")
            return cls(device)
        except (IndexError, OSError, ValueError, subprocess.SubprocessError) as exc:
            raise DiskCapacityError(
                f"cannot identify the build capacity pool for {directory}: {exc}",
                {"schema": DISK_CAPACITY_DIAGNOSTIC_SCHEMA, "device": device},
            ) from exc

    @property
    def _lock(self) -> Path:
        from molt.default_paths import shared_cache_lock_path

        return shared_cache_lock_path(
            build_volume_cache_root(), f"build-volume-{self.device}"
        )

    def _reservations(self) -> Iterator[Path]:
        return self._lock.with_suffix(".lima").glob("*.reserved")

    def _reservation(self, commit: str, owner: str) -> Path:
        if not re.fullmatch(r"[0-9a-f]{40}", commit) or not re.fullmatch(
            r"[0-9]{8}T[0-9]{6}Z-[0-9a-f]{32}", owner
        ):
            raise ValueError(
                f"invalid farm run identity for volume reservation: {owner!r}"
            )
        return self._lock.with_suffix(".lima") / f"{commit}.{owner}.reserved"

    def lima_runs(self) -> Iterator[tuple[str, str]]:
        """Only admit keys that address exactly one run under the selected host."""
        for path in self._reservations():
            commit, _, owner = path.stem.partition(".")
            try:
                self._reservation(commit, owner)
            except ValueError:
                continue  # Unknown holds remain charged.
            yield commit, owner

    def _busy(self, owner: str) -> DiskCapacityError:
        return DiskCapacityError(
            f"build volume {self.device} is reserved by {owner}",
            {"schema": DISK_CAPACITY_DIAGNOSTIC_SCHEMA, "device": self.device},
        )

    @contextmanager
    def local_cargo(self) -> Generator[int]:
        """Hold Lima admission off; yield the bytes Lima runs reserved.

        Cargo admits above the floor plus those bounds. Refusing while any
        run held one failed 107 unrelated local build tests (2026-12-13).
        """
        from molt.file_locks import _release_file_lock, _try_acquire_file_lock

        handle = _try_acquire_file_lock(self._lock, shared=True)
        if handle is None:
            raise self._busy("Lima backing admission")
        try:
            yield self._committed_bytes()
        finally:
            _release_file_lock(handle)

    def _committed_bytes(self) -> int:
        committed = 0
        for active in self._reservations():
            try:
                reserved = int(active.read_bytes())
            except FileNotFoundError:
                # A proved-closed run can release while this admission reads.
                continue
            if reserved < 0:
                raise self._busy(f"an invalid Lima reservation at {active}")
            committed += reserved
        return committed

    def lima_room(
        self,
        path: Path,
        growth_bytes: int,
        *,
        kind: StorageClass,
        measure_free_bytes: FreeSpaceMeasurement | None = None,
    ) -> DiskCapacityReceipt:
        """Advisory for placement. Repeat under the reservation lock to admit."""
        return require_storage_capacity(
            (path,),
            kind=kind,
            additional_bytes=self._committed_bytes() + growth_bytes,
            measure_free_bytes=measure_free_bytes,
        )

    def reserve_lima(
        self,
        commit: str,
        owner: str,
        path: Path,
        growth_bytes: int,
        *,
        kind: StorageClass = "cargo-target",
        measure_free_bytes: FreeSpaceMeasurement | None = None,
    ) -> None:
        from molt.file_locks import _release_file_lock, _try_acquire_file_lock
        from molt.file_publication import atomic_write_bytes

        if growth_bytes < 0:
            raise ValueError("Lima backing growth cannot be negative")
        handle = _try_acquire_file_lock(self._lock)
        if handle is None:
            raise BuildVolumeHeld(self.device, self._lock)
        try:
            if self != BuildVolume.at(path):
                raise self._busy("a replaced backing device")
            reservation = self._reservation(commit, owner)
            self.lima_room(
                path, growth_bytes, kind=kind, measure_free_bytes=measure_free_bytes
            )
            atomic_write_bytes(
                reservation, str(growth_bytes).encode("ascii"), exclusive=True
            )
        finally:
            _release_file_lock(handle)

    def release_lima(self, commit: str, owner: str) -> None:
        self._reservation(commit, owner).unlink(missing_ok=True)


@contextmanager
def guarded_cargo_volumes(
    command: Sequence[str],
    *,
    cwd: str | os.PathLike[str] | None,
    environment: Mapping[str, str],
) -> Generator[None]:
    """Admit each compiling Cargo child at its spawn, on every host.

    A gate's own Cargo effect is unknown until it runs one, so the child, not
    the gate's toolchain list, pays (HF-1047 (1)): what its target's last
    children took (``CARGO_GROWTH_RECORD``), else the build floor. On Darwin
    the child also holds its devices against Lima admission until it closes.
    """
    from molt.cargo_execution_policy import cargo_compiles, cargo_output_paths

    with ExitStack() as stack:
        measured: tuple[Path, int] | None = None
        if cargo_compiles(command):
            root = Path.cwd() if cwd is None else Path(cwd)
            outputs = cargo_output_paths(command, cwd=root, env=environment)
            # Scratch has its own admission. A Lima image reservation competes
            # only with outputs on that same backing device.
            groups: dict[BuildVolume | None, list[Path]] = {}
            for path in outputs:
                volume = BuildVolume.at(path) if sys.platform == "darwin" else None
                groups.setdefault(volume, []).append(path)
            # A target Cargo derives from ``cwd`` is a source tree: no record.
            target = outputs[0] if outputs[0] != root.resolve() else None
            growth = None if target is None else cargo_target_growth(target)
            for volume, paths in groups.items():
                held = stack.enter_context(volume.local_cargo()) if volume else 0
                require_build_capacity(
                    paths, env=environment, committed_bytes=held, growth_bytes=growth
                )
            if target is not None:
                measured = (target, _cargo_volume_free(target))
        yield
        if measured is not None and measured[0].is_dir():
            _record_cargo_growth(*measured)


# One record per Cargo target: the free bytes each of its last
# CARGO_GROWTH_RUNS compiling children took from the volume. A child is
# charged their maximum. The record lives and ends with its target; children
# writing beside it on the same volume only raise the charge.
CARGO_GROWTH_RECORD = ".molt-cargo-growth"
CARGO_GROWTH_RUNS = 8


def _cargo_growth_runs(target: Path) -> list[int]:
    try:
        text = (target / CARGO_GROWTH_RECORD).read_text(encoding="ascii")
        return [value for value in map(int, text.split()) if value >= 0]
    except (FileNotFoundError, NotADirectoryError, ValueError):
        return []


def cargo_target_growth(target: Path) -> int | None:
    return max(_cargo_growth_runs(target), default=None)


def _cargo_volume_free(target: Path) -> int:
    return shutil.disk_usage(_nearest_existing_directory(target)).free


def _record_cargo_growth(target: Path, free_before: int) -> None:
    from molt.file_publication import atomic_write_bytes

    taken = max(0, free_before - _cargo_volume_free(target))
    runs = [*_cargo_growth_runs(target), taken][-CARGO_GROWTH_RUNS:]
    atomic_write_bytes(
        target / CARGO_GROWTH_RECORD, " ".join(map(str, runs)).encode("ascii")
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
        or not 0 <= required_bytes <= MAX_SUPPORTED_BYTES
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
                or not 0 <= important_usage_bytes <= MAX_SUPPORTED_BYTES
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


# The standing floor (HF-942, HOST_STORAGE.standing_free_fraction): APFS slows
# sharply near full, and the data volume was 96% full on 2026-11-20. Below it,
# regenerable classes and checkout state give up entries idle at least
# standing_floor_idle by last use, rechecked after each removal. The build
# floor (minimum_headroom_bytes) stays the emergency trigger of the disk
# guard's pressure reclaim; this floor is the standing policy.


class _VolumeUsage(Protocol):
    @property
    def free(self) -> int: ...
    @property
    def total(self) -> int: ...


def below_free_space_floor(
    path: Path, *, usage: Callable[[Path], _VolumeUsage] = shutil.disk_usage
) -> bool:
    """Whether ``path``'s volume holds less than the standing free fraction free."""
    try:
        observed = usage(path)
    except OSError:
        return False
    return observed.free < HOST_STORAGE.standing_free_fraction * observed.total
