"""The optimization explorer reads real objdump, nm and dyld_info shapes.

Each fixture is a small function whose loops and calls are known by
construction, written in the exact text form the tool parses.
"""

from __future__ import annotations

from pathlib import Path

import pytest

from tools import opt_explorer as opt


# An outer loop (0x10-0x34) holding an inner loop (0x14-0x24). Calls: one direct
# `bl`, one register call through `adrp`+`add`, one through a GOT slot, and one
# whose register the function never set.
ARM64 = """
/tmp/prog_molt:\tfile format mach-o arm64

Disassembly of section __TEXT,__text:

0000000100000000 <_py.prog.main>:
100000000:     \tstp\tx29, x30, [sp, #-0x10]!
100000004:     \tmov\tx19, #0x0                ; =0
100000008:     \tbl\t0x100140378 <_setenv+0x100140378>
10000000c:     \tmov\tx20, #0x0
100000010:     \tmov\tx20, #0x3
100000014:     \tadrp\tx14, 0x100008000 <_molt_other+0x10>
100000018:     \tadd\tx14, x14, #0x40
10000001c:     \tblr\tx14
100000020:     \tsubs\tx20, x20, #0x1
100000024:     \tb.ne\t0x100000014 <_py.prog.main+0x14>
100000028:     \tadrp\tx16, 0x100010000
10000002c:     \tldr\tx16, [x16, #0x8]
100000030:     \tblr\tx16
100000034:     \tcbnz\tx19, 0x100000010 <_py.prog.main+0x10>
100000038:     \tblr\tx9
10000003c:     \tret
"""

NM = """0000000100000000 T _py.prog.main
0000000100008040 t _molt_get_attr_object_ic
0000000100009000 T _molt_setup
000000010065b245 s _attr_data
"""

INDIRECT = """Indirect symbols for (__TEXT,__stubs) 1 entries
0x0000000100140378 21606 _molt_module_get_global
Indirect symbols for (__DATA_CONST,__got) 1 entries
0x0000000100010008 21606 _molt_module_get_global
"""

FIXUPS = """/tmp/prog_molt [arm64]:
    -fixups:
        segment         section          address             type   target
        __DATA_CONST    __got            0x100010008         rebase  0x100009000
        __DATA_CONST    __got            0x100010010           bind  libSystem/_malloc
"""

X86 = """
/tmp/prog_molt:\tfile format elf64-x86-64

Disassembly of section .text:

0000000000401000 <py.prog.main>:
  401000:\tpush\t%rbp
  401001:\tcall\t0x402000 <molt_add>
  401006:\tcmp\t$0x9,%eax
  401009:\tjle\t0x401001 <py.prog.main+0x1>
  40100b:\tcall\t*%rax
  40100d:\tcall\t0x403000 <setenv+0x403000>
  401012:\tret
"""


def _table() -> opt.SymbolTable:
    symbols = opt.parse_nm(NM, INDIRECT)
    return opt.SymbolTable(symbols, opt.parse_fixups(FIXUPS, symbols))


def test_symbol_sources_parse_text_symbols_and_got_targets() -> None:
    table = _table()
    assert table.symbols == {
        0x100000000: "py.prog.main",
        0x100008040: "molt_get_attr_object_ic",
        0x100009000: "molt_setup",
        0x100140378: "molt_module_get_global",
    }
    assert table.got == {
        0x100010008: "molt_setup",
        0x100010010: "malloc",
    }


def _arm(text: str = ARM64) -> opt.FunctionAnatomy:
    arch, functions = opt.parse_disassembly(text)
    assert arch == "arm64"
    return opt.analyze_function(
        arch, "py.prog.main", functions["py.prog.main"], _table()
    )


def test_arm64_calls_resolve_through_registers_and_got_slots() -> None:
    anatomy = _arm()
    assert anatomy.whole.instructions == 16
    assert anatomy.whole.calls == {
        "molt_module_get_global": 1,  # Mach-O stub, despite objdump printing setenv
        "molt_setup": 1,  # GOT slot
        "molt_get_attr_object_ic": 1,  # adrp + add
        "<indirect>": 1,  # x9 was never materialized here
    }
    # b.ne and cbnz; `ret` ends flow but is not a branch.
    assert anatomy.whole.branches == 2


@pytest.mark.parametrize("replacement", ["blr x14", "mov w14, #0", "b.eq 0x100000020"])
def test_arm64_register_target_requires_an_unbroken_local_definition(
    replacement: str,
) -> None:
    text = ARM64.replace("subs\tx20, x20, #0x1", "blr x14").replace(
        "blr\tx14", replacement
    )
    assert _arm(text).whole.calls["<indirect>"] == 2


def test_natural_loops_nest_and_count_only_their_own_blocks() -> None:
    inner, outer = _arm().loops
    assert _arm(ARM64.replace("0x100000014 <", "0x10000001c <")).loops[0].calls == {
        "<indirect>": 1
    }
    assert (inner.start, inner.end, inner.instructions) == (0x100000014, 0x100000024, 5)
    assert inner.calls == {"molt_get_attr_object_ic": 1}
    assert (outer.start, outer.end, outer.instructions) == (
        0x100000010,
        0x100000034,
        10,
    )
    assert outer.calls == {"molt_get_attr_object_ic": 1, "molt_setup": 1}


def test_x86_calls_and_backward_branches() -> None:
    arch, functions = opt.parse_disassembly(X86)
    assert arch == "x86_64"
    anatomy = opt.analyze_function(arch, "py.prog.main", functions["py.prog.main"])

    assert anatomy.whole.calls == {
        "molt_add": 1,
        "<indirect>": 1,
        "<0x403000>": 1,
    }
    (loop,) = anatomy.loops
    assert (loop.start, loop.instructions) == (0x401001, 3)
    assert loop.calls == {"molt_add": 1}


def test_cost_buckets_put_runtime_entry_before_library_ownership() -> None:
    def bucket(symbol: str, lib: str = "prog_molt") -> str:
        return opt.classify_symbol(symbol, lib, "prog_molt", "prog")

    assert bucket("py.prog.main") == "compiled code"
    assert bucket("_tlv_get_addr", "libdyld.dylib") == "runtime entry"
    assert bucket(
        "molt_runtime::concurrency::execution::RuntimeExecutionGuard::enter"
    ) == ("runtime entry")
    assert bucket("molt_dec_ref_obj") == "reference counting"
    assert bucket("_platform_memmove", "libsystem_platform.dylib") == "system libraries"
    assert bucket("molt_hash_string") == "other runtime"

    split = opt.cost_split(
        [
            {"symbol": "py.prog.main", "self_samples": 30, "lib": "prog_molt"},
            {"symbol": "molt_inc_ref_obj", "self_samples": 50, "lib": "prog_molt"},
            {"symbol": "molt_dec_ref_obj", "self_samples": 20, "lib": "prog_molt"},
        ],
        "prog_molt",
        "prog",
        {
            "py.prog.main": "py.prog.main",
            "molt_inc_ref_obj": "molt_inc_ref_obj",
            "molt_dec_ref_obj": "molt_dec_ref_obj",
        },
    )
    assert split == [("reference counting", 70, 0.7), ("compiled code", 30, 0.3)]


@pytest.mark.parametrize(
    ("symbol", "expected"),
    [
        (
            "std::thread::local::LocalKey<core::cell::RefCell<alloc::vec::Vec<FrameEntry>>>::with",
            "runtime entry",
        ),
        (
            "<std::thread::local::LocalKey<alloc::vec::Vec<FrameEntry>>>::with<fn() -> alloc::vec::Vec<u8>>",
            "runtime entry",
        ),
        ("core::ptr::drop_in_place<alloc::vec::Vec<FrameEntry>>", "other runtime"),
        (
            "<alloc::vec::Vec<molt_runtime::concurrency::GilGuard>>::len",
            "other runtime",
        ),
        ("alloc::vec::Vec<u8>::push", "other runtime"),
        (
            "helper<molt_runtime::attributes::Attr, molt_runtime::call::Call, Exception>::work",
            "other runtime",
        ),
        ("helper(alloc::vec::Vec<FrameEntry>)", "other runtime"),
        ("molt_runtime::attributes::Attr helper()", "other runtime"),
        ("helper<fn() -> alloc::vec::Vec<u8>>::work", "other runtime"),
        (
            "<fn() -> molt_runtime::attributes::Attr as core::ops::FnOnce>::call_once",
            "unresolved symbols",
        ),
        (
            "core::ops::function::FnOnce<alloc::vec::Vec<u8>>::call_once",
            "other runtime",
        ),
        ("<alloc::raw_vec::RawVecInner>::try_allocate_in", "allocation"),
        ("alloc::vec::Vec<u8>::reserve", "allocation"),
        (
            "<alloc::alloc::Global as core::alloc::Allocator>::allocate",
            "allocation",
        ),
        ("malloc", "allocation"),
        ("molt_call_bind", "call dispatch"),
        ("molt_runtime::call::CallInlineCache::lookup", "call dispatch"),
        ("helper<alloc::vec::Vec<u8>", "unresolved symbols"),
        (
            "_RNvMs4_NtNtCs760eLi01iLW_12molt_runtime11concurrency9execution",
            "unresolved symbols",
        ),
    ],
)
def test_cost_buckets_use_callable_work_not_argument_types(
    symbol: str, expected: str
) -> None:
    assert opt.classify_symbol(symbol, "prog_molt", "prog_molt", "prog") == expected


def test_profile_demangles_all_sampled_symbols_in_one_batch(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    # The tree has 6 TLS, 3 allocation and 1 unclassified self samples, even
    # when only the single hottest symbol is displayed. Its root has no self
    # samples. The existing report parser reads the real sample line forms.
    report = """Call graph:
    10 main  (in prog_molt) + 0
      6 _RN_local_key_alloc  (in prog_molt) + 0
      3 _RN_allocate  (in prog_molt) + 0
      1 _RN_work  (in prog_molt) + 0
Total number in stack:
"""
    symbols = {
        "_RN_local_key_alloc": "std::thread::local::LocalKey<alloc::vec::Vec<u8>>::with",
        "_RN_allocate": "<alloc::raw_vec::RawVecInner>::try_allocate_in",
        "_RN_work": "helper<Exception>::work",
    }
    batches = []

    def demangle(names: list[str]) -> dict[str, str]:
        batches.append(names)
        return symbols

    monkeypatch.setattr(opt, "demangle", demangle)
    text, payload = opt.render_profile(Path("prog_molt"), "prog", report, [], 1)
    assert len(batches) == 1 and set(batches[0]) == set(symbols)
    assert payload["samples"] == 10
    assert payload["buckets"] == [
        {"bucket": "runtime entry", "samples": 6, "share": 0.6},
        {"bucket": "allocation", "samples": 3, "share": 0.3},
        {"bucket": "other runtime", "samples": 1, "share": 0.1},
    ]
    assert payload["top"][0]["symbol"] == "_RN_local_key_alloc"
    assert "LocalKey<alloc::vec::Vec<u8>>::with" in text


@pytest.mark.skipif(
    not Path("/usr/bin/sample").is_file(), reason="profile needs macOS /usr/bin/sample"
)
def test_profile_samples_a_warm_second_run_not_the_first_exec(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    """A new binary's first exec pays macOS's executable scan (HF-780), which
    the sampler records as `_dyld_start` (80% of bench_gc_pressure's samples
    on 2026-11-14); the sampler attaches only to a run after the first."""
    events: list[tuple[str, object]] = []

    class Process:
        def __init__(self, pid: int) -> None:
            self.pid = pid

    pids = iter((101, 202))

    class Commands:
        def start_owned(self, argv: list[str], **_kwargs: object) -> Process:
            process = Process(next(pids))
            events.append(("start", process.pid))
            return process

        def wait_owned(self, process: Process, **_kwargs: object) -> None:
            events.append(("wait", process.pid))

        def run(self, argv: list[str], **_kwargs: object) -> None:
            events.append(("sample", int(argv[1])))

    monkeypatch.setattr(opt, "_COMMANDS", Commands())
    opt.sample_run(tmp_path / "prog", 1.0, [])

    assert events == [
        ("start", 101),
        ("wait", 101),
        ("start", 202),
        ("sample", 202),
        ("wait", 202),
    ]


def test_facts_reads_heap_refusals_eager_homes_and_final_tir() -> None:
    """The passes' own reports, as a release build prints them (2026-11-29,
    bench_struct): worker threads share lines, SROA refusals follow their
    summary, frame-home placement explains each eager word, and the LLVM
    driver prints each final TIR. Only functions matching the filter count."""
    from tools import opt_explorer

    log = "\n".join(
        [
            "MOLT_BACKEND(llvm): TIR wave 1/2 [SROA] fn=py.other.helper "
            "fixed_layout_allocations=3 candidates=0 promoted=0 ops_removed=0",
            "  root v9 REJECTED: nothrow=false escape_state=GlobalEscape",
            "[SROA] fn=py.bench_struct.main fixed_layout_allocations=2 candidates=0 "
            "promoted=0 ops_removed=0",
            "  root v46 REJECTED: nothrow=false arbitrary_heap=true finalizer=false "
            "escape_state=GlobalEscape",
            "  root v22 REJECTED: nothrow=false arbitrary_heap=true finalizer=false "
            "escape_state=GlobalEscape",
            "[TIR-PASS] py.bench_struct.main after sroa: blocks=75",
            "[S5-1.5] fn=py.bench_struct.main module=bench_struct field_loads=7 "
            "pure=4 memssa_def=3 field_region=2 forwardable_pairs=1",
            "[TIR-HOMES] word 2: write at BeforeOp(BlockId(16), 1) runs every iteration",
            "[LLVM] TIR for 'py.bench_struct.main':",
            "func @py.bench_struct.main() -> none {",
            "  ^bb0:",
            "    %22 = molt.object_new_bound %19",
            "}",
            "[LLVM] TIR for 'py.other.helper':",
            "func @py.other.helper() -> none {",
            "}",
        ]
    )

    (main,) = opt_explorer.parse_facts(log, "bench_struct.main")

    assert main.to_json()["field_loads"] == {
        "total": 7,
        "pure": 4,
        "memssa_def": 3,
        "field_region": 2,
    }
    assert (main.allocations, main.candidates, main.promoted) == (2, 0, 0)
    assert main.refusals == [
        "v46: nothrow=false arbitrary_heap=true finalizer=false escape_state=GlobalEscape",
        "v22: nothrow=false arbitrary_heap=true finalizer=false escape_state=GlobalEscape",
    ]
    assert main.eager_homes == [
        "word 2: write at BeforeOp(BlockId(16), 1) runs every iteration"
    ]
    assert main.tir[0] == "func @py.bench_struct.main() -> none {"
    assert main.tir[-1] == "}"
    assert "object_new_bound" in opt_explorer.render_facts([main], show_tir=True)
