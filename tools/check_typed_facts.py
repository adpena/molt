#!/usr/bin/env python3
"""No new fact is carried as a loose string or untyped value.

Owner rule (2026-11-08): "No fact should ever be carried as loose strings or
untyped values, except where absolutely necessary or optimal." This check runs
on the lines a change adds, so new code meets the rule at once while the old
backlog burns down through its own ratchet. Prior art: reviewdog's
``filter-mode=added`` and the diff-scoped analysis of Google's Tricorder.

Classes of finding:

* **Blocking** (``ruff``): a parameter or return without an annotation
  (ANN001, ANN002, ANN003, ANN201, ANN202), ``Any`` in a signature (ANN401),
  and a ``type: ignore`` without a rule code (PGH003).
* **Blocking** (TYPED-BOX-ABI): a second definition of a generated ABI fact.
* **Blocking** (AST): variable annotations and typing casts containing Any.
* **Advisory** (AST): an identity-shaped name (``kind``, ``role``, ``mode``,
  ``state``, ``status``, ``tier``, ``surface`` ...) annotated as plain ``str``.
  Literal field writes to inferred empty dictionaries are advisory too.
  A closed type (a generated ``Literal``
  or an enum from the fact's one authority) is the default; the advisory asks
  for one or for the reason a string is necessary.

``--changed --base SHA`` is the landing gate (blocking findings exit 1).
``hook_context`` gives the findings of one edited file as text for a hook; it
never blocks. No hook calls it today.
"""

from __future__ import annotations

import argparse
import ast
import json
import re
import sys
import tomllib
from collections.abc import Iterable, Mapping, Sequence
from dataclasses import dataclass
from enum import Enum
from fnmatch import fnmatch
from pathlib import Path

_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

ROOT = bind_repository_imports(__file__)

from tools.command_execution import CommandExecutor  # noqa: E402
from tools.git_identity import branch_changed_paths  # noqa: E402

_COMMANDS = CommandExecutor.for_file(__file__, stem="MOLT_DEV")

BLOCKING_RULES: tuple[str, ...] = (
    "ANN001",
    "ANN002",
    "ANN003",
    "ANN201",
    "ANN202",
    "ANN401",
    "PGH003",
)
IDENTITY_NAME = re.compile(
    r"(?:^|_)(?:kind|role|mode|state|status|tier|surface|category|family|phase"
    r"|variant|stage|flavor|level)$"
)
RUFF_TIMEOUT_S = 120.0


class Severity(Enum):
    BLOCKING = "blocking"
    ADVISORY = "advisory"


@dataclass(frozen=True, slots=True)
class Finding:
    path: Path
    line: int
    rule: str
    message: str
    severity: Severity

    def render(self) -> str:
        return f"{self.path.as_posix()}:{self.line}: {self.rule} {self.message}"


def untyped_exclusions(root: Path) -> tuple[str, ...]:
    """The globs ty does not check (``[tool.ty.src] exclude``): one authority."""
    with (root / "pyproject.toml").open("rb") as stream:
        document = tomllib.load(stream)
    ty_src = document.get("tool", {}).get("ty", {}).get("src", {})
    return tuple(str(pattern) for pattern in ty_src.get("exclude", ()))


def generated_outputs(root: Path) -> frozenset[str]:
    """Generator outputs: their generator owns their types."""
    with (root / "tools" / "generator_manifest.toml").open("rb") as stream:
        manifest = tomllib.load(stream)
    return frozenset(
        output
        for generator in manifest.get("generator", ())
        for output in generator.get("outputs", ())
    )


def checked_python_paths(root: Path, paths: Iterable[str]) -> tuple[Path, ...]:
    """The existing, type-checked, hand-written Python files among *paths*."""
    paths = tuple(raw for raw in paths if raw.endswith(".py"))
    if not paths:
        return ()
    exclusions = untyped_exclusions(root)
    generated = generated_outputs(root)
    selected: list[Path] = []
    for raw in paths:
        posix = Path(raw).as_posix()
        if posix in generated:
            continue
        if any(fnmatch(posix, pattern) for pattern in exclusions):
            continue
        if (root / posix).is_file():
            selected.append(Path(posix))
    return tuple(sorted(set(selected), key=Path.as_posix))


_HUNK = re.compile(rb"^@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@")


def _git(root: Path, *args: str) -> str:
    return _COMMANDS.run(
        ["git", "-C", str(root), *args],
        capture_output=True,
        text=True,
        check=True,
        encoding="utf-8",
    ).stdout


@dataclass(frozen=True, slots=True)
class AddedLines:
    """The lines that a change adds, working tree included, by path."""

    root: Path
    diffed: Mapping[str, frozenset[int]]
    tracked: frozenset[str]

    def of(self, path: Path) -> frozenset[int]:
        name = path.as_posix()
        if name in self.tracked:
            return self.diffed.get(name, frozenset())
        # An untracked file: every line is new.
        count = len((self.root / path).read_text(encoding="utf-8").splitlines())
        return frozenset(range(1, count + 1))


def added_lines(root: Path, base: str) -> AddedLines:
    """What the checkout adds since its merge base with *base*.

    One diff of the whole tree: a diff limited to one path cannot pair a moved
    file with its source, so each moved line would be a new line.
    """
    merge_base = _git(root, "merge-base", base, "HEAD").strip()
    # The two indicators keep file text from the shape of a header or a hunk.
    # Bytes, because a carriage return in a line is not the end of a line.
    diff = _COMMANDS.run(
        [
            *("git", "-C", str(root), "-c", "core.quotePath=false", "diff"),
            *("-U0", "--no-color", "--no-ext-diff", "--diff-filter=d"),
            *("--find-renames", "-l0", "--src-prefix=a/", "--dst-prefix=b/"),
            *("--output-indicator-new=>", "--output-indicator-old=<"),
            *(merge_base, "--"),
        ],
        capture_output=True,
        check=True,
    ).stdout
    diffed: dict[str, set[int]] = {}
    lines: set[int] = set()
    for row in diff.split(b"\n"):
        if row.startswith(b"+++ b/"):
            # Git ends a name that has a space with a tab.
            name = row.removeprefix(b"+++ b/").removesuffix(b"\t")
            lines = diffed.setdefault(name.decode("utf-8", "surrogateescape"), set())
        elif match := _HUNK.match(row):
            start = int(match.group(1))
            length = 1 if match.group(2) is None else int(match.group(2))
            lines.update(range(start, start + length))
    return AddedLines(
        root,
        {name: frozenset(added) for name, added in diffed.items()},
        frozenset(_git(root, "ls-files", "-z").split("\0")),
    )


def ruff_findings(root: Path, paths: Sequence[Path]) -> tuple[Finding, ...]:
    """The blocking rules' diagnostics for *paths* (all lines)."""
    if not paths:
        return ()
    completed = _COMMANDS.run(
        [
            sys.executable,
            "-m",
            "ruff",
            "check",
            "--select",
            ",".join(BLOCKING_RULES),
            "--output-format",
            "json",
            "--no-fix",
            *(path.as_posix() for path in paths),
        ],
        cwd=root,
        capture_output=True,
        text=True,
        timeout=RUFF_TIMEOUT_S,
        check=False,
        encoding="utf-8",
    )
    if completed.returncode not in (0, 1):
        raise RuntimeError(f"ruff failed: {completed.stderr.strip()}")
    findings: list[Finding] = []
    for item in json.loads(completed.stdout or "[]"):
        filename = Path(str(item["filename"]))
        relative = filename.relative_to(root) if filename.is_absolute() else filename
        findings.append(
            Finding(
                relative,
                int(item["location"]["row"]),
                str(item["code"]),
                str(item["message"]),
                Severity.BLOCKING,
            )
        )
    return tuple(findings)


def _is_plain_str(annotation: ast.expr) -> bool:
    if isinstance(annotation, ast.Name):
        return annotation.id == "str"
    if isinstance(annotation, ast.BinOp) and isinstance(annotation.op, ast.BitOr):
        sides = (annotation.left, annotation.right)
        return any(_is_plain_str(side) for side in sides) and all(
            _is_plain_str(side)
            or (isinstance(side, ast.Constant) and side.value is None)
            for side in sides
        )
    if isinstance(annotation, ast.Constant) and isinstance(annotation.value, str):
        return annotation.value in ("str", "str | None")
    return False


def _any_line(
    annotation: ast.expr,
    names: set[str],
    modules: set[str],
    lines: frozenset[int] | None = None,
) -> int | None:
    """Locate the type leaf, including quoted forward references."""
    if (
        isinstance(annotation, (ast.Name, ast.Attribute, ast.Constant))
        and lines is not None
        and annotation.lineno not in lines
    ):
        return None
    if isinstance(annotation, ast.Name):
        return annotation.lineno if annotation.id in names else None
    if isinstance(annotation, ast.Attribute):
        if (
            annotation.attr == "Any"
            and isinstance(annotation.value, ast.Name)
            and annotation.value.id in modules
        ):
            return annotation.lineno
        return None
    if isinstance(annotation, ast.Constant) and isinstance(annotation.value, str):
        try:
            inner = ast.parse(annotation.value, mode="eval").body
        except SyntaxError:
            return None
        return annotation.lineno if _any_line(inner, names, modules) else None
    if isinstance(annotation, ast.Subscript):
        owner = annotation.value
        kind = owner.id if isinstance(owner, ast.Name) else getattr(owner, "attr", None)
        if kind == "Literal":
            return None
        if (
            kind == "Annotated"
            and isinstance(annotation.slice, ast.Tuple)
            and annotation.slice.elts
        ):
            return _any_line(annotation.slice.elts[0], names, modules, lines)
    for child in ast.iter_child_nodes(annotation):
        if isinstance(child, ast.expr) and (
            line := _any_line(child, names, modules, lines)
        ):
            return line
    return None


def annotation_findings(
    root: Path, path: Path, lines: frozenset[int]
) -> tuple[Finding, ...]:
    """Check type erasure on the lines that a change adds.

    The unit is the line, as in Ruff: a line that a change touches pays for the
    Any or the cast it holds, also when only its value changed. A declaration
    whose first line changed pays for all its lines. No comment switches a rule
    off. Where a library type needs a parameter, give the real one
    (``CompletedProcess[str]``, ``Callable[..., object]``).
    """
    if not lines:
        return ()
    try:
        tree = ast.parse(
            (root / path).read_text(encoding="utf-8"), filename=path.as_posix()
        )
    except SyntaxError:
        return ()
    findings: list[Finding] = []
    modules = {"typing", "typing_extensions"}
    names = {"Any"}
    casts: set[str] = set()
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            modules.update(
                alias.asname
                for alias in node.names
                if alias.name in {"typing", "typing_extensions"} and alias.asname
            )
        elif isinstance(node, ast.ImportFrom) and node.module in {
            "typing",
            "typing_extensions",
        }:
            for alias in node.names:
                if alias.name == "Any":
                    names.add(alias.asname or alias.name)
                elif alias.name == "cast":
                    casts.add(alias.asname or alias.name)
    # A module-level alias of a type that holds Any is Any where it is used.
    aliases: set[str] = set()
    for statement in tree.body:
        if isinstance(statement, ast.Assign) and len(statement.targets) == 1:
            target, value = statement.targets[0], statement.value
        elif isinstance(statement, ast.AnnAssign) and statement.value is not None:
            target, value = statement.target, statement.value
        elif isinstance(statement, ast.TypeAlias):
            target, value = statement.name, statement.value
        else:
            continue
        if (
            isinstance(target, ast.Name)
            and isinstance(
                value, (ast.Subscript, ast.BinOp, ast.Name, ast.Attribute, ast.Constant)
            )
            and _any_line(value, names, modules) is not None
        ):
            names.add(target.id)
            aliases.add(target.id)

    for node in ast.walk(tree):
        if isinstance(
            node, (ast.Module, ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)
        ):
            builders: set[str] = set()
            for statement in node.body:
                if not isinstance(statement, ast.Assign):
                    continue
                for target in statement.targets:
                    if isinstance(target, ast.Name):
                        if (
                            isinstance(statement.value, ast.Dict)
                            and not statement.value.keys
                        ):
                            builders.add(target.id)
                        else:
                            builders.discard(target.id)
                    elif (
                        isinstance(target, ast.Subscript)
                        and isinstance(target.value, ast.Name)
                        and target.value.id in builders
                        and isinstance(target.slice, ast.Constant)
                        and isinstance(target.slice.value, str)
                        and target.lineno in lines
                    ):
                        findings.append(
                            Finding(
                                path,
                                target.lineno,
                                "TYPED-FIELD",
                                "use a named record for fixed fields or annotate the dynamic map",
                                Severity.ADVISORY,
                            )
                        )
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            # Ruff's ANN401 refuses a bare Any in a signature. This refuses
            # an Any inside a container there too.
            signature = [
                *node.args.posonlyargs,
                *node.args.args,
                *node.args.kwonlyargs,
                *filter(None, (node.args.vararg, node.args.kwarg)),
            ]
            for annotation in (
                *(arg.annotation for arg in signature),
                node.returns,
            ):
                if annotation is None or (
                    # Ruff's ANN401 owns a bare Any. An alias is not bare.
                    isinstance(annotation, (ast.Name, ast.Attribute))
                    and not (
                        isinstance(annotation, ast.Name) and annotation.id in aliases
                    )
                ):
                    continue
                line = _any_line(annotation, names, modules, lines)
                if line is not None:
                    findings.append(
                        Finding(
                            path,
                            line,
                            "TYPED-ANY",
                            "replace Any with the domain type or validate unknown input from object",
                            Severity.BLOCKING,
                        )
                    )
        if isinstance(node, (ast.AnnAssign, ast.Call)):
            if isinstance(node, ast.Call):
                fn = node.func
                if not node.args or not (
                    (isinstance(fn, ast.Name) and fn.id in casts)
                    or (
                        isinstance(fn, ast.Attribute)
                        and fn.attr == "cast"
                        and isinstance(fn.value, ast.Name)
                        and fn.value.id in modules
                    )
                ):
                    continue
                annotation = node.args[0]
                rule = "TYPED-CAST"
            else:
                annotation = node.annotation
                rule = "TYPED-ANY"
            line = _any_line(
                annotation, names, modules, None if node.lineno in lines else lines
            )
            if line is not None:
                findings.append(
                    Finding(
                        path,
                        line if line in lines else node.lineno,
                        rule,
                        "replace Any with the domain type or validate unknown input from object",
                        Severity.BLOCKING,
                    )
                )
        if isinstance(node, ast.AnnAssign) and node.lineno in lines:
            name = (
                node.target.id
                if isinstance(node.target, ast.Name)
                else node.target.attr
                if isinstance(node.target, ast.Attribute)
                else ""
            )
            if IDENTITY_NAME.search(name) and _is_plain_str(node.annotation):
                findings.append(_identity_finding(path, node.lineno, name))
        elif isinstance(node, ast.arg) and node.lineno in lines and node.annotation:
            if IDENTITY_NAME.search(node.arg) and _is_plain_str(node.annotation):
                findings.append(_identity_finding(path, node.lineno, node.arg))
    return tuple(findings)


def _identity_finding(path: Path, line: int, name: str) -> Finding:
    return Finding(
        path,
        line,
        "TYPED-IDENTITY",
        f"`{name}` carries an identity as plain str; use the closed type its "
        "authority generates (Literal or enum), or state why a str is necessary",
        Severity.ADVISORY,
    )


def check(root: Path, change: AddedLines, paths: Sequence[Path]) -> tuple[Finding, ...]:
    """Every finding on the lines that *change* adds to *paths*."""
    added = {path: change.of(path) for path in paths}
    findings = [
        finding
        for finding in ruff_findings(root, [path for path in paths if added[path]])
        if finding.line in added.get(finding.path, frozenset())
    ]
    for path in paths:
        findings.extend(annotation_findings(root, path, added[path]))
    return tuple(sorted(findings, key=lambda f: (f.path.as_posix(), f.line, f.rule)))


_RUST_ABI_ITEM = re.compile(
    r"\bimpl\b\s*(?:<[^{};]*?>\s*)?(?:\w+\s*::\s*)*"
    r"(?P<owner>\w+)\s*(?:<[^{};]*>\s*)?\{"
    r"|(?P<brace>[{}])"
    r"|\b(?:const|struct|enum|type)\s+(?P<name>_?[A-Z][A-Za-z0-9_]*)\b"
)


def _abi_declarations(code: str) -> dict[int, set[tuple[str | None, str]]]:
    """Index masked Rust by line and declaring type, including macro bodies.

    Free ABI names are reserved even inside a consumer function. An inherent
    member belongs only to its impl and a nested block ends that association.
    """
    scopes: list[str | None] = [None]
    items: dict[int, set[tuple[str | None, str]]] = {}
    line = 1
    offset = 0
    for match in _RUST_ABI_ITEM.finditer(code):
        line += code.count("\n", offset, match.start())
        offset = match.start()
        if name := match["name"]:
            items.setdefault(line, set()).add((scopes[-1], name))
        elif match["brace"] == "}":
            if len(scopes) > 1:
                scopes.pop()
        else:
            scopes.append(match["owner"])
    return items


def boxed_abi_findings(
    root: Path, change: AddedLines, paths: Iterable[str]
) -> tuple[Finding, ...]:
    """Reject handwritten representation facts on added Rust and C source lines."""
    from molt.rust_source_scan import mask_rust_comments_and_strings
    from tools.wasm_abi_gen.value_boxing import BoxedWord

    candidates = [
        Path(raw)
        for raw in paths
        if (
            (raw.startswith("runtime/") and raw.endswith(".rs") and "/src/" in raw)
            or (
                raw.startswith(("include/molt/", "runtime/molt-cpython-abi/"))
                and raw.endswith((".c", ".h"))
            )
        )
        and (root / raw).is_file()
    ]
    if not candidates:
        return ()
    abi_paths = {
        "runtime/molt-codegen-abi/src/exception_kinds_generated.rs",
        "runtime/molt-codegen-abi/src/object_layout_generated.rs",
        "runtime/molt-codegen-abi/src/inline_int_generated.rs",
        "runtime/molt-cpython-abi/src/inspection_layout_generated.rs",
        "runtime/molt-cpython-abi/src/thread_state_layout_generated.rs",
        "runtime/molt-cpython-abi/src/unicode_layout_generated.rs",
        "runtime/molt-cpython-abi/src/sequence_layout_generated.rs",
        "runtime/molt-cpython-abi/src/callable_layout_generated.rs",
        "runtime/molt-cpython-abi/src/bytearray_layout_generated.rs",
        "runtime/molt-cpython-abi/src/bridge_kind_generated.rs",
        "runtime/molt-cpython-abi/src/buffer_layout_generated.rs",
        "runtime/molt-cpython-abi/src/capsule_layout_generated.rs",
        "runtime/molt-cpython-abi/src/scalar_layout_generated.rs",
        "runtime/molt-cpython-abi/src/runtime_hooks_layout_generated.rs",
        "runtime/molt-scalar/src/rich_compare_generated.rs",
        "runtime/molt-cpython-abi/src/type_layout_generated.rs",
        "runtime/molt-cpython-abi/src/dict_layout_generated.rs",
        "runtime/molt-cpython-abi/src/exception_layout_generated.rs",
        "runtime/molt-cpython-abi/src/descriptor_layout_generated.rs",
        "runtime/molt-cpython-abi/src/module_layout_generated.rs",
        "runtime/molt-cpython-abi/src/type_slots.rs",
        "runtime/molt-cpython-abi/src/type_spec_layout_generated.rs",
    }
    c_inspection = "include/molt/shared/_molt_cpython_inspection.generated.h"
    c_thread_state = "include/molt/shared/_molt_cpython_thread_state.generated.h"
    c_unicode = "include/molt/shared/_molt_cpython_unicode.generated.h"
    c_sequence = "include/molt/shared/_sequence_abi.h"
    c_callable = "include/molt/shared/_cfunction_abi.h"
    c_bytearray = "include/molt/shared/_molt_cpython_bytearray.generated.h"
    c_buffer = "include/molt/shared/_buffer_abi.h"
    c_molt_buffer = "include/molt/shared/_molt_buffer_view.generated.h"
    c_capsule = "include/molt/shared/_molt_capsule_abi.generated.h"
    c_datetime = "include/molt/shared/_molt_datetime_abi.generated.h"
    c_gil_state = "include/molt/shared/_gil_state_abi.h"
    c_heap = "include/molt/shared/_molt_c_heap.generated.h"
    c_scalar = "include/molt/shared/_numeric_scalar_abi.h"
    c_source_records = "include/molt/shared/_molt_cpython_source_records.generated.h"
    c_type = "include/molt/shared/_type_abi.h"
    c_dict = "include/molt/shared/_molt_cpython_dict.generated.h"
    c_exception = "include/molt/shared/_molt_cpython_exceptions.generated.h"
    c_descriptor = "include/molt/shared/_descriptor_abi.h"
    c_module = "include/molt/shared/_module_definition_abi.h"
    c_type_spec = "include/molt/shared/_type_spec_abi.h"
    c_type_slots = "include/molt/shared/_molt_typeslots.generated.h"
    c_projections = {
        c_heap,
        "include/molt/shared/_molt_cpython_long.generated.h",
        "include/molt/shared/_molt_cpython_refcount.generated.h",
        c_inspection,
        c_thread_state,
        c_unicode,
        c_sequence,
        c_callable,
        c_bytearray,
        c_buffer,
        c_molt_buffer,
        c_capsule,
        c_datetime,
        c_gil_state,
        c_scalar,
        c_source_records,
        c_type,
        c_dict,
        c_exception,
        c_descriptor,
        c_module,
        c_type_spec,
        c_type_slots,
    }
    declared = {
        key
        for abi_path in abi_paths
        for keys in _abi_declarations(
            mask_rust_comments_and_strings(
                (root / abi_path).read_text(encoding="utf-8")
            )
        ).values()
        for key in keys
    }
    manifest = tomllib.loads(
        (root / "runtime/runtime_abi.toml").read_text(encoding="utf-8")
    )
    free_names = {
        f"HEADER_AUX_KIND_{name.upper()}"
        for name in manifest["object_header"]["aux_kinds"]
    } | {
        "SIDECAR_FRAME_RECORD_BASE_OFFSET",
        "SCOPE_ARENA_ALIGN",
        "HEADER_AUX_OFFSET",
    }
    declared.update((None, name) for name in free_names)
    copied_header_aux_shift = re.compile(
        r"\bHeaderAuxKind::\w+\.code\(\).*?<<\s*(?:0[xX][0-9a-fA-F_]+|\d)"
    )
    copied_stateful_frame_base = re.compile(
        r"\badd_immediate\(\s*payload,\s*(?:i64::from\(\s*)?-?(?:0[xX][0-9a-fA-F_]+|\d)"
    )
    copied_preheader_offset = re.compile(
        r"\.(?:load_word|load_header_u32)\(\s*\w+,\s*-\s*(?:0[xX][0-9a-fA-F_]+|\d)"
    )
    copied_arena_alignment = re.compile(
        r"\bLayout::from_size_align\(\s*[^,]+,\s*(?:0[xX][0-9a-fA-F_]+|\d)"
    )
    encoding = BoxedWord.from_manifest(manifest)
    wire_values = {
        encoding.quiet_nan,
        encoding.tag_mask,
        encoding.pointer_mask,
        encoding.quiet_nan | encoding.tag_mask,
        *(encoding.box(tag) for tag in encoding.tags),
        encoding.box("pending") | encoding.unbound,
        manifest["c_heap_header"]["magic"],
    }
    c_refcount_values = frozenset(
        manifest["cpython_refcount"][key]
        for key in (
            "immortal_minimum_64",
            "immortal_initial_64",
            "immortal_minimum_32",
            "immortal_initial_32",
            "static_immortal_initial_32",
        )
    )
    member_type_codes = {
        code for _, code in manifest["cpython_descriptors"]["member_types"]
    }
    raw_member_code = re.compile(r"\bMemberType::from_abi\(\s*(\d+)\s*\)")
    private_count_values = {
        manifest["c_heap_header"][state] for state in ("dead", "unique", "immortal")
    }
    raw_private_count = re.compile(
        r"->refcnt\s*[!=<>]=?\s*(0[xX][0-9a-fA-F]+|0[0-7]*|[1-9][0-9]*)[uUlL]{0,3}\b"
    )
    builtin_type_tags = {tag for _, tag, _ in manifest["builtin_type_tags"]["tags"]}
    raw_builtin_type_tag = re.compile(
        r"\bbox_int_bits\(\s*(0[xX][0-9a-fA-F_]+|[0-9][0-9_]*)(?:i64)?\b"
    )
    native_class_extent = re.compile(
        r"\blayout_size:\s*(?:0[xX][0-9a-fA-F_]+|[0-9][0-9_]*)\b"
    )
    boxed_layout_extent = re.compile(r"\bMoltObject::from_int\(\s*\d+")
    raw_native_class_field = re.compile(
        r"\bas\s+\*(?:const|mut)\s+(?:u64|i64|\*mut LruOrderState)\b|\bcast::<(?:u64|i64)>\(\)"
    )
    raw_builtin_field_displacement = re.compile(
        r"\bload_word\(\s*pointer,\s*\d|\bslot\s*\*\s*\d"
    )
    copied_lifecycle_slot_address = re.compile(
        r"\b(?:Code|Function)PayloadSlot::\w+\.(?:index|byte_offset)\(\)"
        r"|\.add\(\s*slot\s*\*\s*(?:\d|(?:std::mem::)?size_of::<u64>)"
    )
    heap_header_type = r"(?:\w+::)*MoltHeader"
    copied_heap_header_address = re.compile(
        rf"\.(?:add|sub|offset)\(\s*(?:(?:std|core)::mem::)?size_of::<{heap_header_type}>\s*\("
        r"|\.(?:sub|offset)\(\s*-?\d+\s*\).*?"
        rf"(?:cast::<{heap_header_type}>|as\s+\*(?:const|mut)\s+{heap_header_type}\b)"
    )
    copied_frame_home_address = re.compile(
        r"\bFRAME_HOME_(?:BITS_WORD|WORDS)\b|\b(?:homes|pairs?)\s+as\s+\*mut\s+u64\b"
    )
    copied_frame_home_kind = re.compile(
        r"\bFRAME_HOME_(?:UNBOUND|PLAIN|RAW_INT|CELL|PRIVATE_CELL)\b"
    )
    copied_frame_home_index_shift = re.compile(r"\.shift_left\(\s*index,\s*\d+\s*\)")
    copied_gc_target_feature = re.compile(
        r"\b(?:TRACKS_EMPTY_DICTS|REPORTS_COLLECTION_COST|COUNTS_TRASHCAN_NESTING)\b"
    )
    copied_fixed_payload_extent = re.compile(
        r"\b(?:CLASS|CODE|FUNCTION)_PAYLOAD_WORDS\b"
    )
    raw_task_word_stride = re.compile(
        r"(?:\*|%)\s*8\b|\b(?:checked_mul|step_by)\(\s*8\s*\)"
    )
    raw_async_io_slot = re.compile(
        r"\bASYNCIO_[A-Z_]+_SLOT_[A-Z_]+\b|\bpayload_ptr\.add\("
    )
    raw_readiness_wait_slot = re.compile(
        r"\bpayload_ptr\.add\(\s*[12]\b|\bobject_set_state\(owner,\s*1\)"
    )
    copied_readiness_tag = re.compile(
        r"\bconst\s+(?:ASYNCIO_SOCKET_)?IO_EVENT_(?:READ|WRITE|ERROR)\b"
    )
    literal_readiness_bits = re.compile(
        r"\bIoEvents::from_bits\(\s*(?:0[xXbBoO])?[0-9]"
    )
    copied_context_payload = re.compile(
        r"\bASYNC(?:GEN_(?:ENTER|EXIT)_(?:SLOT|MODE)|_EXITSTACK_(?:ENTER_SLOT|SLOT|ACTIVE))_[A-Z_]+"
        r"|\bpayload_ptr\.add\("
        r"|\bobject_state\(obj_ptr\)\s*==\s*0\b"
        r"|\bobject_set_state\(obj_ptr,\s*1\)"
    )
    copied_inline_field_word = re.compile(
        r"\boffset\s*[%/+]\s*8\b|\bsize_of::<u64>\(\)"
    )
    copied_core_future_payload = re.compile(
        r"\bpayload_ptr\.add\(\s*[12]\b"
        r"|\b[23]\s*\*\s*(?:std::mem::)?size_of::<u64>\(\)"
    )
    raw_native_control_extent = re.compile(r"\blibc::CMSG_(?:LEN|SPACE)\(")
    copied_guest_socket_address_offset = re.compile(
        r"\b(?:family|port|flowinfo|scope_id)\s*=\s*(?:u16|u32)::from_le_bytes\(\[buf\["
        r"|\.copy_from_slice\(&buf\[(?:4\.\.8|12\.\.28)\]"
    )
    copied_await_adapter_word = re.compile(
        r"\bconst\s+(?:ITERATOR|YIELDED|CHILD|THROWN|ITERATOR_SLOTS)\s*:\s*usize"
        r"|\bindex\s*\*\s*(?:std::mem::)?size_of::<u64>\(\)"
    )
    literals = re.compile(r"(?<![\w.])(?:0[xX][0-9a-fA-F_]+|[1-9][0-9_]{12,})")
    shifted_literals = re.compile(
        r"(?<!\w)(0[xX][0-9a-fA-F_]+|[1-9][0-9_]*)(?:u64|i64)?\s*<<\s*(\d{1,2})"
    )
    c_define = re.compile(r"^\s*#\s*define\s+([A-Za-z_]\w*)")
    c_layout_macro = re.compile(r"^#define ([A-Za-z_]\w*)(?=[ (])", re.M)
    c_layout_enum = re.compile(r"^\s*([A-Za-z_]\w*)\s*=\s*-?[0-9]+(?:,|$)", re.M)
    c_layout_symbols = {
        name
        for projection in (
            "include/molt/shared/_molt_cpython_long.generated.h",
            c_thread_state,
            c_unicode,
            c_sequence,
            c_callable,
            c_buffer,
            c_molt_buffer,
            c_capsule,
            c_datetime,
            c_gil_state,
            c_heap,
            c_scalar,
            c_source_records,
            c_type,
            c_dict,
            c_exception,
            c_descriptor,
            c_module,
            c_type_slots,
        )
        for source in ((root / projection).read_text(encoding="utf-8"),)
        for name in (*c_layout_macro.findall(source), *c_layout_enum.findall(source))
    }
    c_record = re.compile(r"^\s*(?:typedef\s+)?struct\s+(\w+)\s*\{", re.M)
    c_typedef = re.compile(r"^\s*\}\s*(\w+)\s*;", re.M)
    c_record_names = {
        name
        for projection in (
            c_inspection,
            c_thread_state,
            c_unicode,
            c_sequence,
            c_callable,
            c_bytearray,
            c_buffer,
            c_molt_buffer,
            c_capsule,
            c_datetime,
            c_heap,
            c_dict,
        )
        for name in re.findall(
            r"^(?:typedef )?struct (\w+) (?:\{|PyFrameObject;)",
            (root / projection).read_text(encoding="utf-8"),
            re.M,
        )
    }
    c_record_names.update(
        name
        for projection in (
            c_unicode,
            c_scalar,
            c_source_records,
            c_type,
            c_exception,
            c_descriptor,
            c_module,
            c_type_spec,
            c_thread_state,
        )
        for source in ((root / projection).read_text(encoding="utf-8"),)
        for name in (*c_typedef.findall(source), *c_record.findall(source))
    )
    generated = generated_outputs(root)
    findings = []
    for path in candidates:
        if path.as_posix() in generated or path.as_posix() in c_projections:
            continue
        added = change.of(path)
        code = mask_rust_comments_and_strings((root / path).read_text(encoding="utf-8"))
        declarations = _abi_declarations(code)
        lines = code.splitlines()
        for index in sorted(added):
            if index <= len(lines):
                line = lines[index - 1]
                c_symbol = (
                    (c_define.match(line) or c_layout_enum.match(line))
                    if path.suffix != ".rs"
                    else None
                )
                record = (
                    (c_record.match(line) or c_typedef.match(line))
                    if path.suffix != ".rs"
                    else None
                )
                values = {
                    int(token.replace("_", ""), 16 if token[:2].lower() == "0x" else 10)
                    for token in literals.findall(line)
                }
                shifts = {
                    int(value.replace("_", ""), 0) << int(shift)
                    for value, shift in shifted_literals.findall(line)
                }
                copied_c_refcount = re.search(r"refcount|refcnt", line, re.I) and bool(
                    c_refcount_values & (values | shifts)
                )
                copied_member_code = any(
                    int(code) in member_type_codes
                    for code in raw_member_code.findall(line)
                )
                copied_private_count = path.suffix != ".rs" and any(
                    int(
                        count,
                        8
                        if count.startswith("0") and count[1:2] not in ("x", "X")
                        else 0,
                    )
                    in private_count_values
                    for count in raw_private_count.findall(line)
                )
                copied_builtin_type_tag = (
                    path.as_posix()
                    == "runtime/molt-codegen-abi/src/object_lifecycle.rs"
                    and any(
                        int(tag, 16 if tag[:2].lower() == "0x" else 10)
                        in builtin_type_tags
                        for tag in raw_builtin_type_tag.findall(line)
                    )
                )
                copied_native_class_geometry = (
                    (
                        path.as_posix()
                        in {
                            "runtime/molt-runtime/src/builtins/functools.rs",
                            "runtime/molt-runtime/src/builtins/operator/class_support.rs",
                            "runtime/molt-runtime/src/builtins/types/compiled_loader.rs",
                            "runtime/molt-runtime/src/builtins/types/concrete_types.rs",
                            "runtime/molt-runtime/src/builtins/types/module_spec.rs",
                        }
                        and native_class_extent.search(line)
                    )
                    or (
                        path.as_posix()
                        in {
                            "runtime/molt-runtime/src/builtins/functools.rs",
                            "runtime/molt-runtime/src/builtins/functools/partial_identity.rs",
                            "runtime/molt-runtime/src/builtins/exceptions.rs",
                            "runtime/molt-runtime/src/builtins/exceptions/memory_error.rs",
                            "runtime/molt-runtime/src/builtins/exceptions/storage.rs",
                            "runtime/molt-runtime/src/builtins/frames/locals_proxy.rs",
                            "runtime/molt-runtime/src/builtins/operator/getter_objects.rs",
                            "runtime/molt-runtime/src/builtins/types/compiled_loader.rs",
                            "runtime/molt-runtime/src/builtins/types/concrete_types.rs",
                        }
                        and raw_native_class_field.search(line)
                    )
                    or (
                        path.as_posix()
                        == "runtime/molt-runtime/src/builtins/classes.rs"
                        and index > 1
                        and lines[index - 2].strip() == "layout_name_bits,"
                        and boxed_layout_extent.search(line)
                    )
                    or (
                        path.as_posix()
                        == "runtime/molt-codegen-abi/src/builtin_field.rs"
                        and raw_builtin_field_displacement.search(line)
                    )
                    or (
                        path.as_posix()
                        in {
                            "runtime/molt-runtime/src/object/builders.rs",
                            "runtime/molt-runtime/src/object/code_auxiliary.rs",
                            "runtime/molt-runtime/src/object/heap_lifecycle.rs",
                            "runtime/molt-runtime/src/object/layout.rs",
                        }
                        and copied_lifecycle_slot_address.search(line)
                    )
                    or (
                        path.as_posix()
                        in {
                            "runtime/molt-codegen-abi/src/task_site.rs",
                            "runtime/molt-backend/src/source_bodies/module_initializer/task.rs",
                            "runtime/molt-backend/src/source_bodies/module_initializer/suspension.rs",
                        }
                        and raw_task_word_stride.search(line)
                    )
                    or (
                        path.as_posix()
                        in {
                            "runtime/molt-runtime/src/async_rt/generators_async_io.rs",
                            "runtime/molt-runtime/src/async_rt/generators_async_socket.rs",
                            "runtime/molt-runtime/src/async_rt/generators_async_stream.rs",
                        }
                        and raw_async_io_slot.search(line)
                    )
                    or (
                        path.as_posix()
                        in {
                            "runtime/molt-runtime/src/async_rt/channels/websocket.rs",
                            "runtime/molt-runtime/src/async_rt/io_poller/wait_api.rs",
                            "runtime/molt-runtime/src/async_rt/scheduler/block_wait.rs",
                        }
                        and raw_readiness_wait_slot.search(line)
                    )
                )
                if (
                    any(
                        (owner, name) in declared or (None, name) in declared
                        for owner, name in declarations.get(index, ())
                    )
                    or (c_symbol is not None and c_symbol.group(1) in c_layout_symbols)
                    or (record is not None and record.group(1) in c_record_names)
                    or bool(wire_values & (values | shifts))
                    or copied_c_refcount
                    or copied_member_code
                    or copied_private_count
                    or copied_builtin_type_tag
                    or copied_native_class_geometry
                    or (
                        path.as_posix().startswith("runtime/molt-runtime/src/")
                        and copied_heap_header_address.search(line)
                    )
                    or (
                        path.as_posix()
                        in {
                            "runtime/molt-runtime/src/builtins/frames.rs",
                            "runtime/molt-runtime/src/builtins/frames/bindings.rs",
                            "runtime/molt-runtime/src/builtins/frames/spliced.rs",
                        }
                        and copied_frame_home_address.search(line)
                    )
                    or copied_header_aux_shift.search(line)
                    or (
                        path.as_posix()
                        in {
                            "runtime/molt-codegen-abi/src/field_slot.rs",
                            "runtime/molt-codegen-abi/src/list_item.rs",
                            "runtime/molt-codegen-abi/src/method_site.rs",
                            "runtime/molt-codegen-abi/src/object_lifecycle.rs",
                        }
                        and copied_preheader_offset.search(line)
                    )
                    or (
                        path.as_posix()
                        == "runtime/molt-codegen-abi/src/frame_record.rs"
                        and copied_stateful_frame_base.search(line)
                    )
                    or (
                        path.as_posix() == "runtime/molt-runtime/src/arena.rs"
                        and copied_arena_alignment.search(line)
                    )
                    or (path.suffix == ".rs" and copied_frame_home_kind.search(line))
                    or (
                        path.as_posix()
                        == "runtime/molt-codegen-abi/src/frame_record.rs"
                        and copied_frame_home_index_shift.search(line)
                    )
                    or (
                        path.as_posix() == "runtime/molt-runtime/src/object/gc.rs"
                        and copied_gc_target_feature.search(line)
                    )
                    or (
                        path.as_posix() == "runtime/molt-runtime/src/object/builders.rs"
                        and copied_fixed_payload_extent.search(line)
                    )
                    or (
                        path.as_posix()
                        == "runtime/molt-runtime/src/object/function_metadata.rs"
                        and "FUNCTION_PAYLOAD_PREFIX_WORDS" in line
                    )
                    or copied_readiness_tag.search(line)
                    or (
                        path.as_posix().startswith(
                            ("runtime/molt-runtime/src/", "runtime/molt-wasm-host/src/")
                        )
                        and path.stem != "tests"
                        and "tests" not in path.parts
                        and literal_readiness_bits.search(line)
                    )
                    or (
                        path.as_posix()
                        == "runtime/molt-runtime/src/builtins/contextlib.rs"
                        and copied_context_payload.search(line)
                    )
                    or (
                        path.as_posix()
                        in {
                            "runtime/molt-backend-native/src/codegen_ssa/object.rs",
                            "runtime/molt-codegen-abi/src/field_slot.rs",
                            "runtime/molt-runtime/src/object/accessors.rs",
                            "runtime/molt-runtime/src/object/class_layout.rs",
                            "runtime/molt-runtime/src/object/field_storage.rs",
                            "runtime/molt-runtime/src/object/lifecycle_plan.rs",
                            "runtime/molt-runtime/src/object/native_instance.rs",
                        }
                        and copied_inline_field_word.search(line)
                    )
                    or (
                        path.as_posix()
                        == "runtime/molt-runtime/src/async_rt/generators_async_future.rs"
                        and copied_core_future_payload.search(line)
                    )
                    or (
                        path.as_posix()
                        in {
                            "runtime/molt-runtime/src/async_rt/socket_pure.rs",
                            "runtime/molt-runtime/src/async_rt/sockets/ancillary.rs",
                        }
                        and raw_native_control_extent.search(line)
                    )
                    or (
                        path.as_posix()
                        in {
                            "runtime/molt-runtime/src/async_rt/sockets/address.rs",
                            "runtime/molt-wasm-host/src/socket_host.rs",
                        }
                        and copied_guest_socket_address_offset.search(line)
                    )
                    or (
                        path.as_posix()
                        == "runtime/molt-runtime/src/async_rt/awaitable.rs"
                        and copied_await_adapter_word.search(line)
                    )
                ):
                    findings.append(
                        Finding(
                            path,
                            index,
                            "TYPED-BOX-ABI",
                            "use the generated molt-codegen-abi boxing or layout authority",
                            Severity.BLOCKING,
                        )
                    )
    return tuple(findings)


def hook_context(root: Path, event: Mapping[str, object]) -> str | None:
    """The author-facing context for one PostToolUse event, or None."""
    tool_input = event.get("tool_input")
    if not isinstance(tool_input, Mapping):
        return None
    raw = tool_input.get("file_path")
    if not isinstance(raw, str):
        return None
    path = Path(raw)
    try:
        relative = (
            path.resolve().relative_to(root.resolve()) if path.is_absolute() else path
        )
    except ValueError:
        return None
    paths = checked_python_paths(root, [relative.as_posix()])
    if not paths:
        return None
    findings = check(root, added_lines(root, "HEAD"), paths)
    if not findings:
        return None
    return (
        "Typed facts (owner rule 2026-11-08: no fact as a loose string or untyped "
        "value). The lines you just wrote carry:\n"
        + "\n".join(f"  {finding.render()}" for finding in findings)
        + "\nFix them now: blocking ones fail the landing gate."
    )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n", 1)[0])
    parser.add_argument(
        "--changed",
        action="store_true",
        required=True,
        help="check the branch against --base",
    )
    parser.add_argument("--base", required=True, help="the integration base commit")
    args = parser.parse_args(argv)
    changed = branch_changed_paths(
        args.base, run_git=lambda git_args: _git(ROOT, *git_args)
    )
    change = added_lines(ROOT, args.base)
    findings = (
        *check(ROOT, change, checked_python_paths(ROOT, changed)),
        *boxed_abi_findings(ROOT, change, changed),
    )
    blocking = [f for f in findings if f.severity is Severity.BLOCKING]
    for finding in findings:
        print(f"{finding.severity.value}: {finding.render()}")
    if blocking:
        print(
            f"check_typed_facts: {len(blocking)} blocking typed fact violation(s)",
            file=sys.stderr,
        )
        return 1
    print(f"check_typed_facts: OK ({len(findings)} advisory)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
