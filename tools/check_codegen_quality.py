#!/usr/bin/env python3
"""Analyze compiled Molt binaries for codegen quality metrics.

Reports the artifact's architecture, text section size, static branch density,
and static call count. Reports symbol-based size estimates when available.

Usage:
    python tools/check_codegen_quality.py path/to/binary
    python tools/check_codegen_quality.py --json path/to/binary
    python tools/check_codegen_quality.py --json-out metrics.json path/to/binary
    python tools/check_codegen_quality.py --top 20 path/to/binary

Output JSON schema:
    {
        "binary": str,
        "arch": str,
        "text_bytes": int,
        "func_count": int,
        "branch_density_per_kb": float,
        "call_count": int,
        "top_functions": [{"name": str, "size_bytes": int}, ...]
    }

Exit codes:
    0 -- success
    1 -- error (missing binary, tool not found, parse failure)
"""

from __future__ import annotations

import argparse
import json
import re
import shutil
import subprocess
import sys
from dataclasses import asdict, dataclass, field
from pathlib import Path
from typing import Literal

_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)

from tools import harness_memory_guard  # noqa: E402


Architecture = Literal["x86_64", "arm64"]

# ---------------------------------------------------------------------------
# Result types
# ---------------------------------------------------------------------------


@dataclass
class FunctionInfo:
    name: str
    size_bytes: int


@dataclass
class CodegenMetrics:
    binary: str
    arch: Architecture
    text_bytes: int
    func_count: int
    branch_density_per_kb: float
    call_count: int
    top_functions: list[FunctionInfo] = field(default_factory=list)


OBJECT_ARCHITECTURES: dict[str, Architecture] = {
    "coff-arm64": "arm64",
    "coff-x86-64": "x86_64",
    "elf64-aarch64": "arm64",
    "elf64-littleaarch64": "arm64",
    "elf64-x86-64": "x86_64",
    "mach-o 64-bit x86-64": "x86_64",
    "mach-o arm64": "arm64",
    "pei-aarch64-little": "arm64",
    "pei-x86-64": "x86_64",
}
FORMAT = re.compile(r"^.+:\s+file format ([^\n]+)$", re.MULTILINE)
_TEXT_SIZE = re.compile(r"^\s*\d+\s+(?:\.text|__text)\s+([\da-fA-F]+)\b", re.MULTILINE)
_SECTION_PREFIX = "Disassembly of section "
_TEXT_SECTIONS = {".text:", "__TEXT,__text:", "__text:"}
_INSTRUCTION = re.compile(r"^\s*[\da-fA-F]+:\s+([a-z][\w.]*)\b")
CALLS = {
    "x86_64": re.compile(r"(?:call|lcall)[lqw]?"),
    "arm64": re.compile(r"bl|blr|blrabz?|blraaz?"),
}
BRANCHES = {
    "x86_64": re.compile(r"j[a-z]+|loop(?:e|ne|nz|z)?|l?ret[lqw]?"),
    "arm64": re.compile(r"b(?:c?\.[a-z]+)?|br|brabz?|braaz?|cbn?z|tbn?z|ret(?:aa|ab)?"),
}


def _check_output_text(cmd: list[str]) -> str:
    result = harness_memory_guard.guarded_completed_process(
        cmd,
        prefix="MOLT_CODEGEN_QUALITY",
        capture_output=True,
        text=True,
    )
    if result.returncode != 0:
        raise subprocess.CalledProcessError(
            result.returncode,
            cmd,
            output=result.stdout,
            stderr=result.stderr,
        )
    return result.stdout or ""


# ---------------------------------------------------------------------------
# Tool resolution
# ---------------------------------------------------------------------------


def find_objdump(*, llvm_only: bool = False) -> str | None:
    """Find the best available objdump. Prefer llvm-objdump."""
    if tool := shutil.which("llvm-objdump"):
        return tool
    if llvm_only and sys.platform == "darwin":
        return shutil.which("/usr/bin/objdump")  # Apple's LLVM driver
    if not llvm_only and (tool := shutil.which("objdump")):
        return tool
    # On macOS with Homebrew LLVM, check the brew prefix.
    brew_llvm = shutil.which("brew")
    if brew_llvm:
        try:
            prefix = _check_output_text(
                ["brew", "--prefix", "llvm"],
            ).strip()
            candidate = Path(prefix) / "bin" / "llvm-objdump"
            if candidate.is_file():
                return str(candidate)
        except (subprocess.CalledProcessError, FileNotFoundError):
            pass
    return None


def find_nm() -> str | None:
    """Find nm (llvm-nm preferred)."""
    return shutil.which("llvm-nm") or shutil.which("nm")


def get_function_sizes(binary: Path, nm_tool: str) -> list[FunctionInfo]:
    """Extract per-function sizes from the symbol table via nm -S.

    Returns a list of FunctionInfo sorted by size descending.
    On macOS (Mach-O), nm does not support -S. We fall back to parsing
    nm output and estimating sizes from address gaps.
    """
    functions: list[FunctionInfo] = []

    # Try nm -S first (works on ELF / llvm-nm).
    try:
        output = _check_output_text(
            [nm_tool, "-S", "--defined-only", str(binary)],
        )
        # Format: <address> <size> <type> <name>
        for line in output.splitlines():
            parts = line.strip().split()
            if len(parts) >= 4:
                sym_type = parts[2]
                # T/t = text (code) symbols.
                if sym_type in ("T", "t"):
                    try:
                        size = int(parts[1], 16)
                        name = parts[3]
                        if size > 0:
                            functions.append(FunctionInfo(name=name, size_bytes=size))
                    except ValueError:
                        continue
    except (subprocess.CalledProcessError, FileNotFoundError):
        pass

    if functions:
        functions.sort(key=lambda f: f.size_bytes, reverse=True)
        return functions

    # Fallback: plain nm, estimate sizes from address deltas.
    try:
        output = _check_output_text(
            [nm_tool, "--defined-only", "-n", str(binary)],
        )
    except (subprocess.CalledProcessError, FileNotFoundError):
        return []

    text_syms: list[tuple[int, str]] = []
    for line in output.splitlines():
        parts = line.strip().split()
        if len(parts) >= 3:
            sym_type = parts[1]
            if sym_type in ("T", "t"):
                try:
                    addr = int(parts[0], 16)
                    name = parts[2]
                    text_syms.append((addr, name))
                except ValueError:
                    continue

    # Sort by address and compute deltas.
    text_syms.sort()
    for i in range(len(text_syms) - 1):
        addr, name = text_syms[i]
        next_addr = text_syms[i + 1][0]
        size = next_addr - addr
        if size > 0:
            functions.append(FunctionInfo(name=name, size_bytes=size))

    functions.sort(key=lambda f: f.size_bytes, reverse=True)
    return functions


def text_metrics(disassembly: str) -> tuple[Architecture, int, int, int]:
    """Read one object's architecture and count instructions in its text section."""
    formats = FORMAT.findall(disassembly)
    if len(formats) != 1 or (arch := OBJECT_ARCHITECTURES.get(formats[0])) is None:
        raise ValueError("expected one supported ARM64 or x86-64 image")
    sizes = _TEXT_SIZE.findall(disassembly)
    if len(sizes) != 1 or (text_bytes := int(sizes[0], 16)) == 0:
        raise ValueError("expected one nonempty text section")

    in_text_section = False
    seen_instruction = False
    branch_count = call_count = 0
    for line in disassembly.splitlines():
        if line.startswith(_SECTION_PREFIX):
            in_text_section = line.removeprefix(_SECTION_PREFIX) in _TEXT_SECTIONS
        if not in_text_section or (instruction := _INSTRUCTION.match(line)) is None:
            continue
        seen_instruction = True
        mnemonic = instruction[1]
        if CALLS[arch].fullmatch(mnemonic):
            call_count += 1
        elif BRANCHES[arch].fullmatch(mnemonic):
            branch_count += 1
    if not seen_instruction:
        raise ValueError("objdump did not decode any instructions in the text section")
    return arch, text_bytes, branch_count, call_count


def analyze_binary(binary: Path, top_n: int = 10) -> CodegenMetrics:
    """Analyze the artifact's architecture and static code shape."""
    objdump = find_objdump()
    nm_tool = find_nm()
    if objdump is None or nm_tool is None:
        raise ValueError(
            "install objdump and nm, available with LLVM or Xcode CLI tools"
        )

    disassembly = _check_output_text(
        [objdump, "-h", "-d", "--no-show-raw-insn", str(binary)]
    )
    arch, text_bytes, branch_count, call_count = text_metrics(disassembly)
    functions = get_function_sizes(binary, nm_tool)
    return CodegenMetrics(
        binary=str(binary),
        arch=arch,
        text_bytes=text_bytes,
        func_count=len(functions),
        branch_density_per_kb=round(branch_count / (text_bytes / 1024), 2),
        call_count=call_count,
        top_functions=functions[:top_n],
    )


def print_human_summary(metrics: CodegenMetrics) -> None:
    """Print a human-readable summary to stdout."""
    print(f"Codegen Quality Report: {metrics.binary}")
    print(f"  Architecture:          {metrics.arch}")
    print(f"  .text section size:    {metrics.text_bytes:,} bytes")
    print(f"  Function count:        {metrics.func_count:,}")
    print(f"  Branch density:        {metrics.branch_density_per_kb:.2f} per KB")
    print(f"  Call instructions:     {metrics.call_count:,}")

    if metrics.top_functions:
        print(f"\n  Top {len(metrics.top_functions)} largest functions:")
        for i, func in enumerate(metrics.top_functions, 1):
            print(f"    {i:3d}. {func.size_bytes:>8,} bytes  {func.name}")


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------


def main() -> None:
    parser = argparse.ArgumentParser(
        description="Analyze compiled Molt binaries for codegen quality metrics.",
    )
    parser.add_argument(
        "binary",
        type=Path,
        help="Path to the compiled binary to analyze",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        dest="json_stdout",
        help="Print JSON to stdout instead of human-readable summary",
    )
    parser.add_argument(
        "--json-out",
        metavar="FILE",
        type=Path,
        help="Write JSON results to FILE",
    )
    parser.add_argument(
        "--top",
        type=int,
        default=10,
        metavar="N",
        help="Number of largest functions to include (default: 10)",
    )
    args = parser.parse_args()

    binary: Path = args.binary
    if not binary.is_file():
        print(f"error: binary not found: {binary}", file=sys.stderr)
        sys.exit(1)

    try:
        metrics = analyze_binary(binary, top_n=args.top)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print(f"error: {error}", file=sys.stderr)
        sys.exit(1)

    # Output.
    if args.json_stdout:
        print(json.dumps(asdict(metrics), indent=2))
    else:
        print_human_summary(metrics)

    if args.json_out is not None:
        args.json_out.parent.mkdir(parents=True, exist_ok=True)
        with open(args.json_out, "w", encoding="utf-8") as f:
            json.dump(asdict(metrics), f, indent=2)
            f.write("\n")
        if not args.json_stdout:
            print(f"\nJSON written to {args.json_out}")


if __name__ == "__main__":
    main()
