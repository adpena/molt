#!/usr/bin/env python3
"""Optimization explorer: what Molt emitted for a program, and where its time goes.

Commands:
  passes   Follow one function through a Rust compiler profile. Select the
           function at compile time with MOLT_TIR_TRACE_FUNC for full TIR.
  anatomy  Machine-code anatomy of each compiled function in a symbolized native
           build: instructions, branches and calls by callee, for the whole
           function and for each loop (a backward branch marks a loop body).
  facts    Why a function's objects stay on the heap and its frame homes stay
           eager: build once (fresh cache, one-shot backend, LLVM) with the
           passes' own reports on, and print per function the fixed-layout
           allocations SROA saw with each refusal, the home words placement
           kept eager with its reason, the typed-slot field loads by MemorySSA
           class (pure use or Def), and the final TIR (design 79).
  refusals Partial escape's declined allocations over the whole program, by
           allocation kind and reason (a declined tuple or dict without a
           release proof names why), with the release-observability report:
           build once with every function traced, or read `--log`.
  displays Executed tuple, dict and set displays per loop under CPython (the
           semantic oracle), by the bytecode that consumes each (isinstance
           tuple, except tuple, return, call argument...); with `--refusals
           LOG`, joined by function to partial escape's refusals. The
           program runs twice with argv[-1] = each `--loops` count.
  profile  Sample one run (macOS `/usr/bin/sample`) and split self time into
           cost buckets: compiled code, runtime entry, reference counting,
           allocation, attribute access, call dispatch, exceptions, other
           runtime and system libraries; list the hottest symbols and, on
           request, the direct callers of a symbol.

The input is a Python file, which this tool builds with symbols kept, or an
existing binary. Compiled functions are the symbols `<module>__<qualname>`;
`--module` names the module (default: the input file's stem).

Usage:
    python3 tools/opt_explorer.py anatomy prog.py [--function REGEX] [--json]
    python3 tools/opt_explorer.py facts prog.py --function main [--json]
    python3 tools/opt_explorer.py refusals prog.py [--log LOG] [--json] [-- BUILD_ARGS]
    python3 tools/opt_explorer.py displays prog.py --loops 1 3 [--refusals LOG] [-- ARGS]
    python3 tools/opt_explorer.py profile prog.py [--callers SYMBOL] [--json]
"""

from __future__ import annotations

import argparse
import contextlib
import dis
import json
import os
import re
import subprocess
import sys
import tempfile
from collections import Counter
from collections.abc import Iterable, Mapping
from dataclasses import dataclass, field
from enum import StrEnum
from pathlib import Path

_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)

from molt.compiled_symbols import module_function_prefix  # noqa: E402
from tools import sample_profile  # noqa: E402
from tools.command_execution import CommandExecutor  # noqa: E402

ROOT = Path(__file__).resolve().parents[1]
_COMMANDS = CommandExecutor.for_file(__file__, stem="MOLT_BENCH")

_HEADER = re.compile(r"^[0-9a-fA-F]+ <(.+)>:$")
_INSN = re.compile(r"^\s*([0-9a-fA-F]+):\s+(\S+)\s*(.*)$")
_ADDRESS = re.compile(r"(?<![#+\w])0x([0-9a-fA-F]+)")
_TARGET_SYMBOL = re.compile(r"<([^>+]+)>")
_ARM64_BRANCHES = frozenset({"b", "br", "cbz", "cbnz", "tbz", "tbnz"})
_ARM64_INDIRECT_CALLS = frozenset({"blr", "blraa", "blraaz", "blrab", "blrabz"})


class CostBucket(StrEnum):
    COMPILED = "compiled code"
    ENTRY = "runtime entry"
    REFCOUNT = "reference counting"
    ALLOCATION = "allocation"
    ATTRIBUTE = "attribute access"
    CALL = "call dispatch"
    EXCEPTION = "exceptions"
    SYSTEM = "system libraries"
    OTHER = "other runtime"
    UNRESOLVED = "unresolved symbols"


# Ordered callable-path hints, after demangling and removing generic arguments.
# A type argument describes an instantiation, not the work the function does.
COST_BUCKETS: tuple[tuple[CostBucket, tuple[str, ...]], ...] = (
    (
        CostBucket.ENTRY,
        (
            "tlv_get_addr",
            "RuntimeExecutionGuard",
            "GilGuard",
            "RUNTIME_EXECUTION_LEASE",
            "runtime_state_for_gil",
            "touch_tls_guard",
            "concurrency",
            "thread::local",
            "state::tls::",
        ),
    ),
    (CostBucket.REFCOUNT, ("inc_ref", "dec_ref")),
    (
        CostBucket.ALLOCATION,
        ("heap_lifecycle", "take_best_buffer"),
    ),
    (
        CostBucket.ATTRIBUTE,
        (
            "attr",
            "field_sites",
            "field_storage",
            "accessors",
            "class_lookup",
            "instance_dict",
            "shape_id",
            "class_shape",
        ),
    ),
    (
        CostBucket.CALL,
        (
            "molt_call",
            "molt_function",
            "::call::",
            "frame_binding",
            "trampoline",
            "invocation",
        ),
    ),
    (CostBucket.EXCEPTION, ("exception",)),
)
_MANGLED_SYMBOL = re.compile(r"^(?:_+(?:R[0-9]*[CNMXYIB]|Z)|\?)")
_ALLOCATION_ACTION = re.compile(
    r"(?:^|_)(?:alloc|allocate|dealloc|deallocate|realloc|malloc|calloc|free)(?:_|$)"
)


@dataclass(frozen=True)
class Insn:
    address: int
    mnemonic: str
    operands: str


@dataclass
class Region:
    start: int
    end: int
    instructions: int = 0
    branches: int = 0
    calls: Counter[str] = field(default_factory=Counter)

    def to_json(self) -> dict:
        return {
            "start": hex(self.start),
            "end": hex(self.end),
            "instructions": self.instructions,
            "branches": self.branches,
            "calls": dict(self.calls.most_common()),
        }


@dataclass
class FunctionAnatomy:
    name: str
    whole: Region
    loops: list[Region]

    def to_json(self) -> dict:
        return {
            "name": self.name,
            **self.whole.to_json(),
            "loops": [loop.to_json() for loop in self.loops],
        }


def parse_disassembly(text: str) -> tuple[str, dict[str, list[Insn]]]:
    """(architecture, instructions by function) from `objdump -d` output."""
    arch = "unknown"
    functions: dict[str, list[Insn]] = {}
    current: list[Insn] | None = None
    for line in text.splitlines():
        if "file format" in line:
            fmt = line.rsplit("file format", 1)[1].strip()
            if "arm64" in fmt or "aarch64" in fmt:
                arch = "arm64"
            elif "x86-64" in fmt or "x86_64" in fmt:
                arch = "x86_64"
            continue
        if match := _HEADER.match(line.strip()):
            current = functions.setdefault(_plain_symbol(match.group(1)), [])
            continue
        if current is not None and (match := _INSN.match(line)):
            mnemonic = match.group(2)
            operands = match.group(3).split(";", 1)[0].strip()
            current.append(Insn(int(match.group(1), 16), mnemonic, operands))
    return arch, functions


def _plain_symbol(name: str) -> str:
    """A symbol without the Mach-O leading underscore."""
    return name[1:] if name.startswith("_") else name


_ARM64_ENDS = frozenset({"b", "br", "ret", "retaa", "retab"})
_X86_ENDS = frozenset({"jmp", "jmpq", "ret", "retq"})
_REGISTER = re.compile(r"^[xw](\d+)$")
_IMMEDIATE = re.compile(r"#(-?0x[0-9a-fA-F]+|-?\d+)")


def _is_call(arch: str, insn: Insn) -> bool:
    if arch == "arm64":
        return insn.mnemonic == "bl" or insn.mnemonic in _ARM64_INDIRECT_CALLS
    return insn.mnemonic in {"call", "callq"}


def _is_branch(arch: str, insn: Insn) -> bool:
    if arch == "arm64":
        return insn.mnemonic in _ARM64_BRANCHES or insn.mnemonic.startswith("b.")
    return insn.mnemonic.startswith("j")


def _ends_flow(arch: str, insn: Insn) -> bool:
    """No fallthrough: an unconditional branch or a return."""
    if arch == "arm64":
        return insn.mnemonic in _ARM64_ENDS
    return insn.mnemonic in _X86_ENDS


def _branch_target(insn: Insn) -> int | None:
    targets = _ADDRESS.findall(insn.operands)
    return int(targets[-1], 16) if targets else None


def _immediate(text: str) -> int:
    match = _IMMEDIATE.search(text)
    return int(match.group(1), 0) if match else 0


@dataclass
class SymbolTable:
    """Address to symbol for direct and register-materialized call targets."""

    symbols: dict[int, str] = field(default_factory=dict)
    got: dict[int, str] = field(default_factory=dict)

    def name(self, address: int) -> str:
        return self.symbols.get(address, f"<{address:#x}>")


def _callees(arch: str, insns: list[Insn], table: SymbolTable) -> list[str | None]:
    """The callee of each instruction (None for non-calls).

    On arm64 a call through a register is resolved when the function itself
    materialized the address: `adrp` + `add`, or `adrp` + `ldr` from a GOT slot.
    """
    out: list[str | None] = []
    registers: dict[str, int] = {}
    for insn in insns:
        operands = [part.strip() for part in insn.operands.split(",")]
        if arch == "arm64" and insn.mnemonic == "adrp" and len(operands) >= 2:
            page = _ADDRESS.search(operands[1])
            if page:
                registers[operands[0]] = int(page.group(1), 16)
        elif arch == "arm64" and insn.mnemonic == "add" and len(operands) == 3:
            if operands[1] in registers and operands[2].startswith("#"):
                registers[operands[0]] = registers[operands[1]] + _immediate(
                    operands[2]
                )
            else:
                registers.pop(operands[0], None)
        elif arch == "arm64" and insn.mnemonic == "ldr" and len(operands) >= 2:
            base = operands[1].strip("[]! ")
            slot = registers.get(base)
            registers.pop(operands[0], None)
            if slot is not None:
                slot += _immediate(insn.operands.split("[", 1)[-1])
                if slot in table.got:
                    registers[operands[0]] = -slot  # negative marks a GOT slot
        if not _is_call(arch, insn):
            if arch == "arm64" and operands and _REGISTER.match(operands[0] or ""):
                if insn.mnemonic not in {"adrp", "add", "ldr"}:
                    registers.pop(operands[0], None)
            out.append(None)
            continue
        if direct := _ADDRESS.match(insn.operands):
            address = int(direct.group(1), 16)
            # Ignore nearest-symbol offsets, including Mach-O's bogus setenv+VA.
            label = _TARGET_SYMBOL.search(insn.operands)
            fallback = _plain_symbol(label[1]) if label else f"<{address:#x}>"
            out.append(table.symbols.get(address, fallback))
        elif arch == "arm64" and operands[0] in registers:
            value = registers[operands[0]]
            out.append(table.got[-value] if value < 0 else table.name(value))
        else:
            out.append("<indirect>")
    return out


def _blocks(arch: str, insns: list[Insn]) -> tuple[list[int], dict[int, set[int]]]:
    """Basic-block leaders (instruction indexes) and successor edges."""
    index_of = {insn.address: i for i, insn in enumerate(insns)}
    leaders = {0}
    for i, insn in enumerate(insns):
        if _is_branch(arch, insn):
            target = _branch_target(insn)
            if target in index_of:
                leaders.add(index_of[target])
            if i + 1 < len(insns):
                leaders.add(i + 1)
    ordered = sorted(leaders)
    successors: dict[int, set[int]] = {}
    for position, start in enumerate(ordered):
        end = ordered[position + 1] if position + 1 < len(ordered) else len(insns)
        last = insns[end - 1]
        edges: set[int] = set()
        if _is_branch(arch, last):
            target = _branch_target(last)
            if target in index_of:
                edges.add(index_of[target])
        if not _ends_flow(arch, last) and end < len(insns):
            edges.add(end)
        successors[start] = edges
    return ordered, successors


def _natural_loops(
    leaders: list[int], successors: dict[int, set[int]]
) -> list[tuple[int, set[int]]]:
    """(header, member blocks) for each loop, from dominators and back edges."""
    entry = leaders[0]
    predecessors: dict[int, set[int]] = {block: set() for block in leaders}
    for block, targets in successors.items():
        for target in targets:
            predecessors[target].add(block)
    everything = set(leaders)
    dominators = {block: set(everything) for block in leaders}
    dominators[entry] = {entry}
    changed = True
    while changed:
        changed = False
        for block in leaders[1:]:
            preds = [dominators[p] for p in predecessors[block]]
            new = (set.intersection(*preds) if preds else set()) | {block}
            if new != dominators[block]:
                dominators[block] = new
                changed = True
    loops: dict[int, set[int]] = {}
    for block, targets in successors.items():
        for header in targets:
            if header in dominators[block]:
                body = loops.setdefault(header, {header})
                work = [block]
                while work:
                    node = work.pop()
                    if node not in body:
                        body.add(node)
                        work.extend(predecessors[node])
    return sorted(loops.items())


def _region(
    arch: str,
    insns: list[Insn],
    callees: list[str | None],
    indexes: list[int],
) -> Region:
    region = Region(insns[indexes[0]].address, insns[indexes[-1]].address)
    for i in indexes:
        region.instructions += 1
        if (callee := callees[i]) is not None:
            region.calls[callee] += 1
        elif _is_branch(arch, insns[i]):
            region.branches += 1
    return region


def analyze_function(
    arch: str, name: str, insns: list[Insn], table: SymbolTable | None = None
) -> FunctionAnatomy:
    """Counts for the whole function and for each natural loop."""
    if not insns:
        return FunctionAnatomy(name, Region(0, 0), [])
    callees = _callees(arch, insns, table or SymbolTable())
    whole = _region(arch, insns, callees, list(range(len(insns))))
    leaders, successors = _blocks(arch, insns)
    bounds = {
        start: (leaders[i + 1] if i + 1 < len(leaders) else len(insns))
        for i, start in enumerate(leaders)
    }
    loops = []
    for _header, members in _natural_loops(leaders, successors):
        indexes = sorted(i for block in members for i in range(block, bounds[block]))
        loops.append(_region(arch, insns, callees, indexes))
    loops.sort(key=lambda loop: loop.instructions)
    return FunctionAnatomy(name, whole, loops)


def _callable_path(symbol: str) -> str | None:
    """A readable callable path without template arguments or signature types.

    Preserve the self type in Rust's `<Self as Trait>::method` spelling, while
    removing its nested generic arguments. This is a linear, non-recursive
    projection, not a demangler. Unreadable or unbalanced names stay unresolved.
    """
    symbol = symbol.strip()
    if _MANGLED_SYMBOL.match(symbol):
        return None
    path: list[str] = []
    depth = 0
    qualified_self = False
    callable_start = 0
    for index, char in enumerate(symbol):
        if char == "<":
            if index == 0:
                qualified_self = True
            depth += 1
            continue
        if char == ">" and (index == 0 or symbol[index - 1] != "-"):
            if depth == 0:
                return None
            depth -= 1
            if depth == 0:
                qualified_self = False
            continue
        if char == "(":
            if depth == 0:
                break
            if qualified_self and depth == 1:
                # A function/tuple self type does not identify the callable's
                # implementation by the types in its signature.
                return None
        if depth == 0 or (qualified_self and depth == 1):
            path.append(char)
            if char.isspace() and depth == 0:
                # C++ demanglers can print a return type before the callable.
                # Spaces inside a qualified Rust self type remain its path.
                callable_start = len(path)
    if depth:
        return None
    return "".join(path[callable_start:]).strip() or None


def classify_symbol(
    symbol: str, lib: str | None, binary: str, module: str
) -> CostBucket:
    """A callable-name hint for one frame, never an allocation/entry proof."""
    path = _callable_path(symbol)
    if path is None:
        return CostBucket.UNRESOLVED
    if _plain_symbol(path).startswith(module_function_prefix(module)):
        return CostBucket.COMPILED
    leaf = path.rsplit("::", 1)[-1]
    # Patterns first: `_tlv_get_addr` lives in libdyld but is runtime entry.
    for bucket, patterns in COST_BUCKETS:
        if any(pattern in path for pattern in patterns):
            return bucket
        if bucket is CostBucket.ALLOCATION and (
            _ALLOCATION_ACTION.search(leaf)
            or (
                path.startswith("alloc::")
                and leaf.startswith(("grow", "reserve", "try_reserve"))
            )
        ):
            return bucket
    if lib is not None and lib != binary:
        return CostBucket.SYSTEM
    return CostBucket.OTHER


def cost_split(
    leaders: list[dict], binary: str, module: str, names: Mapping[str, str]
) -> list[tuple[CostBucket, int, float]]:
    """(bucket, samples, share) for every bucket with samples, heaviest first."""
    totals: Counter[CostBucket] = Counter()
    for row in leaders:
        totals[
            classify_symbol(names[row["symbol"]], row.get("lib"), binary, module)
        ] += row["self_samples"]
    grand = sum(totals.values()) or 1
    return [(bucket, n, n / grand) for bucket, n in totals.most_common()]


def build_symbolized(source: Path, out_dir: Path) -> Path:
    """Build `source` as a release binary that keeps its symbols."""
    env = dict(os.environ, MOLT_KEEP_SYMBOLS="1")
    command = [sys.executable, "-m", "molt.cli", "build", "--build-profile", "release"]
    _COMMANDS.run(
        [*command, "--out-dir", str(out_dir), str(source)],
        env=env,
        check=True,
        timeout=3600,
    )
    binary = out_dir / f"{source.stem}_molt"
    if not binary.is_file():
        raise SystemExit(f"opt_explorer: the build produced no binary at {binary}")
    return binary


_SROA_SUMMARY = re.compile(
    r"\[SROA\] fn=(?P<function>\S+) fixed_layout_allocations=(?P<allocations>\d+) "
    r"candidates=(?P<candidates>\d+) promoted=(?P<promoted>\d+)"
)
_SROA_REFUSAL = re.compile(r"^\s+root (?P<value>v\d+) REJECTED: (?P<reason>.*?)\s*$")
_HOME_REASON = re.compile(r"\[TIR-HOMES\] (?P<reason>.*?)\s*$")
_TIR_HEADER = re.compile(r"\[LLVM\] TIR for '(?P<function>[^']+)':\s*$")
_FIELD_LOADS = re.compile(
    r"\[S5-1\.5\] fn=(?P<function>\S+) module=\S+ field_loads=(?P<loads>\d+) "
    r"pure=(?P<pure>\d+) memssa_def=(?P<defs>\d+) field_region=(?P<field>\d+)"
)


@dataclass
class FunctionFacts:
    """One function's heap and frame-home facts, from the passes' own reports."""

    function: str
    allocations: int = 0
    candidates: int = 0
    promoted: int = 0
    # Typed-slot field loads: total, MemorySSA pure uses, MemorySSA Defs, and
    # loads `typed_slot_access` refined to a physical Field region.
    field_loads: tuple[int, int, int, int] | None = None
    refusals: list[str] = field(default_factory=list)
    eager_homes: list[str] = field(default_factory=list)
    tir: list[str] = field(default_factory=list)

    def to_json(self) -> dict[str, object]:
        return {
            "function": self.function,
            "allocations": self.allocations,
            "candidates": self.candidates,
            "promoted": self.promoted,
            "field_loads": (
                dict(
                    zip(
                        ("total", "pure", "memssa_def", "field_region"),
                        self.field_loads,
                        strict=True,
                    )
                )
                if self.field_loads is not None
                else None
            ),
            "refusals": self.refusals,
            "eager_homes": self.eager_homes,
            "tir": "\n".join(self.tir),
        }


def parse_facts(log: str, function: str) -> list[FunctionFacts]:
    """The facts of every compiled function whose name contains ``function``.

    SROA prints a summary per function and one line per refused root after it;
    frame-home placement explains each eager word of the traced function; the
    LLVM driver prints each function's final TIR. Worker threads may share an
    output line, so a summary or header is found anywhere in a line.
    """
    facts: dict[str, FunctionFacts] = {}
    current: FunctionFacts | None = None
    in_tir: FunctionFacts | None = None
    for line in log.splitlines():
        if in_tir is not None:
            in_tir.tir.append(line)
            if line == "}":
                in_tir = None
            continue
        if header := _TIR_HEADER.search(line):
            name = header["function"]
            in_tir = (
                facts.setdefault(name, FunctionFacts(name))
                if function in name
                else None
            )
            continue
        if summary := _SROA_SUMMARY.search(line):
            name = summary["function"]
            current = None
            if function in name:
                current = facts.setdefault(name, FunctionFacts(name))
                current.allocations = int(summary["allocations"])
                current.candidates = int(summary["candidates"])
                current.promoted = int(summary["promoted"])
            continue
        if loads := _FIELD_LOADS.search(line):
            name = loads["function"]
            if function in name:
                facts.setdefault(name, FunctionFacts(name)).field_loads = (
                    int(loads["loads"]),
                    int(loads["pure"]),
                    int(loads["defs"]),
                    int(loads["field"]),
                )
            continue
        if (refusal := _SROA_REFUSAL.match(line)) and current is not None:
            current.refusals.append(f"{refusal['value']}: {refusal['reason']}")
            continue
        current = None
        if reason := _HOME_REASON.search(line):
            for found in facts.values():
                if function in found.function:
                    found.eager_homes.append(reason["reason"])
    return sorted(facts.values(), key=lambda found: found.function)


def build_facts(source: Path, function: str, out_dir: Path) -> str:
    """Build ``source`` with the heap and home reports on; return the log."""
    cache = out_dir / "cache"
    cache.mkdir(parents=True, exist_ok=True)
    env = dict(
        os.environ,
        MOLT_CACHE=str(cache),
        MOLT_BACKEND_DAEMON="0",
        MOLT_SROA_REPORT="1",
        MOLT_MEMGVN_REPORT="1",
        MOLT_TIR_TRACE_FUNC=function,
        MOLT_TIR_DUMP="1",
    )
    command = [sys.executable, "-m", "molt.cli", "build", "--build-profile", "release"]
    result = _COMMANDS.run(
        [
            *command,
            "--backend",
            "llvm",
            "--verbose",
            "--out-dir",
            str(out_dir),
            str(source),
        ],
        env=env,
        capture_output=True,
        text=True,
        check=True,
        timeout=3600,
        encoding="utf-8",
    )
    return (result.stdout or "") + (result.stderr or "")


_PEA_REFUSAL = re.compile(
    r"\[TIR-PEA\] (?P<function>\S+) (?P<site>\(BlockId\(\d+\), \d+\)) "
    r"(?P<kind>\w*): refused: (?P<reason>[^\[]*?)\s*$"
)
_HANDLER_BLOCK = re.compile(r" at BlockId\(\d+\)")
_RELEASE_REPORT = "[release_observability] "


@dataclass
class Refusals:
    """Partial escape's declined allocations, one per (function, site)."""

    sites: dict[tuple[str, str], tuple[str, str]] = field(default_factory=dict)
    report: Counter[str] = field(default_factory=Counter)
    # Trace lines another writer's output split: counted, never guessed.
    unreadable: int = 0

    def table(self) -> Counter[tuple[str, str]]:
        return Counter(self.sites.values())

    def to_json(self) -> dict[str, object]:
        return {
            "sites": len(self.sites),
            "unreadable": self.unreadable,
            "refusals": [
                {"kind": kind, "reason": reason, "sites": count}
                for (kind, reason), count in self.table().most_common()
            ],
            "release_observability": dict(self.report),
        }


def parse_refusals(lines: Iterable[str]) -> Refusals:
    """Every `[TIR-PEA]` refusal and `[release_observability]` report line.

    A pass may run more than once on a function; the last refusal of a site
    counts. A handler's block id differs per function, so it is dropped.
    """
    found = Refusals()
    for raw in lines:
        line = raw.rstrip("\n")
        if line.startswith(_RELEASE_REPORT):
            found.report[line.removeprefix(_RELEASE_REPORT)] += 1
        elif "[TIR-PEA]" in line:
            if (match := _PEA_REFUSAL.search(line)) is None:
                found.unreadable += 1
                continue
            reason = _HANDLER_BLOCK.sub("", match["reason"])
            found.sites[(match["function"], match["site"])] = (match["kind"], reason)
    return found


def build_refusals(source: Path, out_dir: Path, build_args: list[str]) -> Path:
    """Build ``source`` with every function's partial-escape trace; return the log.

    The backend runs in this process with a fresh cache: the daemon relays
    only the last MiB of its log, and a cached function is not compiled, so
    neither would show every site. Decisions are the same either way.
    """
    cache = out_dir / "cache"
    cache.mkdir(parents=True, exist_ok=True)
    log = out_dir / "build.log"
    env = dict(
        os.environ,
        MOLT_CACHE=str(cache),
        MOLT_BACKEND_DAEMON="0",
        MOLT_TIR_TRACE_FUNC="1",
        MOLT_INLINE_STATS="1",
    )
    command = [sys.executable, "-m", "molt.cli", "build", "--build-profile", "release"]
    _COMMANDS.run(
        [*command, "--backend", "llvm", "--verbose", "--out-dir", str(out_dir)]
        + [*build_args, str(source)],
        env=env,
        capture_output=True,
        stdout_capture_path=out_dir / "build.stdout",
        stderr_capture_path=log,
        capture_tail_bytes=1 << 16,
        check=True,
        timeout=7200,
    )
    return log


def render_refusals(found: Refusals) -> str:
    table = found.table()
    kinds = Counter(kind for kind, _ in found.sites.values())
    lines = [
        f"{len(found.sites)} declined site(s) in "
        f"{len({function for function, _ in found.sites})} function(s); "
        f"{found.unreadable} unreadable trace line(s)"
    ]
    for kind, total in kinds.most_common():
        lines.append(f"{kind or '(no origin)'}: {total}")
        lines.extend(
            f"  {count:7} {reason}"
            for (other, reason), count in table.most_common()
            if other == kind
        )
    lines.extend(f"release_observability: {line}" for line in found.report)
    return "\n".join(lines)


_DISPLAY_KINDS = {
    "BUILD_TUPLE": "TupleNew",
    "BUILD_MAP": "DictNew",
    "BUILD_CONST_KEY_MAP": "DictNew",
    "BUILD_SET": "SetNew",
}
_TYPE_TESTS = frozenset({"isinstance", "issubclass"})


def _display_consumer(instructions: list[dis.Instruction], index: int) -> str:
    """The bytecode that consumes the display built at ``index``."""
    if index + 1 >= len(instructions):
        return "end"
    consumer = instructions[index + 1]
    if consumer.opname == "CHECK_EXC_MATCH":
        return "except (A, B)"
    if consumer.opname == "CALL":
        # `isinstance(x, (A, B))` loads its callee a few words earlier.
        for earlier in reversed(instructions[max(0, index - 16) : index]):
            if earlier.opname == "LOAD_GLOBAL" and earlier.argval in _TYPE_TESTS:
                return f"{earlier.argval}(x, (A, B))"
        return "call argument"
    return consumer.opname


@dataclass(frozen=True)
class DisplaySite:
    module: str
    qualname: str
    kind: str
    consumer: str


def executed_displays(
    script: Path, loops: tuple[int, int], args: list[str]
) -> Counter[DisplaySite]:
    """Each tuple, dict and set display's executions per loop under this
    interpreter (CPython, the semantic oracle).

    The program runs twice as ``__main__`` with ``argv[-1]`` the loop count;
    the difference divided by the loop difference removes import and setup.
    """
    import runpy

    opcodes = {dis.opmap[name]: kind for name, kind in _DISPLAY_KINDS.items()}
    sys.path.insert(0, str(script.parent))
    monitoring = sys.monitoring
    tool = monitoring.PROFILER_ID

    def run(count: int) -> Counter[tuple[object, int]]:
        hits: Counter[tuple[object, int]] = Counter()

        def on_instruction(code: object, offset: int) -> None:
            if code.co_code[offset] in opcodes:  # type: ignore[attr-defined]
                hits[(code, offset)] += 1

        monitoring.use_tool_id(tool, "opt_explorer displays")
        monitoring.register_callback(
            tool, monitoring.events.INSTRUCTION, on_instruction
        )
        monitoring.set_events(tool, monitoring.events.INSTRUCTION)
        sys.argv = [str(script), *args, str(count)]
        try:
            # The program's own output is not this report's.
            with (
                open(os.devnull, "w", encoding="utf-8") as quiet,
                contextlib.redirect_stdout(quiet),
            ):
                runpy.run_path(str(script), run_name="__main__")
        finally:
            monitoring.set_events(tool, 0)
            monitoring.free_tool_id(tool)
        return hits

    low, high = run(loops[0]), run(loops[1])
    modules = {
        str(Path(module.__file__).resolve()): name
        for name, module in list(sys.modules.items())
        if getattr(module, "__file__", None)
    }
    found: Counter[DisplaySite] = Counter()
    for code, offset in high:
        executions = (high[(code, offset)] - low[(code, offset)]) / (
            loops[1] - loops[0]
        )
        if executions <= 0:
            continue
        instructions = list(dis.get_instructions(code))  # type: ignore[arg-type]
        index = next(i for i, ins in enumerate(instructions) if ins.offset == offset)
        filename = str(Path(code.co_filename).resolve())  # type: ignore[attr-defined]
        site = DisplaySite(
            modules.get(filename, Path(filename).stem),
            code.co_qualname,  # type: ignore[attr-defined]
            opcodes[code.co_code[offset]],  # type: ignore[attr-defined]
            _display_consumer(instructions, index),
        )
        found[site] += executions
    return found


def join_displays(
    displays: Counter[DisplaySite], refusals: Refusals
) -> Counter[tuple[str, str]]:
    """Executions per loop by (kind, partial-escape refusal), joined by
    function. A function with several refusals of a kind splits its
    executions by site count; one without any is `no declined site`."""
    reasons: dict[tuple[str, str], Counter[str]] = {}
    for (function, _site), (kind, reason) in refusals.sites.items():
        reasons.setdefault((function.removesuffix("_poll"), kind), Counter())[
            reason
        ] += 1
    joined: Counter[tuple[str, str]] = Counter()
    for site, executions in displays.items():
        compiled = f"py.{site.module}.{site.qualname.replace('.', '_')}"
        found = reasons.get((compiled, site.kind))
        if not found:
            joined[(site.kind, "no declined site (virtual, or not traced)")] += (
                executions
            )
            continue
        total = sum(found.values())
        for reason, count in found.items():
            joined[(site.kind, reason)] += executions * count / total
    return joined


def render_displays(
    displays: Counter[DisplaySite], joined: Counter[tuple[str, str]] | None
) -> str:
    shapes: Counter[tuple[str, str]] = Counter()
    for site, executions in displays.items():
        shapes[(site.kind, site.consumer)] += executions
    lines = [f"{sum(displays.values()):.0f} display executions per loop, by consumer:"]
    lines.extend(
        f"  {n:12.0f} {kind} {shape}" for (kind, shape), n in shapes.most_common()
    )
    lines.append("hottest functions:")
    for site, executions in displays.most_common(8):
        lines.append(
            f"  {executions:12.0f} {site.kind} {site.consumer} {site.module}.{site.qualname}"
        )
    if joined is not None:
        lines.append("by partial-escape refusal (joined by function):")
        lines.extend(
            f"  {n:12.0f} {kind}: {reason}"
            for (kind, reason), n in joined.most_common()
        )
    return "\n".join(lines)


def render_facts(facts: list[FunctionFacts], show_tir: bool) -> str:
    lines: list[str] = []
    for found in facts:
        lines.append(
            f"{found.function}: {found.allocations} fixed-layout allocation(s), "
            f"{found.candidates} SROA candidate(s), {found.promoted} promoted"
        )
        if found.field_loads is not None:
            total, pure, defs, physical = found.field_loads
            lines.append(
                f"  field loads: {total} typed-slot, {pure} MemorySSA pure, "
                f"{defs} MemorySSA Def, {physical} physical field region"
            )
        lines.extend(f"  heap: {refusal}" for refusal in found.refusals)
        lines.extend(f"  eager home: {reason}" for reason in found.eager_homes)
        if show_tir:
            lines.extend(f"  | {line}" for line in found.tir)
    return "\n".join(lines)


def _resolve_binary(target: Path, out_dir: Path | None) -> Path:
    if target.suffix != ".py":
        return target
    root = out_dir or Path(tempfile.mkdtemp(prefix="molt-opt-explorer-"))
    return build_symbolized(target, root)


def parse_nm(text: str, indirect: str = "") -> dict[int, str]:
    """Exact text and Mach-O stub entries. GOT addresses are data."""
    symbols: dict[int, str] = {}
    for row in re.finditer(r"(?m)^([0-9a-fA-F]+)[ \t]+[tT][ \t]+(\S+)$", text):
        symbols.setdefault(int(row[1], 16), _plain_symbol(row[2]))
    stubs = False
    for line in indirect.splitlines():
        if line.startswith("Indirect symbols for "):
            stubs = line.startswith("Indirect symbols for (__TEXT,__stubs) ")
        elif stubs and (row := re.fullmatch(r"(0x[0-9a-fA-F]+)\s+\d+\s+(\S+)", line)):
            symbols.setdefault(int(row[1], 16), _plain_symbol(row[2]))
    return symbols


def parse_fixups(text: str, symbols: dict[int, str]) -> dict[int, str]:
    """GOT slot address to target symbol from `dyld_info -fixups` output."""
    got: dict[int, str] = {}
    for line in text.splitlines():
        parts = line.split()
        if len(parts) != 5 or parts[1] != "__got":
            continue
        try:
            slot = int(parts[2], 16)
        except ValueError:
            continue
        if parts[3] == "bind":
            got[slot] = _plain_symbol(parts[4].rsplit("/", 1)[-1])
        elif parts[3] == "rebase":
            target = int(parts[4], 16)
            got[slot] = symbols.get(target, f"<{target:#x}>")
    return got


def _read_tool(*args: str, timeout: int = 120, stdin: str | None = None) -> str:
    text = _COMMANDS.check_output(
        list(args), input=stdin, text=True, encoding="utf-8", timeout=timeout
    )
    assert isinstance(text, str)
    return text


def _symbol_table(binary: Path) -> SymbolTable:
    path = str(binary)
    nm = _read_tool("nm", path)
    if sys.platform != "darwin":
        return SymbolTable(parse_nm(nm))
    symbols = parse_nm(nm, _read_tool("objdump", "--macho", "--indirect-symbols", path))
    dyld = "/usr/bin/dyld_info"
    fixups = _read_tool(dyld, "-fixups", path) if Path(dyld).is_file() else ""
    return SymbolTable(symbols, parse_fixups(fixups, symbols))


def anatomy(binary: Path, module: str, pattern: str | None) -> list[FunctionAnatomy]:
    table = _symbol_table(binary)
    prefix_text = module_function_prefix(module)
    names = {n for n in table.symbols.values() if n.startswith(prefix_text)}
    if pattern:
        names = set(filter(re.compile(pattern).search, names))
    if not names:
        raise SystemExit(
            f"opt_explorer: no compiled `{prefix_text}*` symbols in {binary}"
        )
    prefix = "_" if sys.platform == "darwin" else ""
    selected = ",".join(prefix + name for name in sorted(names))
    option = "--disassemble-symbols=" + selected
    text = _read_tool(
        "objdump", "-d", "--no-show-raw-insn", option, str(binary), timeout=600
    )
    arch, functions = parse_disassembly(text)
    return [
        analyze_function(arch, name, insns, table)
        for name, insns in functions.items()
        if name in names
    ]


def render_anatomy(binary: Path, functions: list[FunctionAnatomy]) -> str:
    total = sum(f.whole.instructions for f in functions)
    lines = [
        f"{binary.name}: {len(functions)} compiled functions, {total} instructions"
    ]
    for function in sorted(functions, key=lambda f: -f.whole.instructions):
        whole = function.whole
        lines.append(
            f"{function.name}: {whole.instructions} insns, {whole.branches} branches, "
            f"{sum(whole.calls.values())} calls{_calls_text(whole.calls)}"
        )
        for loop in function.loops:
            lines.append(
                f"  loop {loop.start:#x}-{loop.end:#x}: {loop.instructions} insns, "
                f"{loop.branches} branches{_calls_text(loop.calls)}"
            )
    return "\n".join(lines)


def _calls_text(calls: Counter[str]) -> str:
    if not calls:
        return ""
    return " (" + ", ".join(f"{name} {n}" for name, n in calls.most_common()) + ")"


def sample_run(binary: Path, seconds: float, args: list[str]) -> str:
    """Run `binary` once unsampled, then once under `/usr/bin/sample`; return
    the report text."""
    if sys.platform != "darwin" or not Path("/usr/bin/sample").is_file():
        raise SystemExit(
            "opt_explorer profile: needs macOS /usr/bin/sample; "
            "this host has no supported sampler"
        )
    report = Path(tempfile.mkdtemp(prefix="molt-opt-explorer-")) / "sample.txt"
    # The first exec of a new binary pays macOS's executable scan (HF-780),
    # which the sampler records as `_dyld_start`: 80% of bench_gc_pressure's
    # samples on 2026-11-14. One discarded run first leaves the program.
    warm = _COMMANDS.start_owned(
        [str(binary), *args], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
    )
    _COMMANDS.wait_owned(warm, timeout=max(seconds, 1.0) + 600)
    program = _COMMANDS.start_owned(
        [str(binary), *args], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
    )
    try:
        _COMMANDS.run(
            [
                "/usr/bin/sample",
                str(program.pid),
                str(seconds),
                "1",
                "-mayDie",
                "-file",
                str(report),
            ],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=seconds + 60,
        )
    finally:
        _COMMANDS.wait_owned(program, timeout=max(seconds, 1.0) + 600)
    return (
        report.read_text(encoding="utf-8", errors="replace") if report.is_file() else ""
    )


def demangle(symbols: list[str]) -> dict[str, str]:
    """Readable names through one batched `c++filt` call (Rust v0 and C++).

    Without `c++filt` the names stay mangled, which is still exact.
    """
    unique = sorted(set(symbols))
    if not unique:
        return {}
    try:
        out = _read_tool("c++filt", stdin="\n".join(unique) + "\n", timeout=60)
    except (OSError, subprocess.CalledProcessError):
        return {symbol: symbol for symbol in unique}
    names = out.splitlines()
    if len(names) != len(unique):
        return {symbol: symbol for symbol in unique}
    return dict(zip(unique, names, strict=True))


def _short(name: str, width: int = 100) -> str:
    return name if len(name) <= width else "..." + name[-(width - 3) :]


def render_profile(
    binary: Path,
    module: str,
    report: str,
    callers: list[str],
    top_n: int,
) -> tuple[str, dict]:
    frames = sample_profile.call_frames(report)
    leaders = sample_profile.self_time_from_frames(frames)
    total = sum(row["self_samples"] for row in leaders)
    caller_counts = {
        target: sample_profile.direct_callers(frames, target) for target in callers
    }
    names = demangle(
        [row["symbol"] for row in leaders]
        + [name for found in caller_counts.values() for name in found]
    )
    split = cost_split(leaders, binary.name, module, names)
    lines = [f"{binary.name}: {total} self-time samples"]
    for bucket, samples, share in split:
        lines.append(f"  {share:6.1%} {samples:7} {bucket}")
    lines.append("hottest symbols:")
    for row in leaders[:top_n]:
        readable = names[row["symbol"]]
        bucket = classify_symbol(readable, row.get("lib"), binary.name, module)
        lines.append(f"  {row['self_samples']:7} {_short(readable)}  [{bucket}]")
    caller_json = {}
    for target, found in caller_counts.items():
        caller_json[target] = {
            names.get(name, name): samples for name, samples in found.most_common()
        }
        lines.append(f"callers of {target} ({sum(found.values())} samples):")
        for name, samples in found.most_common(8):
            lines.append(f"  {samples:7} {_short(names.get(name, name))}")
    payload = {
        "binary": str(binary),
        "samples": total,
        "buckets": [
            {"bucket": b, "samples": n, "share": round(s, 4)} for b, n, s in split
        ],
        "top": leaders[:top_n],
        "callers": caller_json,
    }
    return "\n".join(lines), payload


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n", 1)[0])
    sub = parser.add_subparsers(dest="command", required=True)
    passes = sub.add_parser("passes")
    passes.add_argument("target", type=Path, help="compiler profile JSONL")
    passes.add_argument("--function", required=True, help="exact TIR function name")
    passes.add_argument("--tir", action="store_true")
    facts = sub.add_parser("facts")
    facts.add_argument("target", type=Path, help="a .py file")
    facts.add_argument("--function", required=True, help="substring of function names")
    facts.add_argument("--out-dir", type=Path, help="build directory")
    facts.add_argument("--tir", action="store_true", help="print each final TIR")
    facts.add_argument("--json", action="store_true")
    refusals = sub.add_parser("refusals")
    refusals.add_argument("target", type=Path, help="a .py file")
    refusals.add_argument("--out-dir", type=Path, help="build directory")
    refusals.add_argument("--log", type=Path, help="read this build log instead")
    refusals.add_argument("--json", action="store_true")
    refusals.add_argument("build_args", nargs="*", help="after --: molt build args")
    displays = sub.add_parser("displays")
    displays.add_argument("target", type=Path, help="a .py file")
    displays.add_argument("--loops", type=int, nargs=2, default=(1, 3))
    displays.add_argument("--refusals", type=Path, help="a `refusals` build log")
    displays.add_argument(
        "args", nargs="*", help="after --: arguments before the loop count"
    )
    for name in ("anatomy", "profile"):
        command = sub.add_parser(name)
        command.add_argument("target", type=Path, help="a .py file or a built binary")
        command.add_argument("--module", help="compiled module name (default: stem)")
        command.add_argument(
            "--out-dir", type=Path, help="build directory for .py input"
        )
        command.add_argument("--json", action="store_true")
    sub.choices["anatomy"].add_argument("--function", help="regex over function names")
    profile = sub.choices["profile"]
    profile.add_argument("--seconds", type=float, default=30.0)
    profile.add_argument("--top", type=int, default=15)
    profile.add_argument("--callers", action="append", default=[])
    profile.add_argument("args", nargs="*", help="program arguments")
    args = parser.parse_args(argv)
    if args.command == "passes":
        from tools.pass_delta_dashboard import PASS_DELTA_KIND, events

        count = 0
        for record in events(args.target):
            if record["kind"] != PASS_DELTA_KIND or record["function"] != args.function:
                continue
            count += 1
            after = record["after"]
            print(
                f"{count:3}  {record['pass']}  {record['elapsed_ns'] / 1e6:.3f} ms  ops={after['ops']} boxes={after['box_ops']} rc={after['rc_events']} declines={len(record['declines'])}"
            )
            if args.tir:
                if "tir_after" not in record:
                    parser.error("capture this function with MOLT_TIR_TRACE_FUNC")
                print(record["tir_after"])
        if not count:
            parser.error(f"no pass events for {args.function}")
        return 0
    if args.command == "facts":
        root = args.out_dir or Path(tempfile.mkdtemp(prefix="molt-opt-facts-"))
        found = parse_facts(
            build_facts(args.target, args.function, root), args.function
        )
        if args.json:
            print(json.dumps([item.to_json() for item in found], indent=2))
        else:
            print(render_facts(found, args.tir))
        return 0

    if args.command == "refusals":
        log = args.log or build_refusals(
            args.target,
            args.out_dir or Path(tempfile.mkdtemp(prefix="molt-opt-refusals-")),
            args.build_args,
        )
        with log.open(encoding="utf-8", errors="replace") as lines:
            found = parse_refusals(lines)
        print(
            json.dumps(found.to_json(), indent=2)
            if args.json
            else render_refusals(found)
        )
        return 0

    if args.command == "displays":
        if args.loops[1] <= args.loops[0]:
            raise SystemExit("opt_explorer: --loops needs LO < HI")
        displays = executed_displays(
            args.target.resolve(), tuple(args.loops), args.args
        )
        joined = None
        if args.refusals is not None:
            with args.refusals.open(encoding="utf-8", errors="replace") as lines:
                joined = join_displays(displays, parse_refusals(lines))
        print(render_displays(displays, joined))
        return 0

    module = args.module or args.target.stem.removesuffix("_molt")
    binary = _resolve_binary(args.target, args.out_dir)
    if args.command == "anatomy":
        functions = anatomy(binary, module, args.function)
        if args.json:
            print(json.dumps([f.to_json() for f in functions], indent=2))
        else:
            print(render_anatomy(binary, functions))
        return 0
    report = sample_run(binary, args.seconds, args.args)
    text, payload = render_profile(binary, module, report, args.callers, args.top)
    print(json.dumps(payload, indent=2) if args.json else text)
    return 0


if __name__ == "__main__":
    sys.exit(main())
