#!/usr/bin/env python3
"""Launch the signed bundle through uv's locked environment authority.

Molt owns source/compiler identity; uv owns Python environment installation,
locking and cache reuse. No shared hand-maintained venv or activation is needed.
"""

from __future__ import annotations

import ast
from collections.abc import Callable, Mapping, Sequence
import hashlib
import json
import os
from pathlib import Path
import shutil
import signal
import shlex
import subprocess
import sys
from types import ModuleType


# The home-path authority. The bundle admits it with its molt import closure.
RELEASE_SOURCE_ROOT = "default_paths"


def release_source_modules(read: Callable[[str], bytes]) -> tuple[str, ...]:
    """The root's molt import closure, each module after its dependencies.

    `read` returns a module's source. The closure follows the imports that run
    when a module executes (its module-level statements); an import inside a
    function runs only on a path the bootstrap does not take. A closure module
    imports the standard library and sibling modules (`from .name import ...`)
    only; an absolute molt import cannot resolve in the isolated package, so
    it refuses here.
    """
    order: list[str] = []
    visiting: set[str] = set()

    def visit(name: str) -> None:
        if name in order:
            return
        if name in visiting:
            raise SystemExit(f"molt: bundled source import cycle at {name}")
        visiting.add(name)
        for node in ast.parse(read(name)).body:
            if isinstance(node, ast.ImportFrom) and node.level:
                for target in (
                    [node.module] if node.module else [a.name for a in node.names]
                ):
                    if node.level != 1 or "." in target:
                        raise SystemExit(f"molt: {name} imports outside its package")
                    visit(target)
            elif isinstance(node, (ast.Import, ast.ImportFrom)) and any(
                imported.partition(".")[0] == "molt"
                for imported in (
                    [node.module or ""]
                    if isinstance(node, ast.ImportFrom)
                    else [alias.name for alias in node.names]
                )
            ):
                raise SystemExit(f"molt: {name} imports molt by absolute name")
        visiting.remove(name)
        order.append(name)

    visit(RELEASE_SOURCE_ROOT)
    return tuple(order)


def release_source_paths(read: Callable[[str], bytes]) -> tuple[str, ...]:
    """This file and the closure's sources, by repository path.

    The proof plan's `installed-compiler-distribution` rule selects on these
    (`paths_from`); `read` returns a repository file's bytes.
    """
    return (
        "packaging/bootstrap.py",
        *(
            f"src/molt/{module}.py"
            for module in release_source_modules(
                lambda module: read(f"src/molt/{module}.py")
            )
        ),
    )


def _release_inputs(root: Path) -> tuple[Path, str]:
    manifest = json.loads(
        (root / "source" / "release-compiler-source.json").read_text(encoding="utf-8")
    )
    launcher = manifest["launcher"]
    launcher_name = "molt.exe" if os.name == "nt" else "molt"
    if launcher["path"] != f"bin/{launcher_name}":
        raise SystemExit("molt: release launcher path is invalid")
    executable = root / launcher["path"]
    with executable.open("rb") as stream:
        launcher_digest = hashlib.file_digest(stream, "sha256").hexdigest()
    if (executable.stat().st_size, launcher_digest) != (
        launcher["size"],
        launcher["sha256"],
    ):
        raise SystemExit("molt: launcher differs from the release manifest")
    inputs = {entry["path"]: entry for entry in manifest["files"]}
    identity = hashlib.sha256(json.dumps(manifest["git"], sort_keys=True).encode())
    verified: dict[str, bytes] = {}

    def verify(name: str) -> bytes:
        # Each file is verified before anything parses or executes it.
        if name not in verified:
            content = (root / "source" / name).read_bytes()
            record = inputs[name]
            digest = hashlib.sha256(content).hexdigest()
            if (len(content), digest) != (record["size"], record["sha256"]):
                raise SystemExit(
                    f"molt: bundled {name} differs from the release manifest"
                )
            verified[name] = content
        return verified[name]

    verify("pyproject.toml")
    verify("uv.lock")
    source_modules = release_source_modules(
        lambda module: verify(f"src/molt/{module}.py")
    )
    # The identity hashes the inputs in the closure's dependency order, not
    # the order verification met them.
    for name in (
        "pyproject.toml",
        "uv.lock",
        *(f"src/molt/{module}.py" for module in source_modules),
    ):
        identity.update(bytes.fromhex(inputs[name]["sha256"]))
    # Admit the complete dependency closure before executing any source. The
    # package has no filesystem search path: only these verified modules exist,
    # independently of any ambient or installed Molt package.
    package_name = "_molt_bootstrap_inputs"
    if any(
        name == package_name or name.startswith(package_name + ".")
        for name in sys.modules
    ):
        raise ValueError("isolated release-input package is already bound")
    modules = {}
    try:
        package = ModuleType(package_name)
        package.__path__ = []
        modules[package_name] = package
        sys.modules[package_name] = package
        for name in source_modules:
            source_name = f"src/molt/{name}.py"
            module_name = f"{package_name}.{name}"
            module = ModuleType(module_name)
            module.__file__ = str(root / "source" / source_name)
            module.__package__ = package_name
            modules[module_name] = module
            sys.modules[module_name] = module
            setattr(package, name, module)
            exec(compile(verified[source_name], module.__file__, "exec"), vars(module))
        home = modules[f"{package_name}.default_paths"]._default_molt_home().resolve()
    finally:
        for name, module in modules.items():
            if sys.modules.get(name) is module:
                del sys.modules[name]
    if any(
        parent.exists() and parent.samefile(root) for parent in (home, *home.parents)
    ):
        raise SystemExit("molt: MOLT_HOME must be outside the immutable bundle")
    # Separate immutable release/interpreter generations; uv owns environment
    # creation, installation locks and warm synchronization within a generation.
    identity.update(
        json.dumps([sys.executable, sys.version, sys.implementation.cache_tag]).encode()
    )
    return home, identity.hexdigest()


def _prepare_environment(
    uv: str,
    root: Path,
    environment: Path,
    env: dict[str, str],
    *,
    install: bool,
) -> Path:
    env["UV_PROJECT_ENVIRONMENT"] = str(environment)
    python = environment / ("Scripts/python.exe" if os.name == "nt" else "bin/python")
    command = [
        uv,
        "sync",
        "--no-config",
        "--project",
        str(root / "source"),
        "--frozen",
        "--no-dev",
        "--no-default-groups",
        "--no-install-project",
        "--no-build",
        "--no-python-downloads",
        "--python",
        sys.executable,
    ]
    # uv checks readiness offline. Only explicit setup may mutate the environment.
    if not install and python.is_file():
        check = subprocess.run(
            [*command, "--check", "--offline", "--quiet"], env=env, check=False
        )
        if check.returncode == 0:
            return python
    description = (
        f"Molt CLI source: {root / 'source'}\n"
        f"Python: {sys.executable}\n"
        f"Dependency manager: {uv}\n"
        f"Dependency environment: {environment}\n"
        f"Dependency authority: {root / 'source' / 'uv.lock'}\n"
        "Setup downloads and installs the locked CLI dependencies into this private "
        "environment, removing unrequested packages only there. It does not install "
        "Python or toolchains, change PATH, or "
        "modify other installations.\n"
    )
    if install:
        print(description, file=sys.stderr)
        subprocess.run(command, env=env, check=True)
    else:
        name = "molt.exe" if os.name == "nt" else "molt"
        launcher = str(root / "bin" / name)
        invocation = (
            "& '" + launcher.replace("'", "''") + "'"
            if os.name == "nt"
            else shlex.quote(launcher)
        )
        raise SystemExit(
            description + "No dependencies were changed. To authorize setup, run:\n"
            f"  {invocation} setup --install-cli-dependencies"
        )
    return python


BundleEncoder = Callable[
    [str, str, str, Sequence[str], Sequence[str], Mapping[str, str]], bytes
]


def main(admission: tuple[int, BundleEncoder] | None = None) -> None:
    if admission is not None:
        os.set_inheritable(admission[0], False)
    if sys.implementation.name != "cpython" or sys.version_info < (3, 12):
        raise SystemExit("molt: CPython 3.12+ is required")
    uv = shutil.which("uv")
    if uv is None:
        raise SystemExit(
            "molt: uv is required; install it from https://docs.astral.sh/uv/"
        )
    arguments = tuple(sys.argv[1:])
    if not arguments:
        raise SystemExit("molt: native launcher must supply the bundle root")
    compiler_args = arguments[1:]
    try:
        root = Path(arguments[0]).resolve(strict=True)
        home, identity = _release_inputs(root)
    except (OSError, ValueError, KeyError, TypeError) as exc:
        raise SystemExit(f"molt: invalid release bundle: {exc}") from exc
    env = os.environ.copy()
    # Only the native launcher can issue a handoff to the final compiler.
    env.pop("MOLT_BUILD_RECORD_HANDOFF", None)
    # User project/resolver/install policy cannot alter the shipped dependency
    # closure. Keep only uv's operational cache/offline controls.
    for name in tuple(env):
        if name in {
            "PYTHONPATH",
            "PYTHONHOME",
            "PYTHONPYCACHEPREFIX",
            "VIRTUAL_ENV",
        } or (name.startswith("UV_") and name not in {"UV_CACHE_DIR", "UV_OFFLINE"}):
            env.pop(name)
    env["MOLT_SOURCE_ROOT"] = str(root / "source")
    env["MOLT_BUNDLE_ROOT"] = str(root)
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    env["RUSTUP_AUTO_INSTALL"] = "0"
    env["MOLT_HOME"] = str(home)
    # Source inputs may be read-only. Mutable outputs have an independent home.
    env.setdefault("CARGO_TARGET_DIR", str(home / "target"))
    env.setdefault("MOLT_BUILD_STATE_DIR", str(home / "build-state"))
    if os.name == "nt":
        # Console events also reach the child. Only the waiting parent ignores
        # them; a Python handler is not inherited by the child's interpreter.
        for event in (signal.SIGINT, signal.SIGBREAK):
            signal.signal(event, lambda _signum, _frame: None)
    try:
        install = compiler_args == ("setup", "--install-cli-dependencies")
        environment = home / "environments" / identity
        python = _prepare_environment(uv, root, environment, env, install=install)
    except subprocess.CalledProcessError as exc:
        raise SystemExit(exc.returncode) from exc
    except OSError as exc:
        raise SystemExit(
            f"molt: cannot inspect or prepare CLI dependencies: {exc}"
        ) from exc
    if install:
        print("Molt CLI dependencies are ready. Run molt doctor to inspect toolchains.")
        return
    # Re-entering Python children (REPL, extension tooling) inherit the same
    # source authority, not a missing or ambient site-packages Molt copy.
    env["PYTHONPATH"] = str(root / "source" / "src")
    # The bundled source is the only Molt import authority. The uv environment
    # contains dependencies only, never a second installed copy of Molt.
    # Keep compiled imports with the admitted environment. The bootstrap and
    # unrelated children remain read-only. CPython drops drive identity when
    # mirroring paths under a prefix, so Windows cannot safely share one.
    cache_args = ["-B"]
    if os.name == "posix":
        prefix = environment / ".bytecode"
        if prefix.resolve() != prefix or prefix.is_relative_to(root):
            raise SystemExit("molt: bundled compiler bytecode path is redirected")
        cache_args = ["-X", f"pycache_prefix={prefix}"]
    args = [
        str(python),
        "-I",
        *cache_args,
        "-c",
        "import runpy,sys; sys.path.insert(0,sys.argv.pop(1)); "
        "runpy.run_module('molt.cli',run_name='__main__',alter_sys=True)",
        str(root / "source" / "src"),
        *compiler_args,
    ]
    if admission is not None:
        descriptor, encode = admission
        with os.fdopen(descriptor, "wb") as stream:
            stream.write(
                encode(identity, str(python), os.getcwd(), args[1:], compiler_args, env)
            )
        return
    if os.name == "nt":
        # Windows CRT exec overlays detach and report success before the child
        # exits. Keep custody and propagate the actual CLI status instead.
        code = subprocess.call(args, env=env)
        raise SystemExit(code - (1 << 32) if code > 0x7FFFFFFF else code)
    os.execve(python, args, env)


if __name__ == "__main__":
    main()
