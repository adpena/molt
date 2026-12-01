from __future__ import annotations

from molt.compilation_target import Target, TargetKind, admit_target, is_wasm_target

import os
import re
import tomllib
from pathlib import Path
from typing import (
    TYPE_CHECKING,
    Any,
    BinaryIO,
    Literal,
    Mapping,
    Sequence,
    cast,
    get_args,
)

from molt.backend_executable_names import (
    CODEGEN_BACKENDS,
    CodegenBackend,
    default_codegen_backend,
)
from molt.capability_policy import CapabilityInput
from molt.target_python import (
    TargetPythonVersion,
    _DEFAULT_TARGET_PYTHON_VERSION,
    _SUPPORTED_TARGET_PYTHON_VERSIONS,
    _parse_target_python_version,
)

if TYPE_CHECKING:
    from molt.cli.build_request import BuildProfile


def _read_project_toml(path: Path) -> dict[str, Any]:
    from molt import input_report

    if not input_report.active():
        return tomllib.loads(path.read_text(encoding="utf-8"))

    import hashlib
    import io

    from molt.toolchain_identity import iter_captured_file_chunks

    def consume(handle: BinaryIO, size: int) -> tuple[bytes, str]:
        content = b"".join(iter_captured_file_chunks(handle, size=size))
        return content, hashlib.sha256(content).hexdigest()

    content = input_report.read_consumed_input(path, consume)
    text = io.StringIO(content.decode("utf-8"), newline=None).read()
    return tomllib.loads(text)


def configuration_root(file: str | None) -> Path:
    """The project whose configuration a command reads: the entry file's, or
    the working directory's when there is no entry file."""
    from molt.cli.project_roots import _find_project_root

    if file:
        try:
            return _find_project_root(Path(file))
        except OSError:
            pass
    return _find_project_root(Path.cwd())


def _configuration_exists(path: Path) -> bool:
    from molt import input_report

    outcome = input_report.report_probe(path)
    if not input_report.active():
        return path.exists()
    if outcome is None:
        return False
    if outcome[0]:
        return True
    input_report.refuse(f"configuration lookup failed: {path}")
    return path.exists()


def _load_molt_config(project_root: Path) -> dict[str, Any]:
    """The project's `molt.toml` merged with `[tool.molt]` from
    `pyproject.toml`; unreadable or malformed files contribute nothing.

    Both candidates are lookups the resolved build request depends on: a
    `molt.toml` created or deleted beside an unchanged `pyproject.toml`
    changes the configuration, and a stat raises no audit event.
    """
    from molt import input_report

    config: dict[str, Any] = {}
    molt_toml = project_root / "molt.toml"
    if _configuration_exists(molt_toml):
        try:
            config.update(_read_project_toml(molt_toml))
        except OSError:
            input_report.refuse(f"configuration read failed: {molt_toml}")
        except tomllib.TOMLDecodeError:
            pass
    pyproject = project_root / "pyproject.toml"
    if _configuration_exists(pyproject):
        try:
            data = _read_project_toml(pyproject)
        except OSError:
            input_report.refuse(f"configuration read failed: {pyproject}")
            data = {}
        except tomllib.TOMLDecodeError:
            data = {}
        tool_cfg = data.get("tool", {}).get("molt", {})
        if tool_cfg:
            config.setdefault("tool", {})
            config["tool"].setdefault("molt", {})
            config["tool"]["molt"].update(tool_cfg)
    return config


def _project_requires_python(project_root: Path) -> str | None:
    pyproject = project_root / "pyproject.toml"
    if not _configuration_exists(pyproject):
        return None
    try:
        data = _read_project_toml(pyproject)
    except OSError as exc:
        raise ValueError(
            f"failed to read pyproject.toml at {pyproject}: {exc}"
        ) from exc
    except tomllib.TOMLDecodeError as exc:
        raise ValueError(f"invalid pyproject.toml at {pyproject}: {exc}") from exc
    project_cfg = data.get("project")
    if project_cfg is None:
        return None
    if not isinstance(project_cfg, dict):
        raise ValueError(f"project table in {pyproject} must be a TOML table")
    if "requires-python" not in project_cfg:
        return None
    raw = project_cfg["requires-python"]
    if not isinstance(raw, str) or not raw.strip():
        raise ValueError(
            f"project.requires-python in {pyproject} must be a non-empty string"
        )
    return raw


def _target_python_from_requires_python(
    requires_python: str | None,
) -> TargetPythonVersion:
    if not requires_python:
        return _DEFAULT_TARGET_PYTHON_VERSION
    from packaging.specifiers import InvalidSpecifier, SpecifierSet
    from packaging.version import Version

    try:
        specifier = SpecifierSet(requires_python)
    except InvalidSpecifier as exc:
        raise ValueError(
            f"invalid project.requires-python specifier {requires_python!r}"
        ) from exc
    # requires-python constrains the target; it does not choose the oldest.
    # The default target serves when the project admits it, else the newest
    # admitted target the project admits (owner decision 2026-11-16: the
    # latest minor is the primary target).
    admitted: list[TargetPythonVersion] = []
    for target in _SUPPORTED_TARGET_PYTHON_VERSIONS:
        release = f"{target.short}.{target.micro}"
        if target.release != "final":
            prefix = {"alpha": "a", "beta": "b", "candidate": "rc"}[target.release]
            release += f"{prefix}{target.serial}"
        if Version(release) in specifier:
            admitted.append(target)
    if _DEFAULT_TARGET_PYTHON_VERSION in admitted:
        return _DEFAULT_TARGET_PYTHON_VERSION
    if admitted:
        return max(admitted, key=lambda target: target.feature_version)
    supported = ", ".join(
        version.short for version in _SUPPORTED_TARGET_PYTHON_VERSIONS
    )
    raise ValueError(
        f"project.requires-python {requires_python!r} does not admit any "
        f"supported Molt target ({supported})"
    )


def _resolve_target_python_version(
    *,
    explicit: str | None,
    build_config: Mapping[str, Any] | None,
    project_root: Path,
) -> TargetPythonVersion:
    if explicit is not None and explicit.strip():
        return _parse_target_python_version(explicit)
    if build_config is not None:
        for key in (
            "python_version",
            "python-version",
            "target_python",
            "target-python",
        ):
            if key not in build_config:
                continue
            raw_config = build_config[key]
            if not isinstance(raw_config, str) or not raw_config.strip():
                raise ValueError(f"[tool.molt.build] {key} must be a non-empty string")
            return _parse_target_python_version(raw_config)
    return _target_python_from_requires_python(_project_requires_python(project_root))


ENTRY_OVERRIDE_ENV = "MOLT_ENTRY_MODULE"

# --- include-modules: the build's explicit reachability roots ------------------
#
# Modules the program reaches only by a runtime name (importlib with a computed
# string, a plugin registry) are invisible to the import plan. The build
# declares them as explicit roots: `--include-module NAME` (repeatable) and
# `[tool.molt.build] include-modules = [...]`, the same trade as Nuitka's
# `--include-module` and GraalVM's reachability metadata (doc 60 slice 1).
INCLUDE_MODULES_CONFIG_KEY = "include-modules"
_DOTTED_MODULE_NAME = re.compile(r"[A-Za-z_][A-Za-z0-9_]*(?:\.[A-Za-z_][A-Za-z0-9_]*)*")


def resolve_include_modules(
    *, flag: Sequence[str], build_cfg: Mapping[str, Any] | None
) -> tuple[str, ...]:
    """The union of the flag and config roots, sorted and deduplicated.

    Both sources declare roots, so they add. An entry that is not a dotted
    module name raises ``ValueError`` naming its source.
    """

    configured = (
        None if build_cfg is None else build_cfg.get(INCLUDE_MODULES_CONFIG_KEY)
    )
    if configured is None:
        configured = []
    if not isinstance(configured, list):
        raise ValueError(
            f"[tool.molt.build] {INCLUDE_MODULES_CONFIG_KEY} must be a list of "
            "module names"
        )
    names: set[str] = set()
    for source, values in (
        ("--include-module", list(flag)),
        (f"[tool.molt.build] {INCLUDE_MODULES_CONFIG_KEY}", configured),
    ):
        for value in values:
            if not isinstance(value, str) or not _DOTTED_MODULE_NAME.fullmatch(value):
                raise ValueError(
                    f"{source} entries must be dotted Python module names; "
                    f"invalid entry: {value!r}"
                )
            names.add(value)
    return tuple(sorted(names))


# --- stdlib_profile: the single config authority (doctrine D5, §4.4) ----------
#
# `stdlib_profile` is the user-facing runtime stdlib intent. The default
# "auto" means "choose the smallest concrete runtime tier that satisfies the
# reached-intrinsic feature set"; named tiers are explicit ceilings. This used
# to be resolved at four independent sites that each carried their own literal
# "micro" default (the build dispatcher, the `build()` API kwarg, the internal
# batch-server normalizer, and the module-graph closure reader). Those defaults
# could desync: the module-graph reader (`module_stdlib_policy`) reads
# `MOLT_STDLIB_PROFILE` to decide which modules enter the dependency closure,
# while the runtime-staticlib selector consumes the resolved kwarg to decide
# which prebuilt `.a`/`.lib` to link. When the two disagree (env-only `full`
# pulling `hashlib`/crypto modules into the closure while a `micro` staticlib is
# linked) the link fails on undefined full-profile intrinsics
# (`molt_pbkdf2_hmac`, `molt_scrypt`, ...).
#
# This module owns the closed profile types, their projected choices, the default,
# and the ONE precedence order. Every consumer routes through
# `resolve_stdlib_profile`. `build()` passes the resolved intent as a parameter
# to module-graph construction and to the runtime selector; the CLI never
# writes it back to the process environment. After backend IR reachability is
# known, `runtime_features` resolves that intent to one concrete runtime tier
# for artifact selection.
MOLT_STDLIB_PROFILE_ENV = "MOLT_STDLIB_PROFILE"
AUTO_STDLIB_PROFILE = "auto"
RuntimeStdlibProfile = Literal["micro", "edge", "standard", "server", "full"]
StdlibProfile = Literal["auto", RuntimeStdlibProfile]
RUNTIME_STDLIB_PROFILE_TIERS: tuple[RuntimeStdlibProfile, ...] = get_args(
    RuntimeStdlibProfile
)
DEFAULT_RUNTIME_STDLIB_PROFILE = RUNTIME_STDLIB_PROFILE_TIERS[0]
STDLIB_PROFILE_CHOICES: tuple[StdlibProfile, ...] = get_args(StdlibProfile)
DEFAULT_STDLIB_PROFILE = AUTO_STDLIB_PROFILE


def resolve_stdlib_profile(
    *,
    flag: str | None,
    build_cfg: Mapping[str, Any] | None = None,
    deploy_defaults: Mapping[str, Any] | None = None,
    env: Mapping[str, str] | None = None,
) -> tuple[StdlibProfile, str]:
    """Resolve the effective stdlib profile and report its provenance.

    Precedence (highest first):

    1. ``--stdlib-profile`` CLI flag.
    2. ``MOLT_STDLIB_PROFILE`` environment variable.
    3. ``[tool.molt.build].stdlib-profile`` / ``stdlib_profile`` toml config.
    4. The selected deploy-profile default.
    5. :data:`DEFAULT_STDLIB_PROFILE` (``"auto"``).

    The env var outranks toml/deploy/default. The resolved value then travels
    as a parameter to the module-graph closure and the runtime-staticlib
    selection, so both derive from the same value. Invalid values at any layer
    are ignored in favor of the next.

    Returns ``(profile, source)`` where ``source`` is one of ``"flag"``,
    ``"env"``, ``"config"``, ``"deploy-profile"``, or ``"default"``.
    """

    if isinstance(flag, str) and flag in STDLIB_PROFILE_CHOICES:
        return flag, "flag"

    env_map = os.environ if env is None else env
    env_value = env_map.get(MOLT_STDLIB_PROFILE_ENV)
    if env_value in STDLIB_PROFILE_CHOICES:
        return env_value, "env"

    if build_cfg is not None:
        cfg_value = build_cfg.get("stdlib_profile")
        if cfg_value is None:
            cfg_value = build_cfg.get("stdlib-profile")
        if isinstance(cfg_value, str) and cfg_value in STDLIB_PROFILE_CHOICES:
            return cast(StdlibProfile, cfg_value), "config"

    if deploy_defaults is not None:
        deploy_value = deploy_defaults.get("stdlib_profile")
        if isinstance(deploy_value, str) and deploy_value in STDLIB_PROFILE_CHOICES:
            return cast(StdlibProfile, deploy_value), "deploy-profile"

    return DEFAULT_STDLIB_PROFILE, "default"


def _config_value(config: Mapping[str, Any], path: list[str]) -> Any | None:
    current: Any = config
    for key in path:
        if not isinstance(current, Mapping) or key not in current:
            return None
        current = current[key]
    return current


def _coerce_bool(value: Any, default: bool) -> bool:
    if isinstance(value, bool):
        return value
    if isinstance(value, str):
        return value.strip().lower() in {"1", "true", "yes", "on"}
    return default


def _resolve_command_config(config: Mapping[str, Any], command: str) -> dict[str, Any]:
    cmd_cfg: dict[str, Any] = {}
    direct = _config_value(config, [command])
    if isinstance(direct, Mapping):
        cmd_cfg.update(direct)
    tool_cfg = _config_value(config, ["tool", "molt", command])
    if isinstance(tool_cfg, Mapping):
        cmd_cfg.update(tool_cfg)
    return cmd_cfg


def _resolve_build_config(config: Mapping[str, Any]) -> dict[str, Any]:
    build_config = _resolve_command_config(config, "build")
    if "fallback" in build_config:
        raise ValueError(
            "build configuration 'fallback' was removed; unsupported constructs fail at compile time"
        )
    if "codec" in build_config:
        raise ValueError(
            "build configuration 'codec' was removed; runtime codec packages select their own parsers"
        )
    return build_config


def _resolve_capabilities_config(
    config: Mapping[str, Any],
) -> CapabilityInput | None:
    for path in (["capabilities"], ["tool", "molt", "capabilities"]):
        caps = _config_value(config, path)
        if isinstance(caps, (list, str, dict)):
            return caps
    return None


def _select_capability_input(
    *candidates: CapabilityInput | None,
) -> CapabilityInput | None:
    """Select the first present policy while preserving explicit deny-all values."""
    return next((candidate for candidate in candidates if candidate is not None), None)


def _select_codegen_backend(
    target: str, backend_choice: str, *, build_profile: BuildProfile
) -> tuple[Target, CodegenBackend, str | None]:
    """Canonicalize ``--target llvm``/``--backend``; return target and backend.

    `--target llvm` is an alias for "native binary, LLVM backend": the LLVM
    backend emits host-native objects, so the runtime staticlib and the entire
    native link path are identical to `--target native`; the only difference
    is the codegen backend. Canonicalize it to `TargetKind.NATIVE`, preserving
    the shared runtime triple, stdlib object and native link policies, and
    return the backend separately.
    Without this, "llvm" leaks into the cargo `--target` slot, which expects a
    rustc target triple, and the runtime build fails with "could not find
    specification for target \"llvm\"".

    "auto" follows `default_codegen_backend`: LLVM for a WebAssembly target
    and for a release build, Cranelift for a native dev build; a WebAssembly
    target admits only LLVM. `build`, `factgraph`, the
    batch build server and `internal-backend-build` all select here, so a
    prewarm builds the backend feature lane the build dispatches. The caller passes the backend to
    `build()`; the backend process receives it in its own environment mapping
    (`CodegenSelection.environment`). This function never writes `os.environ`.
    """
    # The backend an error result carries; the caller reports the error.
    refused = default_codegen_backend(wasm=False, release=build_profile == "release")
    if target == "llvm":
        if backend_choice not in {"auto", "llvm"}:
            return (
                TargetKind.NATIVE,
                refused,
                (
                    "`--target llvm` selects the LLVM backend; it conflicts "
                    f"with `--backend {backend_choice}`. Use `--target native "
                    "--backend llvm` to mix, or drop one flag."
                ),
            )
        backend_choice = "llvm"
        target = "native"
    try:
        selected_target = admit_target(target)
    except ValueError as exc:
        return TargetKind.NATIVE, refused, str(exc)
    if backend_choice == "auto":
        backend_choice = default_codegen_backend(
            wasm=is_wasm_target(selected_target), release=build_profile == "release"
        )
    if backend_choice not in CODEGEN_BACKENDS:
        choices = ", ".join(("auto", *CODEGEN_BACKENDS))
        return (
            TargetKind.NATIVE,
            refused,
            (f"Unknown backend {backend_choice!r}; expected one of: {choices}."),
        )
    if is_wasm_target(selected_target) and backend_choice != "llvm":
        return (
            TargetKind.NATIVE,
            refused,
            (
                f"`--target {target}` compiles through LLVM's wasm32 target; "
                f"`--backend {backend_choice}` has no WebAssembly code generator. "
                "Drop `--backend` or pass `--backend llvm`."
            ),
        )
    return selected_target, backend_choice, None
