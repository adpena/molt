#!/usr/bin/env python3
"""Render the ``MOLT_*`` environment registry projections.

Authority: ``src/molt/environment_registry.toml``. Outputs:

* ``src/molt/_environment_registry.py`` — the shipped projection the CLI
  loads on every start (JSON payload; no TOML parse at run time).
* ``docs/environment-variables.generated.md`` — the reference page.
* ``runtime/molt-runtime/src/runtime_flags_generated.rs`` — the closed
  ``RuntimeFlag`` type: every ``bool`` variable ``molt-runtime`` owns.
* ``runtime/molt-host-process/src/host_process_environment_generated.rs`` —
  the closed host-process budget selectors, excluded from emitted runtimes.
* ``src/molt/guard_stems_generated.py`` — the closed ``GuardStem`` type: every
  ``[[stem]]`` row, the only scopes the guards compose names under.

Usage:
    python3 tools/gen_environment_registry.py --write  # rewrite stale outputs
    python3 tools/gen_environment_registry.py --check  # exit 1 when stale

The generator is the only TOML parser; ``molt.environment_registry`` loads
the projection and ``tools/check_environment_registry.py`` proves the
projection is current before it scans the source.
"""

from __future__ import annotations

import argparse
from collections.abc import Iterable
import json
from pathlib import Path
import re
import sys
import tomllib
from typing import Any, NoReturn

_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)

ROOT = Path(__file__).resolve().parents[1]


from tools.generator_io import generator_main, stale_outputs  # noqa: E402
from molt.environment_registry import (  # noqa: E402
    AUDIENCES,
    KINDS,
    EnvironmentRegistry,
    EnvironmentRegistryError,
    registry_from_payload,
)

SOURCE_TOML = ROOT / "src" / "molt" / "environment_registry.toml"
OUT_PY = ROOT / "src" / "molt" / "_environment_registry.py"
OUT_GUARD_STEMS = ROOT / "src" / "molt" / "guard_stems_generated.py"
OUT_DOC = ROOT / "docs" / "environment-variables.generated.md"
OUT_RUNTIME_FLAGS = (
    ROOT / "runtime" / "molt-runtime" / "src" / "runtime_flags_generated.rs"
)
HOST_PROCESS_OWNER = "runtime/molt-wasm-facts/src/main.rs"
OUT_HOST_PROCESS_ENV = (
    ROOT / "runtime/molt-host-process/src/host_process_environment_generated.rs"
)
OUT_LAUNCHER_SELECTION = (
    ROOT / "runtime" / "molt-launcher" / "src" / "selection_generated.rs"
)
OUT_KEYED_ENVIRONMENT = (
    ROOT / "runtime" / "molt-build-record" / "src" / "environment_generated.rs"
)
SCHEMA = "molt.environment-registry.v1"

_NAME = re.compile(r"^MOLT_[A-Z0-9_]+$")
_STEM = re.compile(r"^MOLT_[A-Z0-9_]+$")
_SUFFIX = re.compile(r"^_[A-Z0-9_]+$")
_PREFIX = re.compile(r"^MOLT_[A-Z0-9_]+_$")
_DATE = re.compile(r"^\d{4}-\d{2}-\d{2}$")
_BOOL_DEFAULTS = frozenset({"", "0", "1"})

_AUDIENCE_TITLES = {
    "user": "User variables",
    "developer": "Developer variables",
    "ci": "CI variables",
    "internal": "Internal variables",
}
_AUDIENCE_INTROS = {
    "user": (
        "Set these when you use the `molt` CLI on your own project. They are "
        "read by the shipped compiler, runtime, or CLI."
    ),
    "developer": (
        "Set these when you work on Molt itself: the dev wrappers, proof "
        "queue, benchmarks, and guards under `tools/`."
    ),
    "ci": (
        "Set by the GitHub workflows (or as repository variables). They "
        "configure CI custody roots, pinned tool releases, and trust policy."
    ),
    "internal": (
        "Set by one Molt process for a child it launches. Do not set these "
        "by hand; the parent owns the value."
    ),
}


class RegistryFormatError(ValueError):
    """The TOML authority violates the registry contract."""


def _fail(message: str) -> NoReturn:
    raise RegistryFormatError(f"{SOURCE_TOML.relative_to(ROOT).as_posix()}: {message}")


def _require_str(row: dict[str, Any], key: str, *, context: str) -> str:
    value = row.get(key)
    if not isinstance(value, str):
        _fail(f"{context}: field {key!r} must be a string")
    return value


def _optional_str(row: dict[str, Any], key: str, *, context: str) -> str:
    value = row.get(key, "")
    if not isinstance(value, str):
        _fail(f"{context}: field {key!r} must be a string")
    return value


def _optional_values(row: dict[str, Any], *, context: str) -> list[str]:
    values = row.get("values", [])
    if not isinstance(values, list) or not all(isinstance(v, str) for v in values):
        _fail(f"{context}: field 'values' must be a list of strings")
    if len(set(values)) != len(values):
        _fail(f"{context}: 'values' repeats an entry")
    return values


def _check_summary(summary: str, *, context: str) -> None:
    if not summary.strip():
        _fail(f"{context}: summary is empty")
    if "\n" in summary:
        _fail(f"{context}: summary must be one line")
    if not summary.endswith("."):
        _fail(f"{context}: summary must end with a period")


def _check_owner(owner: str, *, context: str) -> None:
    if not owner or owner.startswith("/") or "\\" in owner:
        _fail(f"{context}: owner must be a repo-relative POSIX path, got {owner!r}")


def _check_kind_fields(
    row: dict[str, Any], *, context: str
) -> tuple[str, str, str, list[str]]:
    audience = _require_str(row, "audience", context=context)
    if audience not in AUDIENCES:
        _fail(f"{context}: audience must be one of {AUDIENCES}, got {audience!r}")
    kind = _require_str(row, "kind", context=context)
    if kind not in KINDS:
        _fail(f"{context}: kind must be one of {KINDS}, got {kind!r}")
    default = _optional_str(row, "default", context=context)
    values = _optional_values(row, context=context)
    if kind == "enum":
        if not values:
            _fail(f"{context}: an enum needs a non-empty 'values' list")
        if default and default not in values:
            _fail(f"{context}: default {default!r} is not one of {values}")
    elif values:
        _fail(f"{context}: 'values' is only valid for kind = \"enum\"")
    if kind == "bool" and default not in _BOOL_DEFAULTS:
        _fail(f'{context}: a bool default must be "", "0" or "1", got {default!r}')
    if kind == "int" and default:
        try:
            int(default)
        except ValueError:
            _fail(
                f"{context}: an int default must parse as an integer, got {default!r}"
            )
    if kind == "float" and default:
        try:
            float(default)
        except ValueError:
            _fail(f"{context}: a float default must parse as a number, got {default!r}")
    return audience, kind, default, values


def _output_neutral(row: dict[str, Any], *, context: str) -> bool:
    """A row is output-neutral only when it says so: the build record keys
    every other value."""
    if "output_neutral" not in row:
        return False
    if row["output_neutral"] is not True:
        _fail(f"{context}: output_neutral is written only as true")
    return True


def _check_sorted(names: list[str], *, context: str) -> None:
    for previous, current in zip(names, names[1:]):
        if current <= previous:
            _fail(
                f"{context}: rows must be sorted and unique; {current!r} follows {previous!r}"
            )


def _rows(data: dict[str, Any], key: str) -> list[dict[str, Any]]:
    rows = data.get(key, [])
    if not isinstance(rows, list) or not all(isinstance(r, dict) for r in rows):
        _fail(f"[[{key}]] must be an array of tables")
    return rows


def load_source(path: Path = SOURCE_TOML) -> dict[str, Any]:
    try:
        return tomllib.loads(path.read_text(encoding="utf-8"))
    except tomllib.TOMLDecodeError as exc:
        raise RegistryFormatError(
            f"{path.relative_to(ROOT).as_posix()}: {exc}"
        ) from exc


def build_payload(data: dict[str, Any]) -> dict[str, Any]:
    """Validate the TOML authority and return the JSON-ready payload."""

    if data.get("schema") != SCHEMA:
        _fail(f"schema must be {SCHEMA!r}, got {data.get('schema')!r}")

    variables: list[dict[str, Any]] = []
    for row in _rows(data, "variable"):
        name = _require_str(row, "name", context="[[variable]]")
        context = f"[[variable]] {name}"
        if not _NAME.match(name):
            _fail(f"{context}: name must match MOLT_[A-Z0-9_]+")
        audience, kind, default, values = _check_kind_fields(row, context=context)
        owner = _require_str(row, "owner", context=context)
        _check_owner(owner, context=context)
        summary = _require_str(row, "summary", context=context)
        _check_summary(summary, context=context)
        extra = set(row) - {
            "name",
            "audience",
            "kind",
            "default",
            "values",
            "owner",
            "summary",
            "output_neutral",
        }
        if extra:
            _fail(f"{context}: unknown fields {sorted(extra)}")
        variables.append(
            {
                "name": name,
                "audience": audience,
                "kind": kind,
                "default": default,
                "values": values,
                "owner": owner,
                "summary": summary,
                "output_neutral": _output_neutral(row, context=context),
            }
        )
    _check_sorted([v["name"] for v in variables], context="[[variable]]")
    variable_names = {v["name"] for v in variables}

    stems: list[dict[str, Any]] = []
    for row in _rows(data, "stem"):
        name = _require_str(row, "name", context="[[stem]]")
        context = f"[[stem]] {name}"
        if not _STEM.match(name):
            _fail(f"{context}: name must match MOLT_[A-Z0-9_]+")
        owner = _require_str(row, "owner", context=context)
        _check_owner(owner, context=context)
        summary = _require_str(row, "summary", context=context)
        _check_summary(summary, context=context)
        extra = set(row) - {"name", "owner", "summary"}
        if extra:
            _fail(f"{context}: unknown fields {sorted(extra)}")
        stems.append({"name": name, "owner": owner, "summary": summary})
    _check_sorted([s["name"] for s in stems], context="[[stem]]")
    stem_names = {s["name"] for s in stems}

    families: list[dict[str, Any]] = []
    for row in _rows(data, "family"):
        suffix = _require_str(row, "suffix", context="[[family]]")
        context = f"[[family]] {suffix}"
        if not _SUFFIX.match(suffix):
            _fail(f"{context}: suffix must match _[A-Z0-9_]+")
        root_fallback = _optional_str(row, "root_fallback", context=context)
        if root_fallback:
            if not _NAME.match(root_fallback):
                _fail(f"{context}: root_fallback must match MOLT_[A-Z0-9_]+")
            if root_fallback in variable_names:
                _fail(
                    f"{context}: root_fallback {root_fallback} is already a "
                    "[[variable]]; a family root is registered through its family"
                )
        audience, kind, default, values = _check_kind_fields(row, context=context)
        owner = _require_str(row, "owner", context=context)
        _check_owner(owner, context=context)
        summary = _require_str(row, "summary", context=context)
        _check_summary(summary, context=context)
        extra = set(row) - {
            "suffix",
            "root_fallback",
            "audience",
            "kind",
            "default",
            "values",
            "owner",
            "summary",
            "output_neutral",
        }
        if extra:
            _fail(f"{context}: unknown fields {sorted(extra)}")
        for stem in stem_names:
            if f"{stem}{suffix}" in variable_names:
                _fail(
                    f"{context}: {stem}{suffix} is also a [[variable]]; pick one owner"
                )
        families.append(
            {
                "suffix": suffix,
                "root_fallback": root_fallback,
                "audience": audience,
                "kind": kind,
                "default": default,
                "values": values,
                "owner": owner,
                "summary": summary,
                "output_neutral": _output_neutral(row, context=context),
            }
        )
    _check_sorted([f["suffix"] for f in families], context="[[family]]")
    roots = [f["root_fallback"] for f in families if f["root_fallback"]]
    if len(set(roots)) != len(roots):
        _fail("[[family]]: two families share a root_fallback")

    prefix_families: list[dict[str, Any]] = []
    for row in _rows(data, "prefix_family"):
        prefix = _require_str(row, "prefix", context="[[prefix_family]]")
        context = f"[[prefix_family]] {prefix}"
        if not _PREFIX.match(prefix):
            _fail(f"{context}: prefix must match MOLT_[A-Z0-9_]+_")
        audience, kind, default, values = _check_kind_fields(row, context=context)
        if default or values:
            _fail(f"{context}: a prefix family has no default or values")
        owner = _require_str(row, "owner", context=context)
        _check_owner(owner, context=context)
        summary = _require_str(row, "summary", context=context)
        _check_summary(summary, context=context)
        extra = set(row) - {"prefix", "audience", "kind", "owner", "summary"}
        if extra:
            _fail(f"{context}: unknown fields {sorted(extra)}")
        shadowed = sorted(n for n in variable_names if n.startswith(prefix))
        if shadowed:
            _fail(
                f"{context}: variables {shadowed} start with this prefix; pick one owner"
            )
        prefix_families.append(
            {
                "prefix": prefix,
                "audience": audience,
                "kind": kind,
                "owner": owner,
                "summary": summary,
            }
        )
    _check_sorted([p["prefix"] for p in prefix_families], context="[[prefix_family]]")

    retired: list[dict[str, Any]] = []
    retired_suffixes: list[dict[str, Any]] = []
    for row in _rows(data, "retired"):
        context = "[[retired]]"
        retired_on = row.get("retired")
        retired_text = (
            retired_on.isoformat()
            if hasattr(retired_on, "isoformat")
            else str(retired_on)
        )
        if not _DATE.match(retired_text):
            _fail(
                f"{context}: 'retired' must be a date (YYYY-MM-DD), got {retired_on!r}"
            )
        if "suffix" in row:
            suffix = _require_str(row, "suffix", context=context)
            context = f"[[retired]] {suffix}"
            replacement_suffix = _require_str(
                row, "replacement_suffix", context=context
            )
            if not _SUFFIX.match(suffix) or not _SUFFIX.match(replacement_suffix):
                _fail(f"{context}: suffixes must match _[A-Z0-9_]+")
            if any(f["suffix"] == suffix for f in families):
                _fail(f"{context}: a retired suffix cannot also be a [[family]]")
            if not any(f["suffix"] == replacement_suffix for f in families):
                _fail(
                    f"{context}: replacement_suffix {replacement_suffix} is not a [[family]]"
                )
            extra = set(row) - {"suffix", "replacement_suffix", "retired"}
            if extra:
                _fail(f"{context}: unknown fields {sorted(extra)}")
            retired_suffixes.append(
                {
                    "suffix": suffix,
                    "replacement_suffix": replacement_suffix,
                    "retired": retired_text,
                }
            )
            continue
        name = _require_str(row, "name", context=context)
        context = f"[[retired]] {name}"
        if not _NAME.match(name):
            _fail(f"{context}: name must match MOLT_[A-Z0-9_]+")
        replacement = _optional_str(row, "replacement", context=context)
        note = _optional_str(row, "note", context=context)
        if bool(replacement) == bool(note):
            _fail(
                f"{context}: give exactly one of 'replacement' (a registered name) or 'note'"
            )
        rejected_by = row.get("rejected_by", [])
        if not isinstance(rejected_by, list) or not all(
            isinstance(p, str) for p in rejected_by
        ):
            _fail(f"{context}: 'rejected_by' must be a list of repo-relative paths")
        for path in rejected_by:
            _check_owner(path, context=context)
        extra = set(row) - {"name", "replacement", "retired", "note", "rejected_by"}
        if extra:
            _fail(f"{context}: unknown fields {sorted(extra)}")
        retired.append(
            {
                "name": name,
                "replacement": replacement,
                "retired": retired_text,
                "note": note,
                "rejected_by": list(rejected_by),
            }
        )
    _check_sorted([r["name"] for r in retired], context="[[retired]] names")
    _check_sorted(
        [r["suffix"] for r in retired_suffixes], context="[[retired]] suffixes"
    )

    payload = {
        "schema": SCHEMA,
        "variables": variables,
        "stems": stems,
        "families": families,
        "prefix_families": prefix_families,
        "retired": retired,
        "retired_suffixes": retired_suffixes,
    }
    registry = registry_from_payload(payload)
    for row in retired:
        if registry.is_registered(row["name"]):
            _fail(
                f"[[retired]] {row['name']}: still registered; retire or keep, not both"
            )
        if row["replacement"] and not registry.is_registered(row["replacement"]):
            _fail(
                f"[[retired]] {row['name']}: replacement {row['replacement']} is not registered"
            )
    return payload


def build_registry(data: dict[str, Any] | None = None) -> EnvironmentRegistry:
    try:
        return registry_from_payload(
            build_payload(load_source() if data is None else data)
        )
    except EnvironmentRegistryError as exc:
        raise RegistryFormatError(str(exc)) from exc


# --------------------------------------------------------------------------
# Renderers
# --------------------------------------------------------------------------


def render_python(payload: dict[str, Any]) -> str:
    body = json.dumps(payload, indent=2, sort_keys=True)
    return (
        "# @generated by tools/gen_environment_registry.py from\n"
        "# src/molt/environment_registry.toml. DO NOT EDIT.\n"
        "\n"
        "from __future__ import annotations\n"
        "\n"
        "import json\n"
        "from typing import Any\n"
        "\n"
        f'_REGISTRY_JSON = r"""{body}"""\n'
        "\n"
        "\n"
        "def environment_registry() -> dict[str, Any]:\n"
        '    """Return the registry payload (fresh dict each call)."""\n'
        "\n"
        "    return json.loads(_REGISTRY_JSON)\n"
    )


def _cell(text: str) -> str:
    return text.replace("|", "\\|")


def _code(text: str) -> str:
    return f"`{text}`" if text else ""


def _kind_cell(kind: str, values: list[str]) -> str:
    if kind == "enum":
        return "enum: " + ", ".join(f"`{v}`" for v in values)
    return kind


def _default_cell(default: str) -> str:
    return _code(default) if default else "unset"


def _variable_table(rows: list[dict[str, Any]]) -> list[str]:
    lines = [
        "| Variable | Kind | Default | Read by | Summary |",
        "|---|---|---|---|---|",
    ]
    for row in rows:
        lines.append(
            "| "
            + " | ".join(
                (
                    _code(row["name"]),
                    _cell(_kind_cell(row["kind"], row["values"])),
                    _cell(_default_cell(row["default"])),
                    _code(row["owner"]),
                    _cell(row["summary"]),
                )
            )
            + " |"
        )
    return lines


def render_doc(payload: dict[str, Any]) -> str:
    variables = payload["variables"]
    stems = payload["stems"]
    families = payload["families"]
    prefix_families = payload["prefix_families"]
    retired = payload["retired"]
    retired_suffixes = payload["retired_suffixes"]
    # A family has one name with no scope, which its audience sets like any other.
    named = sorted(
        [
            *variables,
            *(
                {**family, "name": family["root_fallback"]}
                for family in families
                if family["root_fallback"]
            ),
        ],
        key=lambda row: row["name"],
    )
    by_audience = {a: [v for v in named if v["audience"] == a] for a in AUDIENCES}
    runtime_flags = registry_from_payload(payload).runtime_flag_names

    out: list[str] = [
        "# Environment variables",
        "",
        "> Generated by `tools/gen_environment_registry.py` from "
        "`src/molt/environment_registry.toml`; do not edit.",
        "",
        "Every `MOLT_*` name Molt reads is registered here: "
        f"{len(variables)} fixed variables, {len(families)} families over "
        f"{len(stems)} guard scopes, {len(prefix_families)} open prefix "
        f"families, and {len(retired) + len(retired_suffixes)} retired names.",
        "",
        "The `molt` CLI and the developer `RunContext` inspect the process "
        "environment on start. An unknown `MOLT_*` name prints a warning on "
        "stderr with close matches. A retired name is an error that names the "
        "replacement: Molt keeps no aliases.",
        "",
        "Value kinds: a `bool` the CLI reads accepts `1`/`true`/`yes`/`on` and "
        "`0`/`false`/`no`/`off`; `path-list` and `list` use the platform path "
        "separator or commas as the reader documents; `enum` lists its values.",
        "",
        f"Runtime flags: the {len(runtime_flags)} `bool` variables whose reader is "
        "in `runtime/molt-runtime/src/` are on only when set to exactly `1`. "
        "The runtime reads all of them once per process, at the first flag it "
        "needs, so a program that changes `os.environ` does not change them.",
        "",
        "Output-neutral names supervise a build and never change its outputs; "
        "the build record's request key leaves them out: "
        + ", ".join(
            [f"`{v['name']}`" for v in variables if v["output_neutral"]]
            + [f"`MOLT_<STEM>{f['suffix']}`" for f in families if f["output_neutral"]]
        )
        + ".",
        "",
        "## Contents",
        "",
    ]
    for audience in AUDIENCES:
        anchor = _AUDIENCE_TITLES[audience].lower().replace(" ", "-")
        out.append(
            f"- [{_AUDIENCE_TITLES[audience]}](#{anchor}) ({len(by_audience[audience])})"
        )
    out.append(
        f"- [Guard scopes and families](#guard-scopes-and-families) ({len(families)} families, {len(stems)} scopes)"
    )
    out.append(f"- [Prefix families](#prefix-families) ({len(prefix_families)})")
    out.append(
        f"- [Retired names](#retired-names) ({len(retired) + len(retired_suffixes)})"
    )
    out.append("")

    for audience in AUDIENCES:
        rows = by_audience[audience]
        out.extend(
            [f"## {_AUDIENCE_TITLES[audience]}", "", _AUDIENCE_INTROS[audience], ""]
        )
        if rows:
            out.extend(_variable_table(rows))
        else:
            out.append("_None._")
        out.append("")

    out.extend(
        [
            "## Guard scopes and families",
            "",
            "Family names are built at run time as `<STEM><SUFFIX>`. The stem "
            "is the guard scope a Molt tool runs its subprocesses under; the "
            "scope-specific name wins over the root fallback when both are set.",
            "",
            "### Families",
            "",
            "| Family | Kind | Default | Root fallback | Read by | Summary |",
            "|---|---|---|---|---|---|",
        ]
    )
    for row in families:
        out.append(
            "| "
            + " | ".join(
                (
                    _code(f"MOLT_<STEM>{row['suffix']}"),
                    _cell(_kind_cell(row["kind"], row["values"])),
                    _cell(_default_cell(row["default"])),
                    _code(row["root_fallback"]) if row["root_fallback"] else "none",
                    _code(row["owner"]),
                    _cell(row["summary"]),
                )
            )
            + " |"
        )
    out.extend(
        [
            "",
            "### Guard scopes (stems)",
            "",
            "| Stem | Used by | Summary |",
            "|---|---|---|",
        ]
    )
    for row in stems:
        out.append(
            f"| {_code(row['name'])} | {_code(row['owner'])} | {_cell(row['summary'])} |"
        )
    out.extend(
        [
            "",
            "## Prefix families",
            "",
            "Names built from a fixed prefix and an open member set.",
            "",
            "| Family | Kind | Audience | Read by | Summary |",
            "|---|---|---|---|---|",
        ]
    )
    for row in prefix_families:
        out.append(
            f"| {_code(row['prefix'] + '<MEMBER>')} | {row['kind']} | {row['audience']} | "
            f"{_code(row['owner'])} | {_cell(row['summary'])} |"
        )
    out.extend(
        [
            "",
            "## Retired names",
            "",
            "Setting a retired name is an error. Set the replacement instead.",
            "",
            "| Retired | Replacement | Since |",
            "|---|---|---|",
        ]
    )
    for row in retired:
        advice = _code(row["replacement"]) if row["replacement"] else _cell(row["note"])
        out.append(f"| {_code(row['name'])} | {advice} | {row['retired']} |")
    for row in retired_suffixes:
        out.append(
            f"| {_code('MOLT_<STEM>' + row['suffix'])} | "
            f"{_code('MOLT_<STEM>' + row['replacement_suffix'])} | {row['retired']} |"
        )
    out.append("")
    return "\n".join(out)


def render_runtime_flags(payload: dict[str, Any]) -> str:
    """The closed flag type ``crate::runtime_flags`` reads from the environment.

    ``NAMES`` is sorted, so the runtime finds a name by binary search, and
    ``ALL`` and ``NAMES`` share the enum's order, so ``flag as usize`` indexes
    both.
    """

    names = registry_from_payload(payload).runtime_flag_names
    return "\n".join(
        [
            "// @generated by tools/gen_environment_registry.py from",
            "// src/molt/environment_registry.toml. DO NOT EDIT.",
            "",
            '/// Every `kind = "bool"` variable of the environment registry that',
            "/// `molt-runtime` owns. `crate::runtime_flags` reads them.",
            "#[allow(non_camel_case_types)]",
            "#[derive(Clone, Copy, Debug, PartialEq, Eq)]",
            "pub(crate) enum RuntimeFlag {",
            *(f"    {name}," for name in names),
            "}",
            "",
            "impl RuntimeFlag {",
            "    /// Every flag in declaration order: `ALL[flag as usize] == flag`.",
            f"    pub(crate) const ALL: [RuntimeFlag; {len(names)}] = [",
            *(f"        Self::{name}," for name in names),
            "    ];",
            "",
            "    /// Each flag's variable name, sorted: `NAMES[flag as usize]` names `flag`.",
            f"    pub(crate) const NAMES: [&str; {len(names)}] = [",
            *(f'        "{name}",' for name in names),
            "    ];",
            "}",
            "",
        ]
    )


def render_host_process_environment(payload: dict[str, Any]) -> str:
    """Project the selectors owned by the host-process budget authority."""
    names = [
        row["name"]
        for row in payload["variables"]
        if row["owner"] == HOST_PROCESS_OWNER
    ]
    return "\n".join(
        [
            "// @generated by tools/gen_environment_registry.py from",
            "// src/molt/environment_registry.toml. DO NOT EDIT.",
            "",
            "#[allow(non_camel_case_types)]",
            "#[derive(Clone, Copy, Debug, PartialEq, Eq)]",
            "pub enum HostProcessEnv {",
            *(f"    {name}," for name in names),
            "}",
            "",
            "impl HostProcessEnv {",
            "    pub const fn name(self) -> &'static str {",
            "        match self {",
            *(f'            Self::{name} => "{name}",' for name in names),
            "        }",
            "    }",
            "}",
            "",
        ]
    )


def render_guard_stems(payload: dict[str, Any]) -> str:
    """The closed stem type the guards compose ``<STEM><SUFFIX>`` names from.

    ``ty`` rejects an unregistered literal at a typed call site; the guards'
    stem authority (``molt.guard_scope.require_guard_stem``) refuses one at run time, which
    also covers stems built from variables.
    """

    registry = registry_from_payload(payload)
    names = [stem.name for stem in registry.stems]
    suffixes = [family.suffix for family in registry.families]
    return "\n".join(
        [
            "# @generated by tools/gen_environment_registry.py from",
            "# src/molt/environment_registry.toml. DO NOT EDIT.",
            '"""Guard scopes: the ``[[stem]]`` and ``[[family]]`` rows of the registry."""',
            "",
            "from __future__ import annotations",
            "",
            "from typing import Final, Literal",
            "",
            "GuardStem = Literal[",
            *(f'    "{name}",' for name in names),
            "]",
            "",
            "GUARD_STEMS: Final[frozenset[str]] = frozenset(",
            "    (",
            *(f'        "{name}",' for name in names),
            "    )",
            ")",
            "",
            "# Each registered ``<STEM><SUFFIX>`` budget suffix.",
            "GUARD_FAMILY_SUFFIXES: Final[frozenset[str]] = frozenset(",
            "    (",
            *(f'        "{suffix}",' for suffix in suffixes),
            "    )",
            ")",
            "",
        ]
    )


def build_option_rows(
    build: argparse.ArgumentParser, presentation: tuple[str, ...]
) -> dict[str, tuple[str, bool, str, tuple[str, ...]]]:
    """The build command's grammar, as the launcher's request key reads it.

    One row per option spelling: the spelling the key holds for it, whether
    it takes a value, its role and its choices. `presentation` names the
    options the key leaves out. An option of an arity the launcher's reader
    does not cover stops the render. So does a presentation option that takes
    a value and names no choices: the launcher drops the option from the key,
    so it must refuse every value the parser refuses.
    """
    roles = {"--quiet": "Quiet"}
    rows: dict[str, tuple[str, bool, str, tuple[str, ...]]] = {}
    presenting: set[str] = set()
    for action in build._actions:
        if not action.option_strings:
            if action.nargs != "?":
                raise SystemExit(
                    f"build positional {action.dest!r} has nargs {action.nargs!r}; "
                    "the launcher reads at most one optional positional"
                )
            continue
        if action.nargs not in (None, 0):
            raise SystemExit(
                f"build option {action.option_strings} has nargs {action.nargs!r}; "
                "the launcher reads flags and one-value options"
            )
        long = [name for name in action.option_strings if name.startswith("--")]
        listed = set(long) & set(presentation)
        presenting.update(listed)
        read = [roles[name] for name in long if name in roles]
        if read and not listed:
            raise SystemExit(f"the launcher reads {long}, so it must be presentation")
        role = read[0] if read else "Presents" if listed else "Selects"
        choices: tuple[str, ...] = ()
        if listed and action.nargs is None:
            if not action.choices or not all(
                isinstance(choice, str) for choice in action.choices
            ):
                raise SystemExit(
                    f"presentation option {long} takes a value and names no "
                    "choices; the launcher cannot refuse a bad value"
                )
            choices = tuple(action.choices)
        for spelling in action.option_strings:
            if not spelling.startswith("--") and len(spelling) != 2:
                raise SystemExit(f"build option {spelling!r} is not `-x` or `--name`")
            # A short spelling is keyed as its option's first long spelling.
            canonical = spelling if spelling.startswith("--") else long[0]
            rows[spelling] = (canonical, action.nargs is None, role, choices)
    missing = set(presentation) - presenting
    if missing:
        raise SystemExit(f"presentation options absent from build: {sorted(missing)}")
    return rows


_SELECTION_HEADER = (
    "// @generated by tools/gen_environment_registry.py from",
    "// src/molt/environment_registry.toml and its Python authorities. DO NOT EDIT.",
    "",
)


def _rust_strings(name: str, doc: str, values: Iterable[str]) -> list[str]:
    return [
        f"/// {doc}",
        f"pub(crate) const {name}: &[&str] = &[",
        *(f'    "{value}",' for value in values),
        "];",
        "",
    ]


def render_keyed_environment(payload: dict[str, Any]) -> str:
    """The names that no request key holds, each list sorted for binary search."""
    from molt import dx
    from molt.environment_registry import SESSION_ENVIRONMENT_KEYS

    registry = registry_from_payload(payload)
    neutral = sorted(
        {
            name
            for name in registry.registered_names()
            if registry.is_output_neutral(name)
        }
    )
    session = sorted(SESSION_ENVIRONMENT_KEYS)
    return "\n".join(
        [
            *_SELECTION_HEADER,
            *_rust_strings(
                "SESSION_NAMES",
                "Terminal-session names the request key leaves out (build_record).",
                session,
            ),
            *_rust_strings(
                "OUTPUT_NEUTRAL_NAMES",
                "Every output-neutral registry name, expanded (environment_registry).",
                neutral,
            ),
            *_rust_strings(
                "TRUE_VALUES",
                "dx.TRUE_VALUES, compared trimmed and lowercased.",
                sorted(dx.TRUE_VALUES),
            ),
        ]
    )


def render_launcher_selection() -> str:
    """The facts the native launcher's request key and record location read.

    Each comes from its one Python authority: DX's family-binding record, the
    storage rule of the compile cache and the checkout-state use resolution
    (HF-250). The option list is sorted for binary search.
    """
    from molt import checkout_state, custody_layout, disk_capacity, dx
    from molt.custody_layout import storage_rule
    from molt.durable_file_identity import VolumeKind

    relative = storage_rule("compile-cache").relative

    def build_options() -> list[str]:
        """`BUILD_OPTIONS`, sorted by spelling for binary search."""
        import argparse

        from molt.cli.entrypoint_parser import (
            BUILD_PRESENTATION_OPTIONS,
            _build_build_parser,
        )

        commands = next(
            action
            for action in _build_build_parser()._actions
            if isinstance(action, argparse._SubParsersAction)
        )
        rows = build_option_rows(commands.choices["build"], BUILD_PRESENTATION_OPTIONS)
        return [
            "/// What a build option does to the request key.",
            "#[derive(Clone, Copy, Debug, PartialEq, Eq)]",
            "pub(crate) enum BuildOptionRole {",
            "    /// It selects the output: the key holds it.",
            "    Selects,",
            "    /// It changes only what the build prints: the key leaves it out.",
            "    Presents,",
            "    /// Presentation that hides the success line.",
            "    Quiet,",
            "}",
            "",
            "/// One spelling of a build option (entrypoint_parser's build grammar).",
            "pub(crate) struct BuildOption {",
            "    pub spelling: &'static str,",
            "    /// The spelling the request key holds for this option.",
            "    pub canonical: &'static str,",
            "    /// It takes exactly one value.",
            "    pub value: bool,",
            "    pub role: BuildOptionRole,",
            "    /// The values the parser accepts for an option the key leaves out.",
            "    pub choices: &'static [&'static str],",
            "}",
            "",
            "/// Every spelling of every build option, sorted by spelling.",
            "pub(crate) const BUILD_OPTIONS: &[BuildOption] = &[",
            *(
                row
                for spelling, (canonical, value, role, choices) in sorted(rows.items())
                for row in (
                    "    BuildOption {",
                    f'        spelling: "{spelling}",',
                    f'        canonical: "{canonical}",',
                    f"        value: {str(value).lower()},",
                    f"        role: BuildOptionRole::{role},",
                    "        choices: &["
                    + ", ".join(f'"{choice}"' for choice in choices)
                    + "],",
                    "    },",
                )
            ),
            "];",
            "",
        ]

    return "\n".join(
        [
            *_SELECTION_HEADER,
            *build_options(),
            *_rust_strings(
                "COMPILE_CACHE_RELATIVE",
                'storage_rule("compile-cache").relative under an artifact root.',
                relative,
            ),
            "/// DX's explicit artifact root selector.",
            f'pub(crate) const ARTIFACT_ROOT_ENV: &str = "{dx.ARTIFACT_ROOT_ENV}";',
            "/// dx.artifact_root_binding_path's record name.",
            f'pub(crate) const ARTIFACT_BINDING_NAME: &str = "{dx.ARTIFACT_BINDING_NAME}";',
            "/// The legacy binding refused by DX pending explicit provisioning.",
            f'pub(crate) const ARTIFACT_BINDING_LEGACY_NAME: &str = "{dx._ARTIFACT_BINDING_LEGACY_NAME}";',
            "/// dx._ARTIFACT_BINDING_SCHEMA.",
            f'pub(crate) const ARTIFACT_BINDING_SCHEMA: &str = "{dx._ARTIFACT_BINDING_SCHEMA}";',
            "/// dx._ARTIFACT_BINDING_MAX_BYTES.",
            f"pub(crate) const ARTIFACT_BINDING_MAX_BYTES: u64 = {dx._ARTIFACT_BINDING_MAX_BYTES:_};",
            "/// DX's external artifact root capacity setting.",
            f'pub(crate) const ARTIFACT_FREE_ENV: &str = "{dx._ARTIFACT_FREE_ENV}";',
            "/// DX's default required external root capacity, in bytes.",
            f"pub(crate) const ARTIFACT_FREE_DEFAULT_BYTES: u64 = {dx._external_artifact_required_bytes({}):_};",
            "/// Bytes in one GiB, from the capacity authority.",
            f"pub(crate) const GIB_BYTES: u64 = {disk_capacity.capacity_bytes_from_gib(1.0):_};",
            "/// The capacity authority's volume responsiveness deadline, in nanoseconds.",
            f"pub(crate) const VOLUME_RESPONSE_DEADLINE_NS: u64 = {int(disk_capacity.VOLUME_RESPONSE_DEADLINE_SECONDS * 1e9):_};",
            "/// custody_layout._GIT_PATH_BYTES: a larger Git path record is refused.",
            f"pub(crate) const GIT_PATH_BYTES: u64 = {custody_layout._GIT_PATH_BYTES:_};",
            "/// checkout_state.USE_RESOLUTION_S in nanoseconds.",
            f"pub(crate) const USE_RESOLUTION_NS: u64 = {int(checkout_state.USE_RESOLUTION_S * 1e9):_};",
            "",
            "/// The on-disk durable volume identity kinds.",
            "#[derive(Debug, serde::Deserialize, PartialEq, Eq)]",
            "pub(crate) enum VolumeKind {",
            *(
                row
                for kind in VolumeKind
                for row in (
                    f'    #[serde(rename = "{kind.value}")]',
                    f"    {kind.name.title().replace('_', '')},",
                )
            ),
            "}",
            "",
        ]
    )


def generated_outputs() -> dict[Path, str]:
    """Each output path mapped to its exact generated text."""
    payload = build_payload(load_source())
    return {
        OUT_PY: render_python(payload),
        OUT_GUARD_STEMS: render_guard_stems(payload),
        OUT_DOC: render_doc(payload),
        OUT_RUNTIME_FLAGS: render_runtime_flags(payload),
        OUT_HOST_PROCESS_ENV: render_host_process_environment(payload),
        OUT_KEYED_ENVIRONMENT: render_keyed_environment(payload),
        OUT_LAUNCHER_SELECTION: render_launcher_selection(),
    }


def projection_is_current() -> bool:
    """True when every output matches the TOML authority (used by the gate)."""

    return not stale_outputs(generated_outputs())


def main(argv: list[str] | None = None) -> int:
    try:
        return generator_main(generated_outputs, argv, description=__doc__)
    except RegistryFormatError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
