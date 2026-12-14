"""Canonical benchmark suite and Molt argument metadata.

Benchmark runners should import these constants instead of maintaining local
copies.  Per-benchmark Molt args are keyed by the repo-relative benchmark path;
helpers normalize direct script paths and basenames at call sites.
"""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
from typing import Literal, TypedDict

from tools.benchmark_applications import applications as _applications

BENCHMARKS: tuple[str, ...] = (
    "tests/benchmarks/bench_fib.py",
    "tests/benchmarks/bench_sum.py",
    "tests/benchmarks/bench_sum_range_stop.py",
    "tests/benchmarks/bench_sum_range_bounds.py",
    "tests/benchmarks/bench_sum_list.py",
    "tests/benchmarks/bench_sum_list_hints.py",
    "tests/benchmarks/bench_min_list.py",
    "tests/benchmarks/bench_max_list.py",
    "tests/benchmarks/bench_prod_list.py",
    "tests/benchmarks/bench_struct.py",
    "tests/benchmarks/bench_attr_access.py",
    "tests/benchmarks/bench_descriptor_property.py",
    "tests/benchmarks/bench_dict_ops.py",
    "tests/benchmarks/bench_dict_views.py",
    "tests/benchmarks/bench_counter_words.py",
    "tests/benchmarks/bench_etl_orders.py",
    "tests/benchmarks/bench_list_ops.py",
    "tests/benchmarks/bench_list_slice.py",
    "tests/benchmarks/bench_tuple_index.py",
    "tests/benchmarks/bench_tuple_slice.py",
    "tests/benchmarks/bench_tuple_pack.py",
    "tests/benchmarks/bench_range_iter.py",
    "tests/benchmarks/bench_range_slice_construct.py",
    "tests/benchmarks/bench_try_except.py",
    "tests/benchmarks/bench_generator_iter.py",
    "tests/benchmarks/bench_itertools_tee.py",
    "tests/benchmarks/bench_generator_chain.py",
    "tests/benchmarks/bench_async_await.py",
    "tests/benchmarks/bench_channel_throughput.py",
    "tests/benchmarks/bench_ptr_registry.py",
    "tests/benchmarks/bench_deeply_nested_loop.py",
    "tests/benchmarks/bench_loop_invariant_shift.py",
    "tests/benchmarks/bench_masked_shift_accumulator.py",
    "tests/benchmarks/bench_csv_parse.py",
    "tests/benchmarks/bench_csv_parse_wide.py",
    "tests/benchmarks/bench_matrix_math.py",
    "tests/benchmarks/bench_bytes_find.py",
    "tests/benchmarks/bench_bytes_find_only.py",
    "tests/benchmarks/bench_bytes_rfind_only.py",
    "tests/benchmarks/bench_bytes_replace.py",
    "tests/benchmarks/bench_bytearray_find.py",
    "tests/benchmarks/bench_bytearray_replace.py",
    "tests/benchmarks/bench_str_find.py",
    "tests/benchmarks/bench_str_find_unicode.py",
    "tests/benchmarks/bench_str_find_unicode_warm.py",
    "tests/benchmarks/bench_str_split.py",
    "tests/benchmarks/bench_str_replace.py",
    "tests/benchmarks/bench_str_count.py",
    "tests/benchmarks/bench_str_count_unicode.py",
    "tests/benchmarks/bench_str_count_unicode_warm.py",
    "tests/benchmarks/bench_str_join.py",
    "tests/benchmarks/bench_str_startswith.py",
    "tests/benchmarks/bench_str_endswith.py",
    "tests/benchmarks/bench_memoryview_tobytes.py",
    "tests/benchmarks/bench_parse_msgpack.py",
    "tests/benchmarks/bench_json_roundtrip.py",
    "tests/benchmarks/bench_startup.py",
    "tests/benchmarks/bench_gc_pressure.py",
    "tests/benchmarks/bench_class_hierarchy.py",
    "tests/benchmarks/bench_set_ops.py",
    "tests/benchmarks/bench_exception_heavy.py",
    "tests/benchmarks/bench_dict_comprehension.py",
    "tests/benchmarks/bench_procedural_gen.py",
    "tests/benchmarks/bench_import_time.py",
    "tests/benchmarks/bench_import_dotted_time.py",
)

SMOKE_BENCHMARKS: tuple[str, ...] = (
    "tests/benchmarks/bench_sum.py",
    "tests/benchmarks/bench_bytes_find.py",
)

WS_BENCHMARKS: tuple[str, ...] = ("tests/benchmarks/bench_ws_wait.py",)

# Application recipes, packages, data and oracles have one catalog authority.
# They are an explicit selection; the diagnostic core remains the default.
APPLICATION_BENCHMARKS: tuple[str, ...] = tuple(app.driver for app in _applications())

DYNAMIC_BUILTIN_SLICES: tuple[str, ...] = (
    "tests/benchmarks/bench_builtin_locals_slice.py",
    "tests/benchmarks/bench_builtin_dir_slice.py",
    "tests/benchmarks/bench_builtin_import_slice.py",
    "tests/benchmarks/bench_builtin_delattr_slice.py",
)

BenchmarkExclusionKind = Literal[
    "self_timed",
    "profile_epoch",
    "diagnostic",
    "external_harness",
]


@dataclass(frozen=True)
class BenchmarkExclusion:
    kind: BenchmarkExclusionKind
    reason: str


BenchmarkSet = Literal["core", "smoke", "applications"]
PrimaryBenchmarkSuite = Literal["core", "websocket", "dynamic_builtin"]


class BenchmarkExclusionRecord(TypedDict):
    kind: BenchmarkExclusionKind
    reason: str


class BenchmarkInventoryRecord(TypedDict):
    primary_suites: dict[PrimaryBenchmarkSuite, list[str]]
    smoke: list[str]
    applications: list[str]
    exclusions: dict[str, BenchmarkExclusionRecord]


@dataclass(frozen=True)
class BenchmarkInventory:
    """Validated immutable selection metadata, without acquiring workloads."""

    primary_suites: tuple[tuple[PrimaryBenchmarkSuite, tuple[str, ...]], ...]
    smoke: tuple[str, ...]
    applications: tuple[str, ...]
    exclusions: tuple[tuple[str, BenchmarkExclusion], ...]

    def as_record(self) -> BenchmarkInventoryRecord:
        return {
            "primary_suites": {
                name: list(paths) for name, paths in self.primary_suites
            },
            "smoke": list(self.smoke),
            "applications": list(self.applications),
            "exclusions": {
                path: {"kind": exclusion.kind, "reason": exclusion.reason}
                for path, exclusion in self.exclusions
            },
        }


# Every tests/benchmarks/bench_*.py file must be owned by one primary runnable
# suite above or by this typed exclusion table. SMOKE_BENCHMARKS is a selection
# alias over BENCHMARKS, not a second ownership class.
EXCLUDED_BENCHMARKS: dict[str, BenchmarkExclusion] = {
    "tests/benchmarks/bench_exception_check.py": BenchmarkExclusion(
        "self_timed",
        "prints in-process timings, so exact output parity and outer wall time are invalid",
    ),
    "tests/benchmarks/bench_exception_typed_fields.py": BenchmarkExclusion(
        "profile_epoch",
        "allocation removal is proved by runtime profile epochs, not wall time alone",
    ),
    "tests/benchmarks/bench_generator.py": BenchmarkExclusion(
        "external_harness",
        "drives a sibling Vertigo checkout and prebuilt Molt binary instead of one script",
    ),
    "tests/benchmarks/bench_heap_canonical_cache.py": BenchmarkExclusion(
        "profile_epoch",
        "zero-allocation cache hits require runtime profile-epoch evidence",
    ),
    "tests/benchmarks/bench_method_default_binding.py": BenchmarkExclusion(
        "diagnostic",
        "its documented loop-only signal is swamped by outer process startup timing",
    ),
    "tests/benchmarks/bench_object_class_lifecycle.py": BenchmarkExclusion(
        "profile_epoch",
        "allocation and lifetime claims require the benchmark's two profile epochs",
    ),
    "tests/benchmarks/bench_weakref_native.py": BenchmarkExclusion(
        "profile_epoch",
        "cache/call/hash allocation claims require guarded profile-epoch counters",
    ),
}

MOLT_ARGS_BY_BENCH: dict[str, list[str]] = {
    "tests/benchmarks/bench_sum_list_hints.py": ["--type-hints", "trust"],
    "tests/benchmarks/bench_parse_msgpack.py": ["--stdlib-profile", "full"],
}

_BENCHMARK_ROOT = "tests/benchmarks/"
_MOLT_ARGS_BY_BASENAME = {
    Path(path).name: tuple(args) for path, args in MOLT_ARGS_BY_BENCH.items()
}


def benchmark_inventory(*, root: Path | None = None) -> BenchmarkInventory:
    """Check all local ownership declarations without activating new files.

    Application drivers come only from executable catalog recipes. External
    corpus intentions and friend workloads have separate authorities and are
    deliberately outside this inventory's denominator.
    """
    if root is None:
        root = Path(__file__).resolve().parents[1]
    primary_suites: tuple[tuple[PrimaryBenchmarkSuite, tuple[str, ...]], ...] = (
        ("core", BENCHMARKS),
        ("websocket", WS_BENCHMARKS),
        ("dynamic_builtin", DYNAMIC_BUILTIN_SLICES),
    )
    primary = [path for _, paths in primary_suites for path in paths]
    if len(primary) != len(set(primary)):
        raise ValueError("benchmark inventory has duplicate primary ownership")
    exclusions = tuple(sorted(EXCLUDED_BENCHMARKS.items()))
    excluded = {path for path, _ in exclusions}
    overlap = set(primary) & excluded
    if overlap:
        raise ValueError(f"benchmark inventory owns and excludes {sorted(overlap)}")
    discovered = {
        path.relative_to(root).as_posix()
        for path in (root / "tests" / "benchmarks").glob("bench_*.py")
        if path.is_file()
    }
    declared = set(primary) | excluded
    if discovered != declared:
        raise ValueError(
            "benchmark inventory drift: "
            f"unowned files {sorted(discovered - declared)}; "
            f"missing files {sorted(declared - discovered)}"
        )
    if len(SMOKE_BENCHMARKS) != len(set(SMOKE_BENCHMARKS)) or not set(
        SMOKE_BENCHMARKS
    ) <= set(BENCHMARKS):
        raise ValueError("smoke selection must be a unique subset of core")
    if any(not exclusion.reason.strip() for _, exclusion in exclusions):
        raise ValueError("benchmark exclusions require a reason")
    applications = tuple(app.driver for app in _applications())
    if len(applications) != len(set(applications)):
        raise ValueError("application inventory has duplicate drivers")
    for path in applications:
        if path in declared or not (root / path).is_file():
            raise ValueError(
                f"application inventory has missing or multiply owned driver {path}"
            )
    return BenchmarkInventory(
        primary_suites, SMOKE_BENCHMARKS, applications, exclusions
    )


def benchmark_set(value: str) -> BenchmarkSet:
    """Close a CLI/framework set name at the selection boundary."""
    if value == "core":
        return "core"
    if value == "smoke":
        return "smoke"
    if value == "applications":
        return "applications"
    raise ValueError(f"unknown benchmark set: {value}")


def benchmark_suite_keys(
    name: BenchmarkSet, *, inventory: BenchmarkInventory | None = None
) -> tuple[str, ...]:
    """Select one existing runnable set from validated inventory metadata."""
    if inventory is None:
        inventory = benchmark_inventory()
    if name == "smoke":
        return inventory.smoke
    if name == "applications":
        return inventory.applications
    if name == "core":
        return next(
            paths for suite, paths in inventory.primary_suites if suite == "core"
        )
    raise ValueError(f"unknown benchmark set: {name}")


def canonical_benchmark_key(script: str | Path) -> str:
    """Exact repository membership; external paths never impersonate suite keys."""
    path = Path(script).expanduser()
    root = Path(__file__).resolve().parents[1]
    if path.is_absolute():
        try:
            return path.relative_to(root).as_posix()
        except ValueError:
            return path.as_posix()
    return path.as_posix()


def molt_args_for_benchmark(script: str | Path) -> list[str]:
    """Return a fresh Molt CLI arg list for a benchmark script."""
    from tools.benchmark_applications import application_for_script

    key = canonical_benchmark_key(script)
    app = application_for_script(Path(__file__).resolve().parents[1] / key)
    if app is not None:
        return list(app.molt_args)
    args = MOLT_ARGS_BY_BENCH.get(key)
    if args is not None:
        return list(args)
    return list(_MOLT_ARGS_BY_BASENAME.get(key, ()))


def application_run_args(script: str | Path) -> list[str]:
    from tools.benchmark_applications import application_for_script

    app = application_for_script(Path(script))
    return [] if app is None else list(app.run_args)


def validate_benchmark_selection(scripts: list[Path]) -> None:
    if not scripts:
        raise ValueError("benchmark selection must be nonempty")
    missing = [str(path) for path in scripts if not path.is_file()]
    if missing:
        raise ValueError(f"benchmark selection requires source files: {missing}")
    keys = [canonical_benchmark_key(p) for p in scripts]
    # Current log publication uses stems. Reject collisions before any build.
    stems = [p.stem for p in scripts]
    physical = [p.resolve() for p in scripts]
    if any(len(set(values)) != len(values) for values in (keys, stems, physical)):
        raise ValueError("benchmark selection has colliding source, key or log names")
