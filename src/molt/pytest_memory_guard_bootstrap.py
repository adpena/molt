from __future__ import annotations

from molt.typed_cache import typed_cache

import functools
import json
import os
import shlex
import subprocess
from collections.abc import Mapping, Sequence
from pathlib import Path, WindowsPath
import sys
import time
from typing import TYPE_CHECKING, Any, NamedTuple, cast

if TYPE_CHECKING:
    from pytest import Config


from molt._host_exit import process_returncode_for_direct_os_exit
from molt.source_root import compiler_source_root
from molt.process_environment import ProcessEnvironment, ProcessEnvironmentBuilder
from molt.process_spawn import (
    ProcessGroupKwargs,
    hidden_windows_process_group_kwargs,
    inherit_stdio_kwargs,
)
from molt.memory_guard_paths import (
    ACTIVE_DIRNAME,
    PYTEST_CURRENT_TEST_FILE_MAX_BYTES,
    canonical_pytest_current_test_file_path,
    pytest_custody_artifact_path as _pytest_custody_artifact_path,
    pytest_custody_path_is_canonical as _pytest_custody_path_is_canonical,
    pytest_guard_summary_dir as _pytest_guard_summary_dir,
)

# sitecustomize imports this module in every Python process. Defer DX and
# artifact setup to test consumers. Retain the leaf path helpers above: phase
# reporting must also work while tests replace the imported Molt package.

ROOT = Path(__file__).resolve().parents[2]
# Test/guard inputs follow source selection; writable custody remains separate.
SOURCE_ROOT = compiler_source_root()
PYTEST_OUTER_GUARD_REEXEC_ENV = "MOLT_PYTEST_OUTER_GUARD_REEXEC"
TEST_SCRIPT_OUTER_GUARD_REEXEC_ENV = "MOLT_TEST_SCRIPT_OUTER_GUARD_REEXEC"
PYTEST_CURRENT_TEST_FILE_ENV = "MOLT_PYTEST_CURRENT_TEST_FILE"
ACTIVE_GUARD_TOKEN_ENV = "MOLT_MEMORY_GUARD_TOKEN"
ACTIVE_GUARD_MARKER_ENV = "MOLT_MEMORY_GUARD_MARKER"
PROOF_QUEUE_ENV = "MOLT_PROOF_QUEUE"
PROOF_QUEUE_RUN_ID_ENV = "MOLT_PROOF_QUEUE_RUN_ID"
PROOF_QUEUE_DB_ENV = "MOLT_PROOF_QUEUE_DB"
PYTEST_COMMAND_NAMES = frozenset({"pytest", "py.test", "pytest.exe", "py.test.exe"})
PYTEST_GUARD_PLUGIN_NAMES = frozenset(
    {
        "molt.pytest_memory_guard_bootstrap",
        "molt.pytest_memory_guard_config_plugin",
    }
)
PYTHON_OPTIONS_WITH_ARGUMENT = frozenset({"-W", "-X"})
MAX_CURRENT_TEST_TEXT = 4096


def _bind_confirmed_test_repository() -> None:
    """Expose repository tooling only after a test invocation is identified.

    Importing this package or its sitecustomize entry point must not turn the
    entire checkout (including artifacts) into an ordinary Python import root.
    """
    root = str(SOURCE_ROOT)
    if root not in sys.path:
        sys.path.insert(0, root)


def reexeced_here(environ: Mapping[str, str], name: str) -> bool:
    """Whether this checkout's bootstrap set the re-exec marker ``name``."""
    return environ.get(name) == str(ROOT)


def _is_windows_process_model() -> bool:
    return os.name == "nt"


def _flush_standard_streams() -> None:
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.flush()
        except (OSError, ValueError):
            pass


def _process_exit_code(returncode: int | None) -> int:
    return process_returncode_for_direct_os_exit(
        returncode,
        windows=_is_windows_process_model(),
    )


def _windows_process_group_kwargs() -> ProcessGroupKwargs:
    return hidden_windows_process_group_kwargs(
        windows=_is_windows_process_model(),
        subprocess_module=subprocess,
    )


def handoff_to_outer_guard(argv: Sequence[str], env: ProcessEnvironment) -> None:
    if _is_windows_process_model():
        try:
            completed = subprocess.run(
                list(argv),
                env=env.child_block(),
                check=False,
                **inherit_stdio_kwargs(),
                **_windows_process_group_kwargs(),
            )
        except KeyboardInterrupt:
            _flush_standard_streams()
            os._exit(130)
        except OSError as exc:
            print(
                f"pytest memory guard bootstrap: spawn failed: {exc}", file=sys.stderr
            )
            _flush_standard_streams()
            os._exit(127)
        _flush_standard_streams()
        os._exit(_process_exit_code(completed.returncode))
    os.execvpe(argv[0], list(argv), env.child_block())


def _orig_argv_pytest_module_args(orig: Sequence[str]) -> tuple[str, ...] | None:
    idx = 1
    while idx < len(orig):
        arg = orig[idx]
        if arg == "-m":
            if idx + 1 < len(orig) and orig[idx + 1] == "pytest":
                return tuple(orig[idx + 2 :])
            return None
        if arg == "-c":
            return None
        if not arg.startswith("-"):
            return None
        if arg in PYTHON_OPTIONS_WITH_ARGUMENT:
            idx += 2
            continue
        idx += 1
    return None


def python_pytest_invocation_args(
    *,
    orig_argv: Sequence[str] | None = None,
    runtime_argv: Sequence[str] | None = None,
) -> tuple[str, ...] | None:
    orig = list(orig_argv if orig_argv is not None else getattr(sys, "orig_argv", []))
    runtime = list(runtime_argv if runtime_argv is not None else sys.argv)
    module_args = _orig_argv_pytest_module_args(orig)
    if module_args is not None:
        return module_args
    if len(orig) >= 2 and Path(orig[1]).name in PYTEST_COMMAND_NAMES:
        return tuple(orig[2:])
    if runtime and Path(runtime[0]).name in PYTEST_COMMAND_NAMES:
        return tuple(runtime[1:])
    return None


def current_test_file_path(
    *, pid: int | None = None, environ: Mapping[str, str] | None = None
) -> Path:
    return _pytest_custody_artifact_path(
        ROOT, "pytest", "current-test", pid=pid, environ=environ
    )


def outer_guard_summary_dir(
    environ: Mapping[str, str] | None = None,
) -> Path:
    """Project pytest evidence from the active memory-guard custody root."""

    return _pytest_guard_summary_dir(ROOT, environ)


# Current-test files this process admitted, keyed by process: a forked child
# admits its own.
_ADMITTED_CURRENT_TEST_FILES: set[tuple[int, str]] = set()


def install_pytest_current_test_file_env() -> Path:
    """Admit the current-test file under the custody root, then keep it.

    The outer guard reads the path it allocated for this process. A test
    session later points the guards its tests start at a session-scoped
    state root; a path this process already admitted stays admitted, so that
    change cannot move the record the outer guard reads.
    """
    raw = os.environ.get(PYTEST_CURRENT_TEST_FILE_ENV)
    if raw is not None and (os.getpid(), raw) in _ADMITTED_CURRENT_TEST_FILES:
        return Path(raw)
    path = canonical_pytest_current_test_file_path(
        ROOT,
        raw,
        fallback_kind="pytest",
        environ=os.environ,
    )
    os.environ[PYTEST_CURRENT_TEST_FILE_ENV] = str(path)
    _ADMITTED_CURRENT_TEST_FILES.add((os.getpid(), str(path)))
    return path


def _safe_current_test_record_part(value: str, default: str) -> str:
    cleaned = "".join(ch if ch.isalnum() or ch in {"-", "_"} else "-" for ch in value)
    cleaned = cleaned.strip("-_")
    return cleaned or default


# This process's xdist worker id, from xdist's own `config.workerinput`. A
# pytest that a test starts inherits PYTEST_XDIST_WORKER from its worker, so
# the environment would make that nested controller publish as a worker.
_XDIST_WORKER_ID: str | None = None
# Whether this process is an xdist controller: it distributes tests and runs
# none, so its aggregate record never stands for a process running tests.
_XDIST_CONTROLLER = False


def _pytest_current_test_worker_record_path(root_path: Path) -> Path:
    worker = _XDIST_WORKER_ID
    if not worker:
        return root_path
    safe_worker = _safe_current_test_record_part(worker, "worker")
    return root_path.with_name(f"{root_path.name}.d") / (
        f"{safe_worker}-{os.getpid()}_current-test.json"
    )


def _bounded_text(value: object) -> str:
    text = "" if value is None else str(value)
    if len(text) <= MAX_CURRENT_TEST_TEXT:
        return text
    return f"{text[:MAX_CURRENT_TEST_TEXT]}...<truncated>"


def _pytest_args_disable_cacheprovider(args: Sequence[str]) -> bool:
    idx = 0
    while idx < len(args):
        arg = args[idx]
        if arg == "-p":
            if idx + 1 < len(args) and args[idx + 1] == "no:cacheprovider":
                return True
            idx += 2
            continue
        if arg in {"-pno:cacheprovider", "-p=no:cacheprovider"}:
            return True
        idx += 1
    return False


def _pytest_args_have_cache_dir(args: Sequence[str]) -> bool:
    idx = 0
    while idx < len(args):
        arg = args[idx]
        if arg == "-o":
            if idx + 1 < len(args) and args[idx + 1].startswith("cache_dir="):
                return True
            idx += 2
            continue
        if arg.startswith("-o"):
            option = arg[2:].lstrip("=")
            if option.startswith("cache_dir="):
                return True
        idx += 1
    return False


def guarded_pytest_cache_dir() -> Path:
    """Keep queue caches in run scratch and direct caches in checkout control state.

    The queue owns each run's outputs. Direct worktrees keep separate caches,
    so sibling worktrees never overwrite each other's ``lastfailed``.
    """
    from molt.dx import PROOF_SCRATCH_ROOT_ENV

    if os.environ.get(PROOF_SCRATCH_ROOT_ENV, "").strip():
        from molt.temporary_artifacts import execution_scratch

        return execution_scratch(os.environ) / "pytest-cache"
    from molt.checkout_state import checkout_scratch_state_dir

    return checkout_scratch_state_dir("pytest-cache", ROOT, os.environ)


def install_pytest_cache_dir_arg(args: list[str]) -> bool:
    if _pytest_args_disable_cacheprovider(args) or _pytest_args_have_cache_dir(args):
        return False
    args.extend(["-o", f"cache_dir={guarded_pytest_cache_dir()}"])
    return True


def install_pytest_cache_dir_config(
    early_config: object,
    args: Sequence[str],
) -> bool:
    if _pytest_args_disable_cacheprovider(args) or _pytest_args_have_cache_dir(args):
        return False
    inicfg = getattr(early_config, "_inicfg", None)
    if not isinstance(inicfg, dict):
        return False
    from _pytest.config.findpaths import ConfigValue

    inicfg["cache_dir"] = ConfigValue(
        str(guarded_pytest_cache_dir()),
        origin="override",
        mode="ini",
    )
    inicache = getattr(early_config, "_inicache", None)
    if isinstance(inicache, dict):
        inicache.pop("cache_dir", None)
    return True


def _ensure_windows_readable_dir(path: Path) -> None:
    mode = 0o755 if _is_windows_process_model() else 0o777
    path.mkdir(mode=mode, parents=True, exist_ok=True)


def guarded_pytest_temp_root() -> Path:
    """Share the executable-output owner used by all guarded test helpers."""
    from molt.temporary_artifacts import execution_scratch

    return execution_scratch(os.environ)


def _pytest_user_temp_root(temproot: Path) -> Path:
    try:
        from _pytest.tmpdir import get_user

        user = get_user() or "unknown"
    except Exception:
        user = "unknown"
    return temproot / f"pytest-of-{user}"


def run_context_test_env(
    environ: Mapping[str, str], *, repo_root: Path = ROOT
) -> ProcessEnvironment:
    """Return ``environ`` with the run context's Molt roots for a test process.

    A test builds where a developer run does: the Cargo target, build state
    and compile cache resolve through `molt.dx.RunContext`, never to the
    CLI's `<checkout>/target` default (HF-114). Every guarded test handoff
    and every pytest process applies it. Explicit Molt roots stay; host temp
    variables are replaced by canonical scratch, including tempfile's cache.
    """
    from molt.dx import MOLT_ROOT_ENV_KEYS, RunContext

    keys = (*MOLT_ROOT_ENV_KEYS, "TMPDIR", "TMP", "TEMP")
    selected = RunContext(repo_root, session_prefix="pytest").canonical_env(
        environ, create_dirs=False, force_default_keys=("TMPDIR", "TMP", "TEMP")
    )
    return ProcessEnvironment(environ).updated({key: selected[key] for key in keys})


def install_pytest_run_context() -> None:
    """Enter the run context's Molt roots in this pytest process.

    The guard handoff already did when it started this session; a session
    that started under another guard (the proof queue) gets them here.
    """

    os.environ.update(run_context_test_env(os.environ))
    import tempfile
    from molt.dx import scratch_root

    tempfile.tempdir = str(scratch_root(ROOT, os.environ, create=True))


def install_pytest_custody_roots() -> bool:
    raw_temproot = os.environ.get("PYTEST_DEBUG_TEMPROOT")
    temproot = (
        Path(raw_temproot).expanduser() if raw_temproot else guarded_pytest_temp_root()
    )
    cache_dir = guarded_pytest_cache_dir()
    if _is_windows_process_model():
        _ensure_windows_readable_dir(temproot)
        _ensure_windows_readable_dir(_pytest_user_temp_root(temproot))
        _ensure_windows_readable_dir(cache_dir)
        _ensure_windows_readable_dir(cache_dir / "v" / "cache")
    else:
        temproot.mkdir(parents=True, exist_ok=True)
    if raw_temproot:
        return False
    os.environ["PYTEST_DEBUG_TEMPROOT"] = str(temproot)
    return True


def _pytest_addopts_from_env(environ: Mapping[str, str]) -> tuple[str, ...]:
    raw = environ.get("PYTEST_ADDOPTS", "")
    if not raw.strip():
        return ()
    try:
        return tuple(shlex.split(raw))
    except ValueError as exc:
        raise SystemExit(f"Invalid PYTEST_ADDOPTS: {exc}") from exc


# Startup probes execute this source outside sys.modules, and sitecustomize
# imports it in every process, so these records are NamedTuples, not dataclasses.
class PytestTarget(NamedTuple):
    """One test path that a pytest argv selects, optionally narrowed to a node.

    ``path`` is pytest's spelling of the file or directory, relative to the
    invocation directory unless absolute, without a ``./`` prefix or a trailing
    slash. ``node`` is the text after the first ``::``, where pytest splits it
    (a parametrization may hold more ``::``), or None for the whole path.
    """

    path: str
    node: str | None

    @classmethod
    def from_argument(cls, value: str) -> PytestTarget:
        path, separator, node = value.partition("::")
        while path.startswith("./"):
            path = path[2:]
        return cls(path.rstrip("/") or path, node if separator else None)

    def __str__(self) -> str:
        return self.path if self.node is None else f"{self.path}::{self.node}"


class PytestArguments(NamedTuple):
    """pytest's own reading of one argument list, before any configuration."""

    targets: tuple[PytestTarget, ...]
    pyargs: bool
    override_ini: tuple[str, ...]
    inifile: str | None
    rootdir: str | None
    plugins: tuple[str, ...]
    noconftest: bool
    confcutdir: str | None
    basetemp: str | None
    filters_cases: bool


class PytestRun(NamedTuple):
    """What one pytest invocation reads, and what Molt custody refuses in it.

    ``effective`` is the argument list pytest parses after it reads its
    configuration: the selected file's ``addopts`` (with ``-o`` applied), then
    ``PYTEST_ADDOPTS``, then the argv. It is None when custody refused the run
    before it could be read without side effects.
    """

    inipath: Path | None
    effective: PytestArguments | None
    violations: tuple[str, ...]


# The plugins that the repository's addopts load for pytest custody.
PYTEST_CUSTODY_PLUGINS = (
    "molt.pytest_memory_guard_config_plugin",
    "molt.pytest_capacity_plugin",
)


@typed_cache(maxsize=2)
def _pytest_argument_parser(plugin_options: bool) -> Any:
    """pytest's own argument parser: its builtin options, and plugin options on request.

    Only pytest knows which of its options take a value, so its parser tells
    targets from option values. pytest selects its configuration file from a
    parse that knows only its builtin options (``Config._preparse`` loads
    plugins afterwards), so the builtin parser reads configuration exactly.
    ``plugin_options`` adds the options of every installed ``pytest11`` plugin
    and of the custody plugins, such as ``--molt-worker-memory-gb``, so that an
    option's separate value never reads as a target. That imports the plugins.
    In a process that then runs pytest, the import would precede pytest's
    assertion-rewrite hook, which could no longer rewrite them and would warn,
    so only a caller outside pytest asks for it. An option this parser does not
    know leaves its separate value as one more target.
    """
    # pytest exposes no public parser constructor; get_config is the entry its
    # own plugin bootstrap uses.
    from _pytest.config import get_config

    config = get_config()
    if plugin_options:
        config.pluginmanager.load_setuptools_entrypoints("pytest11")
        for name in PYTEST_CUSTODY_PLUGINS:
            config.pluginmanager.import_plugin(name)
    return config._parser


def parse_pytest_arguments(
    arguments: Sequence[str], *, plugin_options: bool
) -> PytestArguments:
    """Read one pytest argument list with pytest's own parser (HF-179).

    ``plugin_options`` is ``_pytest_argument_parser``'s. Callers refuse ``@``
    arguments first: the parser would read such a file.
    """
    from _pytest.config.exceptions import UsageError

    values = [str(value) for value in arguments]
    if any(value.startswith("@") for value in values):
        raise ValueError("pytest @-files are read only after custody refuses them")
    try:
        parser = _pytest_argument_parser(plugin_options)
        namespace, _unknown = parser.parse_known_and_unknown_args(values)
    except UsageError as exc:
        raise ValueError(f"invalid pytest arguments: {exc}") from exc
    return PytestArguments(
        targets=tuple(
            PytestTarget.from_argument(str(value))
            for value in getattr(namespace, "file_or_dir", None) or ()
        ),
        pyargs=bool(getattr(namespace, "pyargs", False)),
        override_ini=tuple(getattr(namespace, "override_ini", None) or ()),
        inifile=getattr(namespace, "inifilename", None) or None,
        rootdir=getattr(namespace, "rootdir", None) or None,
        plugins=tuple(
            str(value) for value in getattr(namespace, "plugins", None) or ()
        ),
        noconftest=bool(getattr(namespace, "noconftest", False)),
        confcutdir=getattr(namespace, "confcutdir", None) or None,
        basetemp=getattr(namespace, "basetemp", None) or None,
        filters_cases=bool(
            "--skip-slow" in values
            or namespace.markexpr
            or namespace.keyword
            or namespace.deselect
            or namespace.lf
            or namespace.stepwise
            or namespace.stepwise_skip
            or namespace.collectonly
        ),
    )


def configured_pytest_addopts(
    arguments: PytestArguments, *, invocation_dir: Path
) -> tuple[Path | None, tuple[str, ...]]:
    """The configuration file pytest selects in ``invocation_dir``, and its addopts.

    pytest's own ``determine_setup`` chooses the file from ``-c``,
    ``--rootdir`` and the targets and applies ``-o`` over it. Relative
    spellings are anchored at ``invocation_dir``, not at this process's working
    directory.
    """
    from _pytest.config.exceptions import UsageError
    from _pytest.config.findpaths import determine_setup
    from _pytest.outcomes import Failed

    def anchored(value: str) -> str:
        path = Path(value)
        return str(path if path.is_absolute() else invocation_dir / path)

    try:
        _rootpath, inipath, inicfg, _ignored = determine_setup(
            inifile=anchored(arguments.inifile) if arguments.inifile else None,
            override_ini=arguments.override_ini,
            args=[anchored(target.path) for target in arguments.targets],
            rootdir_cmd_arg=(
                anchored(os.path.expandvars(arguments.rootdir))
                if arguments.rootdir
                else None
            ),
            invocation_dir=invocation_dir,
        )
    except (OSError, UsageError, Failed) as exc:
        raise ValueError(
            f"pytest configuration in {invocation_dir} is unreadable: {exc}"
        ) from exc
    configured = inicfg.get("addopts")
    if configured is None:
        return inipath, ()
    value = configured.value
    if isinstance(value, str) and configured.mode == "ini":
        return inipath, tuple(shlex.split(value))
    if isinstance(value, list) and all(isinstance(item, str) for item in value):
        return inipath, tuple(value)
    raise ValueError(f"pytest addopts in {inipath} must be a string or a string list")


def _within(path: Path, directory: Path) -> bool:
    return path == directory or directory in path.parents


def _file_identity(path: Path) -> tuple[int, int] | None:
    try:
        found = path.stat()
    except OSError:
        return None
    return found.st_dev, found.st_ino


def _lies_in_or_holds(path: Path, root: Path) -> bool:
    """Whether ``path``, as given or resolved, lies in ``root`` or holds it.

    Text and file identity both decide: a case-insensitive filesystem
    (macOS's default) spells one directory many ways, and a mount without
    stable inode numbers defeats identity alone.
    """
    root_identity = _file_identity(root)
    holders = {_file_identity(holder) for holder in (root, *root.parents)}
    holders.discard(None)
    for candidate in (path, path.resolve()):
        if _within(candidate, root) or _within(root, candidate):
            return True
        if _file_identity(candidate) in holders:
            return True
        if root_identity is not None and any(
            _file_identity(ancestor) == root_identity for ancestor in candidate.parents
        ):
            return True
    return False


def read_pytest_run(
    args: Sequence[str],
    *,
    environ: Mapping[str, str],
    invocation_dir: Path,
    plugin_options: bool,
    repository_root: Path = SOURCE_ROOT,
) -> PytestRun:
    """Read one pytest invocation as pytest will, and check Molt custody on it.

    This is the one custody check over the effective arguments, shared by the
    sitecustomize bootstrap and proof-queue admission (HF-179). It refuses
    ``@`` argument files, which pytest reads outside every source snapshot,
    and an ``addopts`` override, which drops the repository addopts that load
    the custody plugins. A run in the repository must use the repository's
    configuration with its custody plugins enabled and its conftest kept. An
    explicit ``--basetemp`` must lie outside the checkout: pytest deletes that
    directory before the run.

    The configuration is selected from the builtin options, as pytest selects
    it. ``plugin_options`` also reads the plugins' options in the effective
    arguments, so their targets are exact; only a caller outside the pytest
    process passes it (``_pytest_argument_parser``). Without it, a plugin
    option's separate value is one more target, which can only place the run
    in the repository and never relaxes custody.
    """
    env_addopts = _pytest_addopts_from_env(environ)
    argfiles = [value for value in (*env_addopts, *args) if str(value).startswith("@")]
    if argfiles:
        return PytestRun(
            None,
            None,
            (
                "Molt pytest custody refuses pytest argument files; pytest reads "
                f"{', '.join(map(str, argfiles))} outside every source snapshot. "
                "Pass the arguments directly.",
            ),
        )
    violations: list[str] = []
    # Arguments pytest itself rejects end the run before any test; custody
    # reports them instead of failing with a traceback.
    try:
        submitted = parse_pytest_arguments((*env_addopts, *args), plugin_options=False)
    except ValueError as exc:
        return PytestRun(None, None, (str(exc),))
    overrides = [
        item
        for item in submitted.override_ini
        if item.split("=", 1)[0].strip() == "addopts"
    ]
    if overrides:
        violations.append(
            "Molt pytest custody requires the repo pytest config; "
            f"-o/--override-ini {', '.join(overrides)!r} replaces the addopts "
            "that load its custody plugins and is not allowed."
        )
    try:
        inipath, configured = configured_pytest_addopts(
            submitted, invocation_dir=invocation_dir
        )
    except ValueError as exc:
        return PytestRun(None, None, (*violations, str(exc)))
    if any(value.startswith("@") for value in configured):
        return PytestRun(
            inipath,
            None,
            (
                *violations,
                f"Molt pytest custody refuses argument files in the addopts of {inipath}.",
            ),
        )
    try:
        effective = parse_pytest_arguments(
            (*configured, *env_addopts, *args), plugin_options=plugin_options
        )
    except ValueError as exc:
        return PytestRun(inipath, None, (*violations, str(exc)))
    root = repository_root.resolve()
    repository_config = root / "pyproject.toml"
    selected = inipath.resolve() if inipath is not None else None
    invocation = invocation_dir.resolve()
    in_repository = _within(invocation, root) or any(
        _within((invocation / target.path).resolve(), root)
        for target in submitted.targets
    )
    if submitted.inifile is not None and selected != repository_config:
        violations.append(
            "Molt pytest custody requires the repo pytest config; "
            f"unsafe -c {submitted.inifile!r} is not allowed."
        )
    elif in_repository and selected != repository_config:
        violations.append(
            "Molt pytest custody requires the repo pytest config; a run in the "
            f"repository reads {selected or 'no pytest configuration file'}."
        )
    if effective.noconftest:
        violations.append(
            "Molt pytest custody requires tests/conftest.py; "
            "--noconftest is not allowed. Run under tools/memory_guard.py "
            "and the repo pytest hooks instead."
        )
    if effective.confcutdir is not None:
        confcutdir = (invocation / Path(effective.confcutdir).expanduser()).resolve()
        if confcutdir not in {root, root / "tests"}:
            violations.append(
                "Molt pytest custody requires the repo pytest hooks; "
                f"unsafe --confcutdir={effective.confcutdir!r} is not allowed."
            )
    if effective.basetemp is not None:
        # pytest deletes a given basetemp before the run, at the path
        # os.path.abspath gives it: no `~` expansion, and a symlink is the
        # path itself. Scratch never lies in the checkout
        # (molt.custody_layout.scratch_root), so neither may that path or
        # the directory it reaches, however the filesystem spells them; and
        # a basetemp that holds the checkout would delete it with every
        # sibling worktree.
        basetemp = Path(os.path.abspath(invocation / effective.basetemp))
        if _lies_in_or_holds(basetemp, root):
            violations.append(
                "Molt pytest custody keeps pytest's deleted --basetemp apart from "
                f"the checkout; --basetemp={effective.basetemp!r} lies in or holds {root}. "
                "Use a directory under the run's scratch root."
            )
    custody_names = PYTEST_GUARD_PLUGIN_NAMES | set(PYTEST_CUSTODY_PLUGINS)
    for plugin in effective.plugins:
        name = plugin.strip()
        if name.lower().startswith("no:") and name[3:].strip() in custody_names:
            violations.append(
                "Molt pytest custody requires the memory-guard pytest "
                f"plugins; disabling {name[3:].strip()!r} is not allowed."
            )
    if selected == repository_config:
        missing = [
            name for name in PYTEST_CUSTODY_PLUGINS if name not in effective.plugins
        ]
        if missing:
            violations.append(
                "Molt pytest custody requires the custody plugins that the repo "
                f"addopts load; {', '.join(missing)} would not load."
            )
    return PytestRun(selected, effective, tuple(violations))


def validate_pytest_guardable_env(
    environ: Mapping[str, str],
    *,
    args: Sequence[str] = (),
    invocation_dir: Path | None = None,
) -> None:
    """Refuse a pytest run that Molt custody cannot hold (``read_pytest_run``).

    This runs in the pytest process before pytest starts, so it imports no
    plugin: pytest imports its plugins itself.
    """
    run = read_pytest_run(
        args,
        environ=environ,
        invocation_dir=Path.cwd() if invocation_dir is None else invocation_dir,
        plugin_options=False,
    )
    if run.violations:
        raise SystemExit("\n".join(run.violations))


def enclosing_guard_pid(environ: Mapping[str, str]) -> int | None:
    """The pid of the memory guard ``environ`` names, or None.

    tools/memory_guard.py gives each guarded child ``MOLT_MEMORY_GUARD_ACTIVE=1``
    and its own pid. This reads only the environment. Whether that guard
    still runs is ``live_enclosing_guard_pid``; whether it is this checkout's
    guard holding this process for test custody is ``outer_memory_guard_active``.
    """
    if environ.get("MOLT_MEMORY_GUARD_ACTIVE") != "1":
        return None
    try:
        guard_pid = int(environ.get("MOLT_MEMORY_GUARD_PID", ""))
    except ValueError:
        return None
    if guard_pid <= 0:
        return None
    return guard_pid


def live_enclosing_guard_pid(environ: Mapping[str, str]) -> int | None:
    """The pid of the memory guard ``environ`` names while it runs, or None.

    Any checkout's guard counts, whether it runs as tools/memory_guard.py or
    inside a tool's own process (harness_memory_guard calls ``run_guarded``
    in-process): each closes every descendant when its command returns, so a
    service this process starts would die with the guard's command. A dead
    guard's leftover variables name no live process. A reused pid reads as a
    guard, so a caller that refuses under a guard refuses more, never less.
    ``outer_memory_guard_active`` asks the narrower test-custody question.
    """
    pid = enclosing_guard_pid(environ)
    if pid is None:
        return None
    # Imported here: every interpreter start loads this module.
    from molt.process_model import pid_alive

    try:
        return pid if pid_alive(pid) else None
    except OSError:
        return pid  # An unknown observation is not proven death.


def _command_is_repo_memory_guard(command: str) -> bool:
    guard_path = str(SOURCE_ROOT / "tools" / "memory_guard.py")
    return guard_path in command or "tools/memory_guard.py" in command


def _active_guard_marker_valid(
    environ: Mapping[str, str],
    *,
    guard_pid: int,
) -> bool:
    token = environ.get(ACTIVE_GUARD_TOKEN_ENV, "").strip()
    marker_raw = environ.get(ACTIVE_GUARD_MARKER_ENV, "").strip()
    if guard_pid <= 0 or len(token) < 16 or not marker_raw:
        return False
    marker = Path(marker_raw).expanduser()
    try:
        marker_resolved = marker.resolve(strict=False)
    except OSError:
        return False
    # The marker lives in its own guard's active directory. Do not compare it
    # with this process's state root: a test session points the guards its
    # tests start at another root, and its children still belong to the outer
    # guard. The record below binds name, pid, token, status and guard path.
    if marker_resolved.parent.name != ACTIVE_DIRNAME:
        return False
    from tools.memory_guard_core.active_custody import read_published_marker_record

    record = read_published_marker_record(marker)
    payload = record.payload
    if not record.accepts_inherited_guard or payload is None:
        return False
    if payload.get("pid") != guard_pid or payload.get("token") != token:
        return False
    guard_path = payload.get("path")
    if not isinstance(guard_path, str):
        return False
    try:
        return Path(guard_path).resolve(strict=False) == (
            SOURCE_ROOT / "tools" / "memory_guard.py"
        ).resolve(strict=False)
    except OSError:
        return False


def _proof_queue_outer_guard_active(environ: Mapping[str, str]) -> bool:
    if environ.get(PROOF_QUEUE_ENV) != "1":
        return False
    run_id = environ.get(PROOF_QUEUE_RUN_ID_ENV, "").strip()
    if not run_id or len(run_id) > 240:
        return False
    db_raw = environ.get(PROOF_QUEUE_DB_ENV, "").strip()
    if not db_raw:
        return False
    db_path = Path(db_raw).expanduser()
    if not db_path.is_absolute():
        db_path = ROOT / db_path
    try:
        if db_path.resolve(strict=False).suffix != ".sqlite3":
            return False
    except OSError:
        return False
    current_raw = environ.get(PYTEST_CURRENT_TEST_FILE_ENV, "").strip()
    if not current_raw:
        return False
    current_path = Path(current_raw).expanduser()
    if not current_path.is_absolute():
        current_path = ROOT / current_path
    try:
        current_path = current_path.resolve(strict=False)
    except OSError:
        return False
    return _pytest_custody_path_is_canonical(ROOT, current_path, environ=environ)


def outer_memory_guard_active(environ: Mapping[str, str] | None = None) -> bool:
    """Whether this checkout's memory guard holds this process (test custody).

    The guard ``environ`` names (``enclosing_guard_pid``) counts when its
    active marker is valid and names this checkout's tools/memory_guard.py,
    or when it is an ancestor of this process whose command runs
    tools/memory_guard.py. A proof-queue pytest run counts too. A guard of
    another checkout that runs inside a tool's process does not count: test
    custody then starts its own guard. Whether any live guard encloses this
    process is ``live_enclosing_guard_pid``.
    """
    source = os.environ if environ is None else environ
    guard_pid = enclosing_guard_pid(source)
    if guard_pid is None:
        return _proof_queue_outer_guard_active(source)
    marker_valid = _active_guard_marker_valid(source, guard_pid=guard_pid)
    if marker_valid:
        return True
    if _proof_queue_outer_guard_active(source):
        return True

    from tools import memory_guard

    samples = memory_guard.sample_processes()
    if not samples:
        return False
    guard_sample = samples.get(guard_pid)
    if guard_sample is None:
        return False
    if not _command_is_repo_memory_guard(guard_sample.command):
        return False

    current = os.getpid()
    seen: set[int] = set()
    while current > 0 and current not in seen:
        if current == guard_pid:
            return True
        seen.add(current)
        sample = samples.get(current)
        if sample is None or sample.ppid <= 0 or sample.ppid == current:
            break
        current = sample.ppid
    return False


def outer_guard_argv(
    args: Sequence[str] | None = None,
    *,
    environ: Mapping[str, str] | None = None,
    verifier_bytecode_prefix: Path,
) -> list[str]:
    from tools import harness_memory_guard
    from tools.memory_guard_core.cli_contract import guardian_argv

    pytest_args = tuple(args or ())
    limits = harness_memory_guard.limits_from_env("MOLT_PYTEST", environ)
    summary_path = _pytest_custody_artifact_path(
        ROOT, "pytest", "outer-guard", environ=environ
    )
    return guardian_argv(
        sys.executable,
        SOURCE_ROOT / "tools" / "memory_guard.py",
        verifier_bytecode_prefix=verifier_bytecode_prefix,
    ) + [
        "--max-rss-gb",
        str(limits.max_process_rss_gb),
        "--max-total-rss-gb",
        str(limits.max_total_rss_gb),
        "--poll-interval",
        str(limits.poll_interval),
        "--child-rlimit-gb",
        str(0 if limits.child_rlimit_gb is None else limits.child_rlimit_gb),
        "--summary-json",
        str(summary_path),
        "--",
        sys.executable,
        "-m",
        "pytest",
        *pytest_args,
    ]


def repo_test_script_invocation_args(
    *,
    runtime_argv: Sequence[str] | None = None,
) -> tuple[Path, tuple[str, ...]] | None:
    runtime = list(runtime_argv if runtime_argv is not None else sys.argv)
    if not runtime:
        return None
    raw_script = runtime[0]
    if not raw_script or raw_script == "-c" or raw_script == "-m":
        return None
    script = Path(raw_script).expanduser()
    if not script.is_absolute():
        script = Path.cwd() / script
    try:
        resolved = script.resolve()
        tests_root = (SOURCE_ROOT / "tests").resolve()
        resolved.relative_to(tests_root)
    except (OSError, ValueError):
        return None
    if resolved.suffix != ".py" or not resolved.is_file():
        return None
    return resolved, tuple(runtime[1:])


def _orig_argv_repo_test_module_args(
    orig_argv: Sequence[str] | None = None,
) -> tuple[str, tuple[str, ...]] | None:
    orig = list(orig_argv if orig_argv is not None else getattr(sys, "orig_argv", []))
    idx = 1
    while idx < len(orig):
        arg = orig[idx]
        if arg == "-m":
            if idx + 1 >= len(orig):
                return None
            module = orig[idx + 1]
            if module == "tests" or module.startswith("tests."):
                return module, tuple(orig[idx + 2 :])
            return None
        if arg == "-c" or not arg.startswith("-"):
            return None
        if arg in PYTHON_OPTIONS_WITH_ARGUMENT:
            idx += 2
            continue
        idx += 1
    return None


def repo_test_module_outer_guard_argv(
    module_name: str,
    args: Sequence[str] | None = None,
    *,
    environ: Mapping[str, str] | None = None,
    verifier_bytecode_prefix: Path,
) -> list[str]:
    from tools import harness_memory_guard
    from tools.memory_guard_core.cli_contract import guardian_argv

    module_args = tuple(args or ())
    limits = harness_memory_guard.limits_from_env("MOLT_TEST_SUITE", environ)
    summary_path = _pytest_custody_artifact_path(
        ROOT, "test-module", "outer-guard", environ=environ
    )
    return guardian_argv(
        sys.executable,
        SOURCE_ROOT / "tools" / "memory_guard.py",
        verifier_bytecode_prefix=verifier_bytecode_prefix,
    ) + [
        "--max-rss-gb",
        str(limits.max_process_rss_gb),
        "--max-total-rss-gb",
        str(limits.max_total_rss_gb),
        "--poll-interval",
        str(limits.poll_interval),
        "--child-rlimit-gb",
        str(0 if limits.child_rlimit_gb is None else limits.child_rlimit_gb),
        "--summary-json",
        str(summary_path),
        "--",
        sys.executable,
        "-m",
        module_name,
        *module_args,
    ]


def ensure_repo_test_module_memory_guard(
    *,
    orig_argv: Sequence[str] | None = None,
    environ: Mapping[str, str] | None = None,
) -> bool:
    invocation = _orig_argv_repo_test_module_args(orig_argv)
    if invocation is None:
        return False
    _bind_confirmed_test_repository()
    source = os.environ if environ is None else environ
    if outer_memory_guard_active(source):
        return True
    if reexeced_here(source, TEST_SCRIPT_OUTER_GUARD_REEXEC_ENV):
        raise RuntimeError(
            "repo test module was re-execed for memory custody but no live "
            "ancestor tools/memory_guard.py process could be verified"
        )
    env = ProcessEnvironmentBuilder(run_context_test_env(source))
    outer_guard_summary_dir(env).mkdir(parents=True, exist_ok=True)
    module_name, module_args = invocation
    from molt.temporary_artifacts import new_temporary_directory

    argv = repo_test_module_outer_guard_argv(
        module_name,
        module_args,
        environ=env,
        verifier_bytecode_prefix=new_temporary_directory(
            outer_guard_summary_dir(env), prefix="module-guardian-bytecode-"
        ),
    )
    env[TEST_SCRIPT_OUTER_GUARD_REEXEC_ENV] = str(ROOT)
    handoff_to_outer_guard(argv, ProcessEnvironment(env))
    raise RuntimeError("failed to re-exec repo test module under tools/memory_guard.py")


def repo_test_script_outer_guard_argv(
    script_path: Path,
    args: Sequence[str] | None = None,
    *,
    environ: Mapping[str, str] | None = None,
    verifier_bytecode_prefix: Path,
) -> list[str]:
    from tools import harness_memory_guard
    from tools.memory_guard_core.cli_contract import guardian_argv

    script_args = tuple(args or ())
    limits = harness_memory_guard.limits_from_env("MOLT_TEST_SUITE", environ)
    summary_path = _pytest_custody_artifact_path(
        ROOT, "test-script", "outer-guard", environ=environ
    )
    return guardian_argv(
        sys.executable,
        SOURCE_ROOT / "tools" / "memory_guard.py",
        verifier_bytecode_prefix=verifier_bytecode_prefix,
    ) + [
        "--max-rss-gb",
        str(limits.max_process_rss_gb),
        "--max-total-rss-gb",
        str(limits.max_total_rss_gb),
        "--poll-interval",
        str(limits.poll_interval),
        "--child-rlimit-gb",
        str(0 if limits.child_rlimit_gb is None else limits.child_rlimit_gb),
        "--summary-json",
        str(summary_path),
        "--",
        sys.executable,
        str(script_path),
        *script_args,
    ]


def ensure_repo_test_script_memory_guard(
    *,
    runtime_argv: Sequence[str] | None = None,
    environ: Mapping[str, str] | None = None,
) -> bool:
    invocation = repo_test_script_invocation_args(runtime_argv=runtime_argv)
    if invocation is None:
        return False
    _bind_confirmed_test_repository()
    source = os.environ if environ is None else environ
    if outer_memory_guard_active(source):
        return True
    if reexeced_here(source, TEST_SCRIPT_OUTER_GUARD_REEXEC_ENV):
        raise RuntimeError(
            "repo test script was re-execed for memory custody but no live "
            "ancestor tools/memory_guard.py process could be verified"
        )
    env = ProcessEnvironmentBuilder(run_context_test_env(source))
    outer_guard_summary_dir(env).mkdir(parents=True, exist_ok=True)
    script_path, script_args = invocation
    from molt.temporary_artifacts import new_temporary_directory

    argv = repo_test_script_outer_guard_argv(
        script_path,
        script_args,
        environ=env,
        verifier_bytecode_prefix=new_temporary_directory(
            outer_guard_summary_dir(env), prefix="script-guardian-bytecode-"
        ),
    )
    env[TEST_SCRIPT_OUTER_GUARD_REEXEC_ENV] = str(ROOT)
    handoff_to_outer_guard(argv, ProcessEnvironment(env))
    raise RuntimeError("failed to re-exec repo test script under tools/memory_guard.py")


def ensure_current_file_test_script_memory_guard(
    file: str | os.PathLike[str],
    *,
    argv: Sequence[str] | None = None,
    environ: Mapping[str, str] | None = None,
) -> bool:
    script_args = tuple(sys.argv[1:] if argv is None else argv)
    return ensure_repo_test_script_memory_guard(
        runtime_argv=(str(Path(file).resolve()), *script_args),
        environ=environ,
    )


class SiteObservation(NamedTuple):
    origin: str
    digest: str
    initial_path: tuple[str, ...]
    final_path: tuple[str, ...]


def observe_site_guard(
    origin: str, initial_path: tuple[str, ...]
) -> SiteObservation | None:
    """The non-test branch reads argv and imports only. Bind its path effect."""
    import hashlib

    before = tuple(sys.path)
    cwd = os.getcwd()
    environment = dict(os.environ)
    if ensure_python_test_memory_guard():
        return None
    if tuple(sys.path) != before or os.getcwd() != cwd or os.environ != environment:
        return None
    try:
        digest = hashlib.sha256(Path(origin).read_bytes()).hexdigest()
    except OSError:
        return None
    return SiteObservation(origin, digest, initial_path, before)


def ensure_python_test_memory_guard() -> bool:
    return (
        ensure_pytest_memory_guard()
        or ensure_repo_test_module_memory_guard()
        or ensure_repo_test_script_memory_guard()
    )


class _WindowsPytestTemporaryPath(WindowsPath):
    """Pytest-only paths retain inherited ACLs, including xdist's given basetemp."""

    __slots__ = ()

    def mkdir(
        self, mode: int = 0o777, parents: bool = False, exist_ok: bool = False
    ) -> None:
        from molt.temporary_artifacts import windows_temporary_directory_mode

        super().mkdir(
            mode=windows_temporary_directory_mode(mode),
            parents=parents,
            exist_ok=exist_ok,
        )


def install_windows_pytest_tempdir_mode_patch() -> bool:
    if not _is_windows_process_model():
        return False
    from molt.temporary_artifacts import windows_temporary_directory_mode
    import _pytest.pathlib as pytest_pathlib
    import _pytest.tmpdir as pytest_tmpdir

    current = pytest_pathlib.make_numbered_dir
    already_patched = getattr(current, "_molt_windows_tempdir_mode_patch", False)

    if already_patched:
        patched = current
    else:
        original = current

        @functools.wraps(original)
        def make_numbered_dir_windows_readable(
            root: Path, prefix: str, mode: int = 0o700
        ) -> Path:
            safe_mode = windows_temporary_directory_mode(mode)
            return original(root, prefix, mode=safe_mode)

        setattr(
            make_numbered_dir_windows_readable, "_molt_windows_tempdir_mode_patch", True
        )
        patched = make_numbered_dir_windows_readable

    changed = (
        pytest_pathlib.make_numbered_dir is not patched
        or pytest_tmpdir.make_numbered_dir is not patched
        or pytest_tmpdir.Path is not _WindowsPytestTemporaryPath
    )
    setattr(pytest_pathlib, "make_numbered_dir", patched)
    setattr(pytest_tmpdir, "make_numbered_dir", patched)
    setattr(pytest_tmpdir, "Path", _WindowsPytestTemporaryPath)
    return changed


def ensure_pytest_memory_guard(
    *,
    orig_argv: Sequence[str] | None = None,
    runtime_argv: Sequence[str] | None = None,
    pytest_args: Sequence[str] | None = None,
    environ: Mapping[str, str] | None = None,
) -> bool:
    args = (
        tuple(pytest_args)
        if pytest_args is not None
        else python_pytest_invocation_args(
            orig_argv=orig_argv, runtime_argv=runtime_argv
        )
    )
    if args is None:
        return False
    _bind_confirmed_test_repository()
    source = os.environ if environ is None else environ
    validate_pytest_guardable_env(source, args=args)
    if outer_memory_guard_active(source):
        if environ is None:
            outer_guard_summary_dir(source).mkdir(parents=True, exist_ok=True)
            install_pytest_current_test_file_env()
        return True
    if reexeced_here(source, PYTEST_OUTER_GUARD_REEXEC_ENV):
        raise RuntimeError(
            "pytest was re-execed for memory custody but no live ancestor "
            "tools/memory_guard.py process could be verified"
        )
    env = ProcessEnvironmentBuilder(run_context_test_env(source))
    outer_guard_summary_dir(env).mkdir(parents=True, exist_ok=True)
    from molt.temporary_artifacts import new_temporary_directory

    # The POSIX handoff execs this process; custody evidence, not frame cleanup,
    # retains the empty namespace until the outer guard has finished.
    argv = outer_guard_argv(
        args,
        environ=env,
        verifier_bytecode_prefix=new_temporary_directory(
            outer_guard_summary_dir(env), prefix="pytest-guardian-bytecode-"
        ),
    )
    env[PYTEST_OUTER_GUARD_REEXEC_ENV] = str(ROOT)
    env[PYTEST_CURRENT_TEST_FILE_ENV] = str(
        canonical_pytest_current_test_file_path(
            ROOT,
            env.get(PYTEST_CURRENT_TEST_FILE_ENV),
            fallback_kind="pytest",
            environ=env,
        )
    )
    handoff_to_outer_guard(argv, ProcessEnvironment(env))
    raise RuntimeError("failed to re-exec pytest under tools/memory_guard.py")


def _hold_pytest_checkout_state(config: Config, args: Sequence[str]) -> None:
    """The existing pytest Config cleanup owns its actual selected state."""
    from contextlib import ExitStack
    from molt.checkout_state import (
        CheckoutOwner,
        checkout_scratch_state_dir,
        checkout_state_use,
    )

    selections = []
    if not _pytest_args_disable_cacheprovider(args):
        from _pytest.cacheprovider import Cache

        selections.append((Cache.cache_dir_from_config(config, _ispytest=True), None))
    home = checkout_scratch_state_dir("hypothesis-home", ROOT, os.environ)
    selections.append((home, CheckoutOwner(ROOT, "hypothesis-home")))
    stack = ExitStack()
    try:
        stack.enter_context(checkout_state_use(selections))
        # Config's existing LIFO cleanup runs even when later plugin setup or
        # collection fails. No process-global touched-root cache is introduced.
        config.add_cleanup(stack.close)
    except BaseException:
        stack.close()
        raise


def pytest_load_initial_conftests(
    early_config: object, parser: object, args: list[str]
) -> None:
    del parser
    ensure_pytest_memory_guard(pytest_args=tuple(args))
    install_pytest_run_context()
    install_pytest_custody_roots()
    install_windows_pytest_tempdir_mode_patch()
    install_pytest_cache_dir_config(early_config, args)
    install_pytest_cache_dir_arg(args)
    _hold_pytest_checkout_state(cast("Config", early_config), args)


# The current-test record lock: molt.file_locks' self-contained record lock
# and the host lock primitive, bound once per pytest process before any test
# runs. Importing molt.file_locks installs its fork audit hook, so ordinary
# package startup must not import it. A test phase must not import it either:
# tests remove molt modules from sys.modules and replace file_locks helpers,
# and the phase record must neither re-import the module nor follow them.
_CURRENT_TEST_LOCK: tuple[Any, Any, type[BaseException]] | None = None
# Publications skipped because a reader held the record past the deadline.
_SKIPPED_CURRENT_TEST_PUBLICATIONS = 0


def _bind_current_test_lock() -> None:
    global _CURRENT_TEST_LOCK
    if _CURRENT_TEST_LOCK is None:
        from molt.file_locks import (
            _HOST_HANDLE_LOCK,
            FileLockTimeout,
            _exclusive_record_file,
        )

        _CURRENT_TEST_LOCK = (
            _exclusive_record_file,
            _HOST_HANDLE_LOCK,
            FileLockTimeout,
        )


def pytest_configure(config: object) -> None:
    """Retain completed failures in the existing stream before later termination.

    Workers send reports to the xdist controller; only that controller writes
    diagnostics. Keep this pytest-only object out of ordinary package startup.
    """
    global _XDIST_WORKER_ID, _XDIST_CONTROLLER
    _bind_current_test_lock()
    workerinput = getattr(config, "workerinput", None)
    _XDIST_WORKER_ID = None if workerinput is None else str(workerinput["workerid"])
    # xdist sets --dist (load by default) on the controller whenever -n starts
    # workers; a serial run keeps "no".
    _XDIST_CONTROLLER = workerinput is None and (
        getattr(getattr(config, "option", None), "dist", "no") != "no"
    )
    if workerinput is not None:
        return
    manager = getattr(config, "pluginmanager")
    plugin_name = "molt-immediate-pytest-failures"
    if manager.hasplugin(plugin_name):
        return

    class ImmediateFailures:
        def _emit(self, report: object, phase: str) -> None:
            if not getattr(report, "failed"):
                return
            terminal = manager.getplugin("terminalreporter")
            if terminal is None:
                # Respect pytest's explicit -p no:terminal output opt-out.
                return
            worker = getattr(report, "worker_id", "")
            origin = f" [{worker}]" if worker else ""
            terminal.write_sep(
                "=",
                f"Molt immediate pytest failure{origin}: "
                f"{getattr(report, 'nodeid')} ({phase})",
            )
            # Match the pinned terminal reporter's summary_failures/errors
            # body gate. _outrep_summary owns capture selection and encoding,
            # but does not itself honor --tb=no. Stream without a full copy.
            if getattr(config, "option").tbstyle != "no":
                terminal._outrep_summary(report)
            terminal.flush()

        def pytest_runtest_logreport(self, report: object) -> None:
            self._emit(report, getattr(report, "when"))

        def pytest_collectreport(self, report: object) -> None:
            self._emit(report, "collect")

    manager.register(ImmediateFailures(), plugin_name)


def _write_pytest_current_test(
    *,
    nodeid: str,
    phase: str,
    location: object | None = None,
) -> None:
    global _SKIPPED_CURRENT_TEST_PUBLICATIONS
    root_path = install_pytest_current_test_file_env()
    path = _pytest_current_test_worker_record_path(root_path)
    payload: dict[str, object] = {
        "schema_version": 1,
        "recorded_at": time.time(),
        "pid": os.getpid(),
        "aggregate_path": str(root_path),
        "record_path": str(path),
        "phase": _bounded_text(phase),
        "nodeid": _bounded_text(nodeid),
        "pytest_current_test": _bounded_text(os.environ.get("PYTEST_CURRENT_TEST", "")),
        "xdist_worker": _bounded_text(_XDIST_WORKER_ID or ""),
        "xdist_controller": _XDIST_CONTROLLER,
    }
    if location is not None:
        payload["location"] = _bounded_text(location)
    if _SKIPPED_CURRENT_TEST_PUBLICATIONS:
        payload["skipped_publications"] = _SKIPPED_CURRENT_TEST_PUBLICATIONS
    data = (json.dumps(payload, sort_keys=True) + "\n").encode("utf-8")
    if (
        len(nodeid) > MAX_CURRENT_TEST_TEXT
        or len(data) > PYTEST_CURRENT_TEST_FILE_MAX_BYTES
    ):
        # A byte limit must not turn a shortened identifier into a different
        # test. Publish explicit opacity, preserving the known process/phase.
        data = (
            json.dumps(
                {
                    "schema_version": 1,
                    "recorded_at": payload["recorded_at"],
                    "pid": payload["pid"],
                    "phase": payload["phase"],
                    "error": (
                        "current_test_identity_exceeds_text_limit"
                        if len(nodeid) > MAX_CURRENT_TEST_TEXT
                        else "current_test_record_exceeds_byte_limit"
                    ),
                },
                sort_keys=True,
            )
            + "\n"
        ).encode("utf-8")
    if _CURRENT_TEST_LOCK is None:
        raise RuntimeError(
            "current-test publication lock is unbound; pytest_configure binds it"
        )
    exclusive_record_file, host_lock, lock_timeout = _CURRENT_TEST_LOCK

    # Current status is volatile, not a durable artifact generation. Lock its
    # existing inode instead of replacing a directory entry on every phase.
    # Observers use a nonblocking lock, so they never hold up a memory trip.
    try:
        _publish_current_test(exclusive_record_file, host_lock, path, data)
    except lock_timeout:
        # A sampler held the record past the deadline, as a descheduled reader
        # can on a loaded host. The record is diagnostics: skip this phase and
        # count it in the next record, never abort the test session (a gate run
        # on 2026-10-22 died of this INTERNALERROR at load 17).
        _SKIPPED_CURRENT_TEST_PUBLICATIONS += 1


def _publish_current_test(
    exclusive_record_file, host_lock, path: Path, data: bytes
) -> None:
    with exclusive_record_file(
        path,
        host_lock,
        timeout_s=1.0,
        poll_s=0.001,
        timeout_message=f"current-test publication lock remained busy: {path}",
    ) as record:
        # A fixed slot avoids filesystem resize/journal work per phase.
        # Until the complete body is written, byte zero is invalid JSON.
        # Process death before the one-byte commit is explicit opacity;
        # after commit the record is ordinary schema-1 JSON plus whitespace.
        previous_size = record.seek(0, os.SEEK_END)
        image = (
            b"\0" + data[1:] + b" " * (PYTEST_CURRENT_TEST_FILE_MAX_BYTES - len(data))
        )
        record.seek(0)
        remaining = memoryview(image)
        while remaining:
            written = record.write(remaining)
            if written is None or written <= 0:
                raise OSError("current-test publication made no write progress")
            remaining = remaining[written:]
        if previous_size > PYTEST_CURRENT_TEST_FILE_MAX_BYTES:
            # Repair a corrupt/pre-upgrade oversized inode once, while
            # its NUL marker still prevents admitting an incomplete body.
            record.truncate(PYTEST_CURRENT_TEST_FILE_MAX_BYTES)
        record.seek(0)
        if record.write(b"{") != 1:
            raise OSError("current-test publication commit failed")


def pytest_runtest_logstart(nodeid: str, location: object) -> None:
    _write_pytest_current_test(nodeid=nodeid, phase="start", location=location)


def pytest_runtest_setup(item: object) -> None:
    _write_pytest_current_test(nodeid=getattr(item, "nodeid", ""), phase="setup")


def pytest_runtest_call(item: object) -> None:
    _write_pytest_current_test(nodeid=getattr(item, "nodeid", ""), phase="call")


def pytest_runtest_teardown(item: object, nextitem: object | None) -> None:
    del nextitem
    _write_pytest_current_test(nodeid=getattr(item, "nodeid", ""), phase="teardown")


def pytest_runtest_logfinish(nodeid: str, location: object) -> None:
    _write_pytest_current_test(nodeid=nodeid, phase="finish", location=location)
