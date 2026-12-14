#!/usr/bin/env python3
"""Generate shared well-known Python names and their byte admission table."""

from __future__ import annotations

import json
import re
import sys
import tomllib
from hashlib import sha256
from pathlib import Path

_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)

ROOT = _REPO_ROOT

from molt.rust_source_scan import (  # noqa: E402
    mask_rust_comments_and_strings,
    mask_rust_test_items,
    rust_test_only_source_files,
    rust_source_tokens,
)
from tools.generator_io import generator_main, rustfmt_source  # noqa: E402

TABLE = ROOT / "runtime/molt-ir/src/tir/runtime_names.toml"
OUTPUT = ROOT / "runtime/molt-codegen-abi/src/names_generated.rs"


def load_names(path: Path = TABLE) -> dict[str, str]:
    data = tomllib.loads(path.read_text(encoding="utf-8"))
    if set(data) != {"names"} or not isinstance(data["names"], dict):
        raise ValueError("runtime_names.toml must contain only [names]")
    names = data["names"]
    seen = set()
    for identity, spelling in names.items():
        if not re.fullmatch(r"[A-Z][A-Za-z0-9]*", identity):
            raise ValueError(f"invalid NameId: {identity}")
        if (
            not isinstance(spelling, str)
            or not spelling.isascii()
            or not all(part.isidentifier() for part in spelling.split("."))
        ):
            raise ValueError(f"invalid runtime spelling: {identity}")
        if spelling in seen:
            raise ValueError(f"duplicate runtime spelling: {spelling}")
        seen.add(spelling)
    if not names:
        raise ValueError("runtime name registry is empty")
    return dict(sorted(names.items()))


def reject_spelled_consumers(source: str, path: Path) -> None:
    """Reject literal names at migrated APIs; dynamic input stays at its boundary."""
    positions = {
        "dynamic_attr_name_bits": 1,
        "attr_name_bits_from_bytes": 1,
        "lookup_special_method": 2,
        "class_namespace_lookup_mro_pure": 2,
        "has_special_method": 2,
        "invoke_special_method": 2,
        "lookup_async_special_method": 2,
        "pickle_attr_optional": 2,
        "pickle_attr_required": 3,
        "set_class_method": 2,
    }
    tokens = rust_source_tokens(source)
    for index, token in enumerate(tokens[:-1]):
        if tokens[index + 1].text != "(" or (index and tokens[index - 1].text == "fn"):
            continue
        position = positions.get(token.text)
        if (
            token.text.endswith("_method_bits")
            or token.text == "exception_method_bits_for_owner"
        ):
            position = -1
        if token.text in {"declared", "fixed", "with_signature"}:
            prefix = source[max(0, token.start - 40) : token.start]
            if re.search(r"NativeCallableSpec\s*::\s*$", prefix):
                position = 2
            elif re.search(r"RuntimeClassMethodSpec\s*::\s*$", prefix):
                position = 0
        if position is None:
            continue
        arguments = []
        argument = []
        depth = 0
        for item in tokens[index + 2 :]:
            if item.text == ")" and depth == 0:
                if argument:
                    arguments.append(argument)
                break
            if item.text in {"(", "[", "{"}:
                depth += 1
            elif item.text in {")", "]", "}"}:
                depth -= 1
            if item.text == "," and depth == 0:
                arguments.append(argument)
                argument = []
            else:
                argument.append(item.text)
        if -len(arguments) <= position < len(arguments):
            selected = arguments[position]
            if len(selected) == 1 and re.fullmatch(
                r'b?"[A-Za-z_][A-Za-z_0-9.]*"', selected[0]
            ):
                raise ValueError(
                    f"byte-spelled runtime name lookup in {path}: {token.text}"
                )

    for index, token in enumerate(tokens[:-2]):
        if (
            token.text not in {"native_method_table", "suspension_methods"}
            or tokens[index + 1].text != "!"
        ):
            continue
        depth = 0
        for cursor in range(index + 2, len(tokens)):
            item = tokens[cursor]
            if item.text in {"(", "[", "{"}:
                depth += 1
            elif item.text in {")", "]", "}"}:
                depth -= 1
                if depth == 0:
                    break
            if depth == 2 and re.fullmatch(r'"[A-Za-z_][A-Za-z_0-9]*"', item.text):
                following = [part.text for part in tokens[cursor + 1 : cursor + 3]]
                if following == ["=", ">"] or following[:1] == ["if"]:
                    raise ValueError(
                        f"byte-spelled runtime name lookup in {path}: native table"
                    )


def census(names: dict[str, str], root: Path = ROOT) -> None:
    """Only production typed references are consumers; generated rows prove nothing."""
    runtime_sources = root / "runtime/molt-runtime/src"
    c_api_sources = root / "runtime/molt-cpython-abi/src"
    known_attributes = {
        spelling for spelling in names.values() if spelling.startswith("__")
    }
    paths = sorted(
        path
        for package in (
            "molt-runtime",
            "molt-codegen-abi",
            "molt-obj-model",
            "molt-cpython-abi",
        )
        for path in (root / "runtime" / package / "src").rglob("*.rs")
    )
    test_files = rust_test_only_source_files(paths)
    consumed = set()
    for path in paths:
        if path == root / OUTPUT.relative_to(ROOT) or path in test_files:
            continue
        source = mask_rust_test_items(path.read_text(encoding="utf-8"))
        code = mask_rust_comments_and_strings(source)
        consumed.update(re.findall(r"\bNameId\s*::\s*([A-Z][A-Za-z0-9]*)\b", code))
        if path.is_relative_to(c_api_sources) and not path.name.endswith(
            "_generated.rs"
        ):
            literals = mask_rust_comments_and_strings(source, preserve_literals=True)
            for match in re.finditer(
                r'(?<![.\w])(?:[bc])?"(__[A-Za-z0-9_]+__)"', literals
            ):
                if match[1] in known_attributes:
                    raise ValueError(
                        f"byte-spelled C API attribute {match[1]} in {path}"
                    )
        if not path.is_relative_to(runtime_sources):
            continue
        reject_spelled_consumers(source, path)
        # These entry points accept typed names after the static-name migration.
        spelled = mask_rust_comments_and_strings(source, preserve_literals=True)
        if re.search(
            r"\b(?:runtime_static_name_slot|intern_runtime_static_name|intern_static_name)\s*\(",
            spelled,
        ):
            raise ValueError(f"retired byte-spelled static name lookup in {path}")
    missing = set(names) - consumed
    if missing:
        raise ValueError(
            "registered runtime names without consumers: " + ", ".join(sorted(missing))
        )


def lookup_fingerprint(name: bytes) -> int:
    """Sample bounded byte windows for indexing. Rust checks exact membership."""

    def rotate(word: int, shift: int) -> int:
        return ((word << shift) | (word >> (32 - shift))) & 0xFFFF_FFFF

    length = len(name)
    word = int.from_bytes(name[:4], "little")
    if length >= 4:
        middle = (length - 4) // 2
        word ^= rotate(int.from_bytes(name[middle : middle + 4], "little"), 11)
        word ^= rotate(int.from_bytes(name[-4:], "little"), 23)
    return (word ^ (length << 24)) & 0xFFFF_FFFF


def lookup_rows(
    names: dict[str, str],
) -> tuple[int, int, int, list[int], list[int]]:
    """Generate compact candidate ranges, choosing a deterministic bucket mix."""
    bits = (2 * len(names) - 1).bit_length()
    fingerprints = [lookup_fingerprint(name.encode("ascii")) for name in names.values()]

    def bucket(fingerprint: int, factor: int) -> int:
        return ((fingerprint * factor) & 0xFFFF_FFFF) >> (32 - bits)

    def collision_cost(factor: int) -> tuple[int, int]:
        counts = [0] * (1 << bits)
        for fingerprint in fingerprints:
            counts[bucket(fingerprint, factor)] += 1
        return max(counts), sum(count * count for count in counts)

    factors = (0x9E37_79B1 + step * 0x1_0001 for step in range(1, 514, 2))
    factor = min((candidate | 1 for candidate in factors), key=collision_cost)
    groups: list[list[int]] = [[] for _ in range(1 << bits)]
    for row, fingerprint in enumerate(fingerprints):
        groups[bucket(fingerprint, factor)].append(row)
    count_bits = max(map(len, groups)).bit_length()
    buckets: list[int] = []
    rows: list[int] = []
    for group in groups:
        buckets.append((len(rows) << count_bits) | len(group))
        rows.extend(group)
    return bits, factor, count_bits, buckets, rows


def render(names: dict[str, str]) -> str:
    bits, factor, count_bits, buckets, rows = lookup_rows(names)
    longest = max(map(len, names.values()))
    bucket_width = max(buckets).bit_length()
    bucket_type = next(f"u{width}" for width in (16, 32, 64) if bucket_width <= width)
    wire = json.dumps(list(names.items()), separators=(",", ":")).encode("ascii")
    wire_identity = int.from_bytes(sha256(wire).digest()[:8], "little")
    lines = [
        "// @generated by tools/gen_runtime_names.py; do not edit.",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]",
        "#[repr(u16)]",
        "pub enum NameId {",
        *(f"    {identity}," for identity in names),
        "}",
        "impl NameId {",
        f"    pub const ABI_FINGERPRINT: u64 = 0x{wire_identity:016x};",
        f"    pub const ALL: [Self; {len(names)}] = [",
        *(f"        Self::{identity}," for identity in names),
        "    ];",
        "    pub const fn as_c_str(self) -> &'static core::ffi::CStr {",
        "        match self {",
        *(
            f"            Self::{identity} => c{json.dumps(spelling)},"
            for identity, spelling in names.items()
        ),
        "        }",
        "    }",
        "    pub const fn as_str(self) -> &'static str {",
        "        // SAFETY: the registry loader validates that each spelling is ASCII.",
        "        unsafe { core::str::from_utf8_unchecked(self.as_c_str().to_bytes()) }",
        "    }",
        "    pub fn from_raw(raw: u16) -> Option<Self> {",
        "        Self::ALL.get(usize::from(raw)).copied()",
        "    }",
        "}",
        f"const NAME_MAX_BYTES: usize = {longest};",
        f"const NAME_BUCKET_BITS: u32 = {bits};",
        f"const NAME_BUCKET_FACTOR: u32 = {factor};",
        f"const NAME_COUNT_BITS: u32 = {count_bits};",
        f"static NAME_BUCKETS: [{bucket_type}; {len(buckets)}] = [",
        "    " + ", ".join(map(str, buckets)) + ",",
        "];",
        f"static NAME_ROWS: [u16; {len(rows)}] = [",
        "    " + ", ".join(map(str, rows)) + ",",
        "];",
    ]
    lines.extend(
        [
            "impl core::fmt::Display for NameId {",
            "    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {",
            "        formatter.write_str(self.as_str())",
            "    }",
            "}",
        ]
    )
    return rustfmt_source("\n".join(lines) + "\n", label="runtime names")


def generated_outputs() -> dict[Path, str]:
    names = load_names()
    census(names)
    return {OUTPUT: render(names)}


def main(argv: list[str] | None = None) -> int:
    return generator_main(generated_outputs, argv, description=__doc__)


if __name__ == "__main__":
    raise SystemExit(main())
